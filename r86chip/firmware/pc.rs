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

// Nano write-only scanout registers. COLOR is 0xIIBBGGRR. MODE is the
// first VRAM burst, height and bursts per row in bits 30:16, 15:6 and 5:0.
// One burst is 32 indexed pixels. Zero blanks the picture.
#[cfg(feature = "tang-nano20k")]
pub const DVI_COLOR: u32 = READ + 16;
#[cfg(feature = "tang-nano20k")]
pub const DVI_MODE: u32 = READ + 20;

pub fn boot(machine: &mut Machine, disk: Disk, ticks: u32, no_cdrom: bool) {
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
    if !no_cdrom {
        machine.attach_secondary_cdrom(Default::default());
    }
    machine.attach_disk(disk);
    machine.reset_bios();
    #[cfg(feature = "clock-rate")]
    {
        use core::num::NonZeroU32;
        let (rate, from) = match NonZeroU32::new(ticks) {
            Some(rate) => (rate, 0),
            None => (NonZeroU32::new(6).unwrap(), 800_000_000),
        };
        machine.set_deterministic_clock_rate(rate, from).unwrap();
    }
    #[cfg(not(feature = "clock-rate"))]
    assert_eq!(ticks, 0, "clock-rate required");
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
