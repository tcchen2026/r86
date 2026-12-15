//! Test ROM for an actual Windows hypervisor. Read an in-memory sector,
//! then sleep until the emulated PIT raises IRQ0. Its handler switches to
//! 32-bit protected mode and restores the x87 value live across the transfer.
use super::*;
use std::time::{Duration, Instant};

fn probe_machine() -> Result<Machine, String> {
    let mut m = Machine::new_firmware(2 << 20, FirmwareDisplay::Serial)?;
    // A generated, read-only sector. Never open a VM image for this test.
    m.attach_hdd(probe_sector(), false);
    let mut rom = vec![0; 65536];
    let start = &[
        0xfa, 0xbc, 0x00, 0x80, // cli; mov sp,8000h
        0x66, 0xb8, 0, 0, 0, 0x40, 0x0f, 0xa2, // mov eax,40000000h; cpuid
        0x66, 0x89, 0x1e, 0, 5, // mov [500h],ebx
        0x66, 0x31, 0xc9, // xor ecx,ecx
        0x66, 0xba, 0x86, 0x52, 0, 0, // mov edx,5286h
        0x3c, 1, 0x74, 0x0a, // cmp al,1; je cpuid
        0x66, 0xb8, 0x72, 0x38, 0x36, 0x21, // mov eax,21363872h
        0x66, 0xed, 0xeb, 2, // in eax,dx; jmp store
        0x0f, 0xa2, // cpuid (WHP)
        0xa2, 4, 5, // mov [504h],al
        0x66, 0x31, 0xc0, 0x40, 0x0f, 0xa2, // xor eax,eax; inc ax; cpuid
        0x66, 0x89, 0x16, 8, 5, // mov [508h],edx
        0xdb, 0xe3, 0xd9, 0xe8, // fninit; fld1
        0xb8, 0, 0xb8, 0x8e, 0xc0, // mov ax,b800h; mov es,ax
        0x26, 0xc6, 0x06, 0, 0, 0x48, // mov byte es:[0],'H' (text aperture)
        // Read LBA 0 using the same operand and address sizes as SeaBIOS.
        0xba, 0xf6, 1, 0xb0, 0xe0, 0xee, // select primary master, LBA
        0xba, 0xf2, 1, 0xb0, 1, 0xee, // sector count
        0x30, 0xc0, 0x42, 0xee, 0x42, 0xee, 0x42, 0xee, // LBA low/middle/high
        0xba, 0xf7, 1, 0xb0, 0x20, 0xee, // READ SECTORS
        0xb8, 0x2a, 0x8b, 0x8e, 0xc0, // mov ax,8b2ah; mov es,ax
        0x66, 0x31, 0xff, 0x66, 0xb9, 0, 1, 0, 0, // xor edi,edi; mov ecx,256
        0x66, 0xba, 0xf0, 1, 0xf4, 3, // mov edx,03f401f0h
        0x67, 0xf3, 0x6d, // rep insw with 32-bit addressing
        0x89, 0x3e, 6, 5, // mov [506h],di
        0xb0, 0xfe, 0xe6, 0x21, // unmask IRQ0
        // Mode 0 first raises OUT at terminal count. Programming mode 2
        // would immediately latch IRQ0 before the guest even reaches HLT.
        0xb0, 0x30, 0xe6, 0x43, // PIT channel 0, one shot
        0xb0, 0x00, 0xe6, 0x40, 0xb0, 0x40, 0xe6, 0x40, // divisor 4000h
        0xfb, 0xf4, 0xeb, 0xfe, // sti; hlt; jmp $
    ];
    rom[..start.len()].copy_from_slice(start);
    rom[0xfff0..0xfff5].copy_from_slice(&[0xea, 0, 0, 0, 0xf0]); // jmp f000:0
    // The null GDT entry holds the pseudo-descriptor for LGDT.
    m.bus.ram[0x520..0x526].copy_from_slice(&[23, 0, 0x20, 5, 0, 0]);
    m.bus.ram[0x528..0x530].copy_from_slice(&0x00cf_9b00_0000_ffffu64.to_le_bytes());
    m.bus.ram[0x530..0x538].copy_from_slice(&0x00cf_9300_0000_ffffu64.to_le_bytes());
    let handler = &[
        0xb0, 0x20, 0xe6, 0x20, // EOI
        0x0f, 1, 0x16, 0x20, 5, // lgdt [520h]
        0x0f, 0x20, 0xc0, 0x0c, 1, 0x0f, 0x22, 0xc0, // set CR0.PE
        0x66, 0xea, 0, 2, 0x0f, 0, 8, 0, // jmp 8:f0200h
    ];
    rom[0x100..0x100 + handler.len()].copy_from_slice(handler);
    let protected = &[
        0x66, 0xb8, 0x10, 0, 0x8e, 0xd8, 0x8e, 0xd0, // flat DS and SS
        0xbf, 0, 6, 0, 0, // mov edi,600h
        0xf6, 5, 0x0b, 5, 0, 0, 1, 0x74, 0x20, // test CPUID.1:EDX.FXSR; jz legacy
        0xb8, 0, 2, 0, 0, 0x0f, 0x22, 0xe0, // CR4.OSFXSR
        0x0f, 0xae, 7, 0xdb, 0xe3, // fxsave [edi]; fninit
        0xc7, 0x47, 24, 0x80, 0x5f, 0, 0, // set saved MXCSR to 5f80h
        0x0f, 0xae, 0x0f, // fxrstor [edi]
        0x0f, 0xae, 0x87, 0, 2, 0, 0, // fxsave [edi+200h]
        0xeb, 4, // jmp done
        0xdd, 0x37, 0xdd, 0x27, // legacy: fnsave [edi]; frstor [edi]
        0xdb, 0x1d, 0x0c, 5, 0, 0, // done: fistp dword [50ch]
        0xc6, 5, 5, 5, 0, 0, 1, 0xeb, 0xfe, // mark completion; jmp $
    ];
    rom[0x200..0x200 + protected.len()].copy_from_slice(protected);
    let vector = usize::from(m.bus.pic.vector_base(false)) * 4;
    m.bus.ram[vector..vector + 4].copy_from_slice(&[0, 1, 0, 0xf0]);
    m.load_bios_rom(&rom)?;
    m.reset_bios();
    Ok(m)
}

pub(super) fn probe_sector() -> Vec<u8> {
    (0..512).map(|i| (i * 13 + i / 256) as u8).collect()
}

fn check_result(m: &Machine, fxsr: bool) -> Result<(), String> {
    if m.bus.ram[0x506..0x508] != 512u16.to_le_bytes()
        || m.bus.ram[0x8b2a0..0x8b4a0] != probe_sector()
    {
        return Err("WHP IDE REP INSW returned the wrong sector or destination index.".into());
    }
    if m.bus.ram[0x50b] & 7 != u8::from(fxsr)
        || (m.cpu.cr4 & crate::x86::cpu::CR4_OSFXSR != 0) != fxsr
    {
        return Err("Unexpected guest FXSR, SSE, SSE2 or OSFXSR state.".into());
    }
    if m.bus.ram[0x50c..0x510] != 1u32.to_le_bytes() {
        return Err("The x87 value did not survive the transfer and restore.".into());
    }
    if fxsr && m.bus.ram[0x818..0x81c] != 0x5f80u32.to_le_bytes() {
        return Err("FXRSTOR did not restore MXCSR.".into());
    }
    Ok(())
}

impl Machine {
    pub fn whp_check() -> Result<(), String> {
        for (fxsr, path) in [(false, "FNSAVE/FRSTOR"), (true, "FXSAVE/FXRSTOR")] {
            Self::check_whp_guest(fxsr).map_err(|e| format!("{path}: {e}"))?;
        }
        Ok(())
    }

    fn check_whp_guest(fxsr: bool) -> Result<(), String> {
        let mut m = probe_machine()?;
        m.use_realtime_clock()?;
        m.enable_whp(fxsr)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let report = m.run_whp_slice()?;
            if m.bus.ram[0x500..0x506] == *b"r86r\x01\x01" {
                return check_result(&m, fxsr);
            }
            if matches!(report.stop, Some(GuestStepStatus::Halted)) {
                std::thread::sleep(m.halted_wait_duration());
            }
        }
        Err(format!(
            "WHP test timed out at {:04X}:{:08X}, CPUID, tools and timer markers {:02X?}",
            m.cpu.seg(SegmentReg::Cs).selector,
            m.cpu.eip,
            &m.bus.ram[0x500..0x506]
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diskless_probe_restores_both_fpu_formats_in_protected_mode() {
        for fxsr in [false, true] {
            let mut m = probe_machine().unwrap();
            m.run_steps(1024).unwrap();
            assert!(m.cpu.halted);
            // The reference engine always advertises FXSR. Exercise the other
            // IRQ handler branch with the feature word the WHP guest sees.
            if !fxsr {
                m.bus.ram[0x50b] &= !1;
            }
            m.run_steps(TICKS_PER_SECOND / 20).unwrap();
            assert_eq!(&m.bus.ram[0x500..0x506], b"r86r\x01\x01");
            assert_eq!(m.cpu.seg(SegmentReg::Cs).selector, 8);
            check_result(&m, fxsr).unwrap();
        }
    }

    #[test]
    fn msr_access_uses_the_exiting_mode_after_vm86_and_real_mode() {
        let mut bus = HostBus::new_firmware(2 << 20).unwrap();
        let mut cpu = Cpu::new();
        cpu.cr0 = 1;
        cpu.replace_eflags(0x20002);
        assert_eq!(cpu.cpl(), 3);

        let mut ctx = WHV_VP_EXIT_CONTEXT::default();
        ctx.ExecutionState.AsUINT16 = 4; // PE, ring 0
        ctx.Cs.Selector = 8;
        ctx.Rflags = 2;
        ctx.Rip = 0x80401000;
        let mut access = WHV_X64_MSR_ACCESS_CONTEXT {
            MsrNumber: 0x174, // SYSENTER_CS
            Rax: 8,
            ..Default::default()
        };
        access.AccessInfo.AsUINT32 = 1;
        assert_eq!(
            emulate_msr(&mut cpu, &mut bus, &ctx, &access).unwrap(),
            None
        );
        access.AccessInfo.AsUINT32 = 0;
        cpu.replace_eflags(0x20002);
        assert_eq!(
            emulate_msr(&mut cpu, &mut bus, &ctx, &access).unwrap(),
            Some([8, 0])
        );

        cpu.reset_bios();
        ctx.ExecutionState.AsUINT16 = 7; // PE, ring 3
        ctx.Cs.Selector = 0x1b;
        access.AccessInfo.AsUINT32 = 1;
        assert!(matches!(
            emulate_msr(&mut cpu, &mut bus, &ctx, &access),
            Err(StepError::GeneralProtection {
                eip: 0x80401000,
                code: 0
            })
        ));
        assert_eq!(cpu.msr_sysenter_cs, 0);
    }

    #[test]
    fn legacy_fpu_only_removes_fxsr_and_preserves_the_tools_leaf() {
        let leaf = |function, fxsr| {
            let mut cpu = Cpu::new();
            cpu.set_reg(Reg32::Eax, function);
            cpuid(&mut cpu, fxsr);
            cpu.regs
        };
        let mut features = leaf(1, true);
        assert_ne!(features[2] & (1 << 24), 0);
        features[2] &= !(1 << 24);
        assert_eq!(leaf(1, false), features);
        for function in [0, 2, 0x40000000, 0x80000000] {
            assert_eq!(leaf(function, false), leaf(function, true));
        }
        assert_eq!(leaf(0x40000000, false)[0], 0x40000001);
    }

    #[test]
    #[ignore = "requires Windows Hypervisor Platform on x64 hardware"]
    fn hardware_probe() {
        Machine::whp_check().unwrap();
    }
}
