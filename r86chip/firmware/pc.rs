//! The same PC and observation boundaries for the RV32 firmware and its host
//! interpreter oracle. All disk writes terminate in independent frozen overlays.
use r86::{
    disk::Disk,
    machine::{BootOrder, GuestStepStatus, Machine},
};

pub const WINDOW: u64 = 10_000_000;
pub const CALL: u32 = 0x5238_3650;
pub const COMPARE: u32 = 3;
pub const FRAME: u32 = 4;

// Synchronous native word port. Write an LBA to READ or WRITE and
// transfer one sector through DATA in address order. FLUSH takes zero.
pub const READ: u32 = 0x8000_0000;
pub const WRITE: u32 = READ + 4;
pub const FLUSH: u32 = READ + 8;
pub const DATA: u32 = READ + 12;

pub fn boot(machine: &mut Machine, disk: Disk) {
    machine.set_boot_order(BootOrder::DiskFirst);
    machine
        .load_bios_rom(include_bytes!("../../firmware/seabios/bios.bin"))
        .unwrap();
    machine
        .load_option_rom(
            0xc0000,
            include_bytes!("../../firmware/seabios/vgabios-stdvga.bin"),
        )
        .unwrap();
    machine.attach_secondary_cdrom(Default::default());
    machine.attach_disk(disk);
    machine.reset_bios();
    // Same deterministic clock as the Windows capacity capture.
    #[cfg(feature = "clock-rate")]
    machine
        .set_deterministic_clock_rate(core::num::NonZeroU32::new(6).unwrap(), 800_000_000)
        .unwrap();
}

pub fn slice(machine: &mut Machine, limit: u64) {
    let step = machine.step_count();
    let budget = (limit - step).min(4096).min(WINDOW - step % WINDOW);
    let report = machine.run_until_serial_output(budget).unwrap();
    // A HLT at the last step of a slice returns before the next timer poll.
    assert!(
        (report.stop.is_none()
            || (matches!(report.stop, Some(GuestStepStatus::Halted)) && report.ran == budget))
            && machine.step_count() > step,
        "PC stopped at {step}: {report:?}"
    );
}
