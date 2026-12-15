//! String port I/O uses the shared interpreter. WHP emulates scalar port
//! instructions and MMIO through the same device bus.
use super::*;
use windows::Win32::Foundation::{E_FAIL, S_OK};

// Reuse x86 prefix decoding, segment checks, the TSS bitmap and the IDE
// bulk path. Only INS/OUTS reach this boundary. Keep the hardware VP stopped
// until all completed iterations have been committed, including on a fault.
pub(super) fn string_io(
    p: &Partition,
    cpu: &mut Cpu,
    bus: &mut HostBus,
    ctx: &WHV_VP_EXIT_CONTEXT,
) -> Result<(), String> {
    p.snapshot(cpu)?;
    let start = cpu.eip;
    let result = interpret_string(cpu, bus);
    p.write(
        [WHvX64RegisterRcx, WHvX64RegisterRsi, WHvX64RegisterRdi],
        [
            cpu.reg(Reg32::Ecx).into(),
            cpu.reg(Reg32::Esi).into(),
            cpu.reg(Reg32::Edi).into(),
        ],
    )?;
    match result {
        Ok(StepOutcome::Running) if cpu.eip == start => Ok(()), // more REP iterations
        Ok(StepOutcome::Running) => p.complete(ctx, u64::from(cpu.eip)),
        Ok(outcome) => Err(format!("Unexpected WHP string I/O result {outcome:?}")),
        Err(error) => {
            let Some((vector, code, _)) = error.exception(start) else {
                return Err(format!("WHP string I/O failed: {error:?}"));
            };
            if let Some(page) = error.page_fault() {
                p.write([WHvX64RegisterCr2], [u64::from(page.linear.0)])?;
            }
            // A guest fault restarts at the same RIP. Keep the index and count
            // of the first uncommitted element.
            let mut pending = 1 | (3 << 1) | (u64::from(vector) << 16);
            if let Some(code) = code {
                pending |= 1 << 4 | u64::from(code) << 32;
            }
            p.write([WHvRegisterPendingInterruption], [pending])
        }
    }
}

fn interpret_string(cpu: &mut Cpu, bus: &mut HostBus) -> Result<StepOutcome, StepError> {
    use crate::x86::cpu::{CR0_PG, CR4_PAE};
    // The VP may have changed CR3, PTEs and segment state since the last
    // intercepted transfer. No software translation survives native execution.
    cpu.invalidate_translation_context();
    if cpu.cr0 & CR0_PG != 0 && cpu.cr4 & CR4_PAE != 0 {
        cpu.pae_pdptrs =
            mmu::load_legacy_pae_pdptrs(bus, cpu.cr3)?.ok_or(StepError::GeneralProtection {
                eip: cpu.eip,
                code: 0,
            })?;
    }
    Interpreter::step(cpu, bus)
}

struct Access<'a> {
    partition: &'a Partition,
    bus: &'a mut HostBus,
    error: Option<String>,
}

pub(super) const CALLBACKS: WHV_EMULATOR_CALLBACKS = WHV_EMULATOR_CALLBACKS {
    Size: size_of::<WHV_EMULATOR_CALLBACKS>() as u32,
    Reserved: 0,
    WHvEmulatorIoPortCallback: Some(port),
    WHvEmulatorMemoryCallback: Some(memory),
    WHvEmulatorGetVirtualProcessorRegisters: Some(get),
    WHvEmulatorSetVirtualProcessorRegisters: Some(set),
    WHvEmulatorTranslateGvaPage: Some(translate),
};

// SAFETY for these callbacks: WinHvEmulation invokes them synchronously on
// the caller's thread with the Access supplied by emulate and SDK buffers.
unsafe extern "system" fn port(
    context: *const c_void,
    info: *mut WHV_EMULATOR_IO_ACCESS_INFO,
) -> HRESULT {
    let (a, i) = unsafe { (&mut *context.cast_mut().cast::<Access<'_>>(), &mut *info) };
    let port = i.Port;
    let r = match (i.Direction, i.AccessSize) {
        (0, 1) => a.bus.io_read_u8(port).map(|x| i.Data = x.into()),
        (0, 2) => a.bus.io_read_u16(port).map(|x| i.Data = x.into()),
        (0, 4) => a.bus.io_read_u32(port).map(|x| i.Data = x),
        (1, 1) => a.bus.io_write_u8(port, i.Data as u8),
        (1, 2) => a.bus.io_write_u16(port, i.Data as u16),
        (1, 4) => a.bus.io_write_u32(port, i.Data),
        _ => return E_FAIL,
    };
    if let Err(e) = r {
        a.error = Some(format!("port {port:#x}: {e:?}"));
        return E_FAIL;
    }
    S_OK
}
unsafe extern "system" fn memory(
    context: *const c_void,
    info: *mut WHV_EMULATOR_MEMORY_ACCESS_INFO,
) -> HRESULT {
    let (a, i) = unsafe { (&mut *context.cast_mut().cast::<Access<'_>>(), &mut *info) };
    let at = PhysAddr(i.GpaAddress);
    let n = usize::from(i.AccessSize);
    let result = match i.Direction {
        0 => {
            let read = match n {
                1 => a.bus.read_phys_u8(at).map(u64::from),
                2 => a.bus.read_phys_u16(at).map(u64::from),
                4 => a.bus.read_phys_u32(at).map(u64::from),
                8 => a.bus.read_phys_u64(at),
                _ => return E_FAIL,
            };
            read.map(|v| i.Data = v.to_le_bytes())
        }
        1 => {
            let v = u64::from_le_bytes(i.Data);
            match n {
                1 => a.bus.write_phys_u8(at, v as u8),
                2 => a.bus.write_phys_u16(at, v as u16),
                4 => a.bus.write_phys_u32(at, v as u32),
                8 => a.bus.write_phys_u64(at, v),
                _ => return E_FAIL,
            }
        }
        _ => return E_FAIL,
    };
    if let Err(e) = result {
        a.error = Some(format!("GPA {:#x}: {e:?}", at.0));
        return E_FAIL;
    }
    S_OK
}

unsafe extern "system" fn get(
    context: *const c_void,
    names: *const WHV_REGISTER_NAME,
    count: u32,
    values: *mut WHV_REGISTER_VALUE,
) -> HRESULT {
    let p = unsafe { (*context.cast::<Access<'_>>()).partition };
    unsafe { (p.api.get)(p.handle, 0, names, count, values) }
}
unsafe extern "system" fn set(
    context: *const c_void,
    names: *const WHV_REGISTER_NAME,
    count: u32,
    values: *const WHV_REGISTER_VALUE,
) -> HRESULT {
    let p = unsafe { (*context.cast::<Access<'_>>()).partition };
    unsafe { (p.api.set)(p.handle, 0, names, count, values) }
}
unsafe extern "system" fn translate(
    context: *const c_void,
    gva: u64,
    flags: WHV_TRANSLATE_GVA_FLAGS,
    code: *mut WHV_TRANSLATE_GVA_RESULT_CODE,
    gpa: *mut u64,
) -> HRESULT {
    let p = unsafe { (*context.cast::<Access<'_>>()).partition };
    let mut result = WHV_TRANSLATE_GVA_RESULT::default();
    let status = unsafe { (p.api.translate)(p.handle, 0, gva, flags, &mut result, gpa) };
    if status.is_ok() {
        unsafe {
            *code = result.ResultCode;
        }
    }
    status
}

pub(super) fn emulate(
    p: &Partition,
    bus: &mut HostBus,
    exit: &WHV_RUN_VP_EXIT_CONTEXT,
) -> Result<(), String> {
    let mut a = Access {
        partition: p,
        bus,
        error: None,
    };
    let context = (&raw mut a).cast();
    let mut status = WHV_EMULATOR_STATUS::default();
    let port = exit.ExitReason == WHvRunVpExitReasonX64IoPortAccess;
    let vp = &exit.VpContext;
    // SAFETY: the exit reason selects the SDK union member. Each VP has
    // a private emulator, and all callback storage lives until it returns.
    let hr = unsafe {
        if port {
            (p.api.io)(
                p.emulator,
                context,
                vp,
                &exit.Anonymous.IoPortAccess,
                &mut status,
            )
        } else {
            (p.api.mmio)(
                p.emulator,
                context,
                vp,
                &exit.Anonymous.MemoryAccess,
                &mut status,
            )
        }
    };
    if let Some(error) = a.error {
        return Err(error);
    }
    // Bit 0 is EmulationSuccessful. Bit 8 asks to resume for a pending event.
    let bits = unsafe { status.AsUINT32 };
    if hr.is_ok() && bits & 0x101 != 0 {
        return Ok(());
    }
    let target = if port {
        "scalar I/O".to_string()
    } else {
        format!("GPA {:#x}", unsafe { exit.Anonymous.MemoryAccess.Gpa })
    };
    Err(format!(
        "WHP cannot emulate {target} (HRESULT {:#010X}, status {bits:#X})",
        hr.0
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    const PT: usize = 0x7cc000;
    fn bios_read() -> (Machine, Vec<u8>) {
        let mut m = Machine::new_firmware(8 << 20, FirmwareDisplay::Serial).unwrap();
        let rom = include_bytes!("../../../firmware/seabios/bios.bin");
        assert_eq!(
            &rom[rom.len() - 0x10000 + 0xaa3b..][..3],
            &[0x67, 0xf3, 0x6d]
        );
        m.load_bios_rom(rom).unwrap();
        m.reset_bios();
        // VM86, paging on, 32-bit address override in a 16-bit code segment.
        let c = &mut m.cpu;
        c.regs = [0x8b2a, 256, 0x03f401f0, 0xf940, 0xf8d0, 16, 0x1f0, 0];
        c.eip = 0xaa3b;
        c.cr0 = 0x80000011;
        c.cr3 = 0x7cb000;
        c.cr4 = 0x200;
        c.replace_eflags(0x30046);
        for (i, s) in [0x8b2au16, 0xf000, 0xda80, 0xda80, 0, 0]
            .into_iter()
            .enumerate()
        {
            c.set_seg_cache(
                SegmentReg::from_modrm_reg(i as u8),
                SegmentCache::new(s, u32::from(s) << 4, 0xffff, 0xf3),
            );
        }
        c.tr = 0x28;
        c.tr_cache = SegmentCache::new(0x28, 0x3000, 0x2068, 0x8b);
        let bus = &mut m.bus;
        bus.ram[0x3066] = 0x68;
        bus.ram[0x7cb000..0x7cb004].copy_from_slice(&(PT as u32 | 7).to_le_bytes());
        for (vpn, pte) in [(3, 0x3003u32), (0xfa, 0xfa007), (0x8b, 0x130007)] {
            let at = PT + vpn * 4;
            bus.ram[at..at + 4].copy_from_slice(&pte.to_le_bytes());
        }
        let sector = probe::probe_sector();
        bus.attach_hdd(sector.clone(), false);
        for (port, v) in [
            (0x1f6, 0xe0),
            (0x1f2, 1),
            (0x1f3, 0),
            (0x1f4, 0),
            (0x1f5, 0),
            (0x1f7, 0x20),
        ] {
            bus.io_write_u8(port, v).unwrap();
        }
        assert!(bus.ide.read_to_slice_supported(0x1f0, 512));
        (m, sector)
    }

    #[test]
    fn vm86_bios_sector_read_uses_guest_page_and_updates_edi_ecx() {
        let (mut m, sector) = bios_read();
        interpret_string(&mut m.cpu, &mut m.bus).unwrap();
        assert_eq!(m.cpu.eip, 0xaa3e);
        assert_eq!(m.cpu.reg(Reg32::Edi), 512);
        assert_eq!(m.cpu.reg(Reg32::Ecx), 0);
        assert_eq!(&m.bus.ram[0x1302a0..0x1304a0], sector);
        assert_eq!(&m.bus.ram[0x8b2a0..0x8b4a0], &[0; 512]);
        assert!(!m.bus.ide.read_to_slice_supported(0x1f0, 1));
    }

    #[test]
    fn vm86_io_denial_and_page_fault_preserve_unconsumed_words() {
        let (mut m, sector) = bios_read();
        m.bus.ram[0x30a6] = 1;
        let err = interpret_string(&mut m.cpu, &mut m.bus).unwrap_err();
        assert!(matches!(err, StepError::GeneralProtection { .. }));
        assert!(m.bus.ide.read_to_slice_supported(0x1f0, 512));
        m.bus.ram[0x30a6] = 0;
        m.cpu.eip = 0xaa3b;
        m.cpu.set_reg(Reg32::Edi, 0xc60);
        let err = interpret_string(&mut m.cpu, &mut m.bus).unwrap_err();
        let page = err.page_fault().unwrap();
        assert_eq!((page.linear.0, page.code), (0x8c000, 6));
        assert_eq!(m.cpu.reg(Reg32::Ecx), 128);
        assert_eq!(m.cpu.reg(Reg32::Edi), 0xd60);
        assert!(m.bus.ide.read_to_slice_supported(0x1f0, 256));
        assert_eq!(&m.bus.ram[0x130f00..0x131000], &sector[..256]);
        let at = PT + 0x8c * 4;
        m.bus.ram[at..at + 4].copy_from_slice(&0x151007u32.to_le_bytes());
        m.cpu.eip = 0xaa3b;
        interpret_string(&mut m.cpu, &mut m.bus).unwrap();
        assert_eq!(m.cpu.reg(Reg32::Ecx), 0);
        assert_eq!(&m.bus.ram[0x151000..0x151100], &sector[256..]);
    }
}
