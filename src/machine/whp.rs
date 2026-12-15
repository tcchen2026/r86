//! Windows x64 hardware execution for the realtime desktop VM. One VP owns
//! x86 execution. The existing bus owns memory, devices, deadlines and PIC.
#![allow(non_upper_case_globals)]

use super::*;
use std::ffi::c_void;
use windows::Win32::System::Hypervisor::*;
use windows::core::HRESULT;

mod api;
mod io;
mod memory;
mod probe;
mod timer;
use api::{Api, Partition, Values, check};
use memory::Memory;
pub(crate) use memory::Pages;
use timer::Timer;

pub(super) struct Engine {
    // Drop in this order, before Machine's guest RAM and VGA allocation.
    timer: Timer,
    partition: Partition,
    memory: Memory,
    window_requested: bool,
    pub(super) advertise_fxsr: bool,
}

impl Machine {
    pub fn whp_available() -> bool {
        Api::available().is_ok()
    }

    pub fn enable_whp(&mut self, advertise_fxsr: bool) -> Result<(), String> {
        if !matches!(self.boot_image, Some(BootImage::Bios))
            || !self.bus.clock.is_realtime()
            || self.bus.ram.len() % GUEST_PAGE_SIZE != 0
            || self.whp.is_some()
        {
            return Err("WHP requires a fresh, page-aligned realtime BIOS VM.".into());
        }
        let mut memory = Memory::new(&self.bus)?;
        let partition = Partition::new()?;
        partition.reset_cpu()?;
        memory.sync(&partition, &mut self.bus)?;
        let timer = Timer::new(partition.handle, partition.api.cancel)?;
        self.whp = Some(Box::new(Engine {
            timer,
            partition,
            memory,
            window_requested: false,
            advertise_fxsr,
        }));
        self.bus.fw_cfg.set_engine_label(self.engine_label());
        Ok(())
    }

    pub(super) fn run_whp_slice(&mut self) -> Result<RunReport, String> {
        let engine = self.whp.as_mut().unwrap();
        let result = engine.run(&mut self.cpu, &mut self.bus);
        // Refresh the debugger view only at frontend boundaries. No FPU or
        // cached interpreter translations participate in hardware execution.
        let snapshot = engine.partition.snapshot(&mut self.cpu);
        let mut stop = result?;
        snapshot?;
        if matches!(stop, Some(GuestStepStatus::Reset)) {
            self.reboot()?;
            stop = None;
        }
        if matches!(stop, Some(GuestStepStatus::PoweredOff)) {
            self.flush_disks()?;
        }
        // WHP has no retired instruction budget. Do not synthesize MIPS.
        Ok(RunReport {
            start_step: self.step,
            end_step: self.step,
            ran: 0,
            stop,
        })
    }
}

const GENERAL: [WHV_REGISTER_NAME; 8] = [
    WHvX64RegisterRax,
    WHvX64RegisterRcx,
    WHvX64RegisterRdx,
    WHvX64RegisterRbx,
    WHvX64RegisterRsp,
    WHvX64RegisterRbp,
    WHvX64RegisterRsi,
    WHvX64RegisterRdi,
];
const SEGMENTS: [WHV_REGISTER_NAME; 6] = [
    WHvX64RegisterEs,
    WHvX64RegisterCs,
    WHvX64RegisterSs,
    WHvX64RegisterDs,
    WHvX64RegisterFs,
    WHvX64RegisterGs,
];

fn segment(s: WHV_X64_SEGMENT_REGISTER) -> SegmentCache {
    // SAFETY: Attributes is the raw packed segment access-rights word.
    SegmentCache::new(s.Selector, s.Base as u32, s.Limit, unsafe {
        s.Anonymous.Attributes
    })
}

impl Partition {
    fn reset_cpu(&self) -> Result<(), String> {
        // Match Cpu::reset_bios at the low BIOS alias.
        let mut segments = [WHV_REGISTER_VALUE::default(); 6];
        for (i, value) in segments.iter_mut().enumerate() {
            let code = i == SegmentReg::Cs as usize;
            value.Segment = WHV_X64_SEGMENT_REGISTER {
                Base: if code { 0xf0000 } else { 0 },
                Limit: 0xffff,
                Selector: if code { 0xf000 } else { 0 },
                Anonymous: WHV_X64_SEGMENT_REGISTER_0 {
                    Attributes: if code { 0x9b } else { 0x93 },
                },
            };
        }
        self.set(SEGMENTS, segments)?;
        self.write(
            [
                WHvX64RegisterRip,
                WHvX64RegisterRflags,
                WHvX64RegisterCr0,
                WHvX64RegisterCr3,
                WHvX64RegisterCr4,
            ],
            [0xfff0, 2, 0x10, 0, 0],
        )?;
        self.write(GENERAL, [0; 8])
    }

    fn snapshot(&self, cpu: &mut Cpu) -> Result<(), String> {
        // Capture one coherent view while the VP is stopped. VM86 port
        // permissions require the live hidden TR base, limit and attributes.
        let values = self
            .registers([
                WHvX64RegisterRax,
                WHvX64RegisterRcx,
                WHvX64RegisterRdx,
                WHvX64RegisterRbx,
                WHvX64RegisterRsp,
                WHvX64RegisterRbp,
                WHvX64RegisterRsi,
                WHvX64RegisterRdi,
                WHvX64RegisterRip,
                WHvX64RegisterRflags,
                WHvX64RegisterCr0,
                WHvX64RegisterCr2,
                WHvX64RegisterCr3,
                WHvX64RegisterCr4,
                WHvX64RegisterEs,
                WHvX64RegisterCs,
                WHvX64RegisterSs,
                WHvX64RegisterDs,
                WHvX64RegisterFs,
                WHvX64RegisterGs,
                WHvX64RegisterTr,
                WHvX64RegisterLdtr,
                WHvX64RegisterGdtr,
                WHvX64RegisterIdtr,
                WHvRegisterInterruptState,
            ])?
            .0;
        // SAFETY: the register names above select the corresponding union fields.
        unsafe {
            cpu.regs = std::array::from_fn(|i| values[i].Reg64 as u32);
            cpu.eip = values[8].Reg64 as u32;
            cpu.cr0 = values[10].Reg64 as u32;
            cpu.cr2 = values[11].Reg64 as u32;
            cpu.cr3 = values[12].Reg64 as u32;
            cpu.cr4 = values[13].Reg64 as u32;
            cpu.replace_eflags(values[9].Reg64 as u32);
            for (i, value) in values[14..20].iter().enumerate() {
                cpu.set_seg_cache(SegmentReg::from_modrm_reg(i as u8), segment(value.Segment));
            }
            cpu.tr_cache = segment(values[20].Segment);
            cpu.tr = cpu.tr_cache.selector;
            cpu.ldtr_cache = segment(values[21].Segment);
            cpu.ldtr = cpu.ldtr_cache.selector;
            cpu.gdtr.base = values[22].Table.Base as u32;
            cpu.gdtr.limit = values[22].Table.Limit;
            cpu.idtr.base = values[23].Table.Base as u32;
            cpu.idtr.limit = values[23].Table.Limit;
            cpu.restore_interrupt_shadow(values[24].Reg64 & 1 != 0);
        }
        Ok(())
    }

    fn advance(&self, ctx: &WHV_VP_EXIT_CONTEXT) -> Result<(), String> {
        let len = ctx._bitfield & 15;
        if len == 0 {
            return Err("WHP exit has no instruction length".into());
        }
        self.complete(ctx, ctx.Rip.wrapping_add(u64::from(len)))
    }

    fn complete(&self, ctx: &WHV_VP_EXIT_CONTEXT, next: u64) -> Result<(), String> {
        // SAFETY: bit 12 is InterruptShadow in WHV_X64_VP_EXECUTION_STATE.
        if unsafe { ctx.ExecutionState.AsUINT16 } & (1 << 12) != 0 {
            let [state] = self.words([WHvRegisterInterruptState])?;
            self.write([WHvRegisterInterruptState], [state & !1])?;
        }
        // RF clears only after the instruction completes.
        if ctx.Rflags & (1 << 16) != 0 {
            self.write(
                [WHvX64RegisterRip, WHvX64RegisterRflags],
                [next, ctx.Rflags & !(1 << 16)],
            )
        } else {
            self.write([WHvX64RegisterRip], [next])
        }
    }

    fn magic(
        &self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        ctx: &WHV_VP_EXIT_CONTEXT,
    ) -> Result<(), String> {
        cpu.regs = self.words(GENERAL)?.map(|x| x as u32);
        bus.magic_instruction(cpu);
        self.write(GENERAL, cpu.regs.map(u64::from))?;
        self.advance(ctx)
    }

    fn msr(
        &self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        ctx: &WHV_VP_EXIT_CONTEXT,
        m: &WHV_X64_MSR_ACCESS_CONTEXT,
    ) -> Result<(), String> {
        match emulate_msr(cpu, bus, ctx, m) {
            Err(StepError::GeneralProtection { .. }) => {
                // Faulting RDMSR/WRMSR: inject #GP(0) without advancing RIP.
                return self.write(
                    [WHvRegisterPendingInterruption],
                    [1 | (3 << 1) | (1 << 4) | (13 << 16)],
                );
            }
            Err(e) => return Err(format!("WHP MSR access failed: {e:?}")),
            Ok(Some(values)) => self.write([WHvX64RegisterRax, WHvX64RegisterRdx], values)?,
            Ok(None) => {}
        }
        self.advance(ctx)
    }
}

fn emulate_msr(
    cpu: &mut Cpu,
    bus: &mut HostBus,
    ctx: &WHV_VP_EXIT_CONTEXT,
    m: &WHV_X64_MSR_ACCESS_CONTEXT,
) -> Result<Option<[u64; 2]>, StepError> {
    // Loading CS derives CPL from PE and VM. The last snapshot may still
    // describe a VM86 BIOS transfer even after the VP returned to ring 0.
    // SAFETY: the SDK defines Cr0Pe at bit 2 and IsWrite at bit 0.
    cpu.cr0 = u32::from((unsafe { ctx.ExecutionState.AsUINT16 } >> 2) & 1);
    cpu.replace_eflags(ctx.Rflags as u32);
    cpu.set_seg_cache(SegmentReg::Cs, segment(ctx.Cs));
    cpu.set_reg(Reg32::Ecx, m.MsrNumber);
    if unsafe { m.AccessInfo.AsUINT32 } & 1 != 0 {
        cpu.set_reg(Reg32::Eax, m.Rax as u32);
        cpu.set_reg(Reg32::Edx, m.Rdx as u32);
        crate::x86::interp::wrmsr(cpu, bus, ctx.Rip as u32)?;
        Ok(None)
    } else {
        crate::x86::interp::rdmsr(cpu, bus, ctx.Rip as u32)?;
        Ok(Some([
            cpu.reg(Reg32::Eax).into(),
            cpu.reg(Reg32::Edx).into(),
        ]))
    }
}

// WHP executes FXRSTOR directly. It cannot apply the interpreter's mask
// for uninitialized MXCSR bits in non-SSE floating-point save areas.
fn cpuid(cpu: &mut Cpu, advertise_fxsr: bool) {
    let leaf = cpu.reg(Reg32::Eax);
    crate::x86::interp::cpuid(cpu);
    match leaf {
        1 if !advertise_fxsr => {
            let edx = cpu.reg(Reg32::Edx) & !crate::x86::interp::CPUID_FEATURE_EDX_FXSR;
            cpu.set_reg(Reg32::Edx, edx);
        }
        0x4000_0000 => cpu.set_reg(Reg32::Eax, 0x4000_0001),
        _ => {}
    }
}

impl Engine {
    pub(super) fn cpu_dump(&self, machine: &Machine) -> String {
        let cpu = &machine.cpu;
        let mut text = format!(
            "WHP {} FXSR={} CR4.OSFXSR={}\n{}\n\
             cr0={:#010x} cr2={:#010x} cr3={:#010x} cr4={:#010x} cpl={} halted={}\n\
             idtr={:x?} tr={:x?} ldtr={:x?}\n",
            env!("R86_VERSION"),
            self.advertise_fxsr,
            cpu.cr4 & crate::x86::cpu::CR4_OSFXSR != 0,
            machine.cpu_summary(),
            cpu.cr0,
            cpu.cr2,
            cpu.cr3,
            cpu.cr4,
            cpu.cpl(),
            cpu.halted,
            cpu.idtr,
            cpu.tr_cache,
            cpu.ldtr_cache,
        );
        for (i, seg) in cpu.segments().iter().enumerate() {
            let _ = writeln!(text, "{:?} {seg:x?}", SegmentReg::from_modrm_reg(i as u8));
        }
        // These registers are useful on a stop, but the normal slice and
        // string I/O handoff have no reason to read floating-point state.
        match self.partition.registers([
            WHvX64RegisterFpControlStatus,
            WHvX64RegisterXmmControlStatus,
            WHvRegisterInterruptState,
            WHvRegisterPendingInterruption,
        ]) {
            Ok(Values([fp, xmm, state, pending])) => {
                // SAFETY: the register list selects these SDK union members.
                unsafe {
                    let fp = fp.FpControlStatus.Anonymous;
                    let _ = write!(
                        text,
                        "fcw={:#06x} fsw={:#06x} ftw={:#04x} mxcsr={:#010x} interrupt_state={:#x} pending={:#x}",
                        fp.FpControl,
                        fp.FpStatus,
                        fp.FpTag,
                        xmm.XmmControlStatus.Anonymous.XmmStatusControl,
                        state.Reg64,
                        pending.Reg64,
                    );
                }
            }
            Err(error) => text.push_str(&error),
        }
        text
    }

    // Keep the paired 8259s in r86. Only acknowledge when injection can
    // proceed, so a masked IRQ can change priority or disappear meanwhile.
    fn interrupt(&mut self, cpu: &mut Cpu, bus: &mut HostBus) -> Result<(), String> {
        if bus.pic.pending_irq().is_none() {
            return Ok(());
        }
        let p = &self.partition;
        let [flags, state, pending] = p.words([
            WHvX64RegisterRflags,
            WHvRegisterInterruptState,
            WHvRegisterPendingInterruption,
        ])?;
        if flags & 0x200 != 0 && state & 1 == 0 && pending & 1 == 0 {
            let vector = bus.pic.acknowledge();
            p.write(
                [WHvRegisterPendingInterruption],
                [1 | (u64::from(vector) << 16)],
            )?;
            cpu.halted = false;
        } else if !self.window_requested {
            p.write([WHvX64RegisterDeliverabilityNotifications], [2])?;
            self.window_requested = true;
        }
        Ok(())
    }

    fn run(&mut self, cpu: &mut Cpu, bus: &mut HostBus) -> Result<Option<GuestStepStatus>, String> {
        bus.clock.sample();
        let tx_pending = bus.net.as_ref().is_some_and(Ne2000::transmit_pending);
        // Bound UI, network and audio latency even with no pending IRQ.
        let end = bus.device_ticks() + TICKS_PER_SECOND / 250;
        loop {
            if bus.acpi.powered_off {
                return Ok(Some(GuestStepStatus::PoweredOff));
            }
            if bus.reset_requested {
                return Ok(Some(GuestStepStatus::Reset));
            }
            if !tx_pending && bus.net.as_ref().is_some_and(Ne2000::transmit_pending) {
                return Ok(None);
            }
            bus.clock.sample();
            let now = bus.device_ticks();
            if now >= bus.next_poll_tick {
                bus.poll_devices(now);
            }
            bus.pic.update_irqs();
            self.interrupt(cpu, bus)?;
            if cpu.halted {
                return Ok(Some(GuestStepStatus::Halted));
            }
            if now >= end {
                return Ok(None);
            }
            let deadline = end.min(bus.next_poll_tick);
            let p = &self.partition;
            self.memory.sync(p, bus)?;
            if !self
                .timer
                .enter(deadline, || bus.clock.wait_duration(deadline))?
            {
                continue;
            }
            let mut exit = WHV_RUN_VP_EXIT_CONTEXT::default();
            // SAFETY: the partition owns VP 0, and all mapped memory is
            // exclusively available to that VP until this call returns.
            let hr = unsafe {
                (p.api.run)(
                    p.handle,
                    0,
                    (&raw mut exit).cast(),
                    std::mem::size_of_val(&exit) as u32,
                )
            };
            self.timer.leave();
            check(hr, "run processor")?;
            bus.clock.sample();
            let ctx = &exit.VpContext;
            if let Err(e) = self.handle_exit(cpu, bus, &exit) {
                return Err(format!(
                    "{e} at {:04X}:{:08X} (WHP exit {:#x})",
                    ctx.Cs.Selector, ctx.Rip, exit.ExitReason.0
                ));
            }
        }
    }

    fn handle_exit(
        &mut self,
        cpu: &mut Cpu,
        bus: &mut HostBus,
        exit: &WHV_RUN_VP_EXIT_CONTEXT,
    ) -> Result<(), String> {
        let ctx = &exit.VpContext;
        let p = &self.partition;
        // SAFETY: each SDK union field is read only in its matching exit arm.
        match exit.ExitReason {
            WHvRunVpExitReasonCanceled => Ok(()),
            WHvRunVpExitReasonX64InterruptWindow => {
                self.window_requested = false;
                Ok(())
            }
            WHvRunVpExitReasonX64Halt => {
                cpu.halted = true;
                Ok(())
            }
            WHvRunVpExitReasonX64IoPortAccess => {
                let io = unsafe { &exit.Anonymous.IoPortAccess };
                let access = unsafe { io.AccessInfo.AsUINT32 };
                if access & 0x10 != 0 {
                    // Decide before invoking any port callback. Replaying a
                    // partially consumed FIFO through another engine loses data.
                    io::string_io(p, cpu, bus, ctx)
                } else if io.PortNumber == 0x5286 && io.Rax as u32 == 0x21363872 && access & 31 == 8
                {
                    p.magic(cpu, bus, ctx)
                } else {
                    bus.begin_io_instruction(bus.current_step, io.PortNumber);
                    io::emulate(p, bus, exit)
                }
                .map_err(|error| {
                    let n = usize::from(io.InstructionByteCount).min(io.InstructionBytes.len());
                    format!(
                        "{error} (port {:#x}, access {access:#x}, bytes {:02X?}, flags {:#x})",
                        io.PortNumber,
                        &io.InstructionBytes[..n],
                        ctx.Rflags
                    )
                })
            }
            WHvRunVpExitReasonMemoryAccess => io::emulate(p, bus, exit),
            WHvRunVpExitReasonX64Cpuid => {
                let c = unsafe { exit.Anonymous.CpuidAccess };
                if c.Rax as u32 == 0x40000001 && c.Rdx as u32 == 0x5286 {
                    return p.magic(cpu, bus, ctx);
                }
                cpu.set_reg(Reg32::Eax, c.Rax as u32);
                cpu.set_reg(Reg32::Ecx, c.Rcx as u32);
                cpuid(cpu, self.advertise_fxsr);
                p.write(
                    [
                        WHvX64RegisterRax,
                        WHvX64RegisterRcx,
                        WHvX64RegisterRdx,
                        WHvX64RegisterRbx,
                    ],
                    std::array::from_fn(|i| u64::from(cpu.regs[i])),
                )?;
                p.advance(ctx)
            }
            WHvRunVpExitReasonX64MsrAccess => {
                p.msr(cpu, bus, ctx, unsafe { &exit.Anonymous.MsrAccess })
            }
            WHvRunVpExitReasonX64Rdtsc => {
                let tsc = bus.clock.read_tsc(0);
                p.write(
                    [WHvX64RegisterRax, WHvX64RegisterRdx],
                    [tsc & 0xffffffff, tsc >> 32],
                )?;
                if unsafe { exit.Anonymous.ReadTsc.RdtscInfo.AsUINT64 } & 1 != 0 {
                    p.write(
                        [WHvX64RegisterRcx],
                        [unsafe { exit.Anonymous.ReadTsc.TscAux }],
                    )?;
                }
                p.advance(ctx)
            }
            _ => Err("WHP stopped the guest".into()),
        }
    }
}
