//! TERM512 guest output on the CardputerZero expansion header.
//! CapTFT settings follow AREA512's [area512_display.cpp](https://github.com/engneer-hamachan/area512/blob/main/components/area512_hal/captft/gfx/area512_display.cpp).
//! The initialization sequence is list0 in M5GFX's [Panel_ST7789.hpp](https://github.com/m5stack/M5GFX/blob/master/src/lgfx/v1/panel/Panel_ST7789.hpp).
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use super::ui::Canvas;

pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 240;
const SPI: &str = "/dev/spidev0.1";
const POWER: &str = "/sys/class/leds/ext_5v_out/brightness";
const MUX: &str = "/sys/class/leds/ext_usb_gpio_fun/brightness";

/// The board exposes the expansion header even when the lid is absent.
pub fn available() -> bool {
    cfg!(target_os = "linux") && [SPI, POWER, MUX].iter().all(|p| Path::new(p).exists())
}

struct Pending {
    pixels: Vec<u16>,
    ready: bool,
    closing: bool,
}

pub struct Term512 {
    pending: Arc<(Mutex<Pending>, Condvar)>,
    writer: Option<JoinHandle<()>>,
}

impl Term512 {
    #[cfg(target_os = "linux")]
    pub fn open() -> Result<Self, String> {
        let mut panel = linux::Panel::open().map_err(|e| format!("SPI LCD: {e}"))?;
        let pending = Arc::new((
            Mutex::new(Pending {
                pixels: vec![0; WIDTH * HEIGHT],
                ready: false,
                closing: false,
            }),
            Condvar::new(),
        ));
        let shared = Arc::clone(&pending);
        // Keep only the latest guest image while the SPI bus is busy. The
        // writer owns the peripheral and never accesses the VM or input.
        let writer = std::thread::Builder::new()
            .name("term512".into())
            .spawn(move || {
                let (lock, wake) = &*shared;
                let mut frame = vec![0; WIDTH * HEIGHT];
                let mut previous = vec![0; WIDTH * HEIGHT];
                let mut first = true;
                loop {
                    {
                        let state = lock.lock().unwrap();
                        let mut state = wake.wait_while(state, |s| !s.ready && !s.closing).unwrap();
                        if state.closing {
                            break;
                        }
                        std::mem::swap(&mut frame, &mut state.pixels);
                        state.ready = false;
                    }
                    if let Err(err) = panel.draw(&frame, (!first).then_some(&previous)) {
                        eprintln!("r86: SPI LCD write: {err}");
                        break;
                    }
                    first = false;
                    std::mem::swap(&mut frame, &mut previous);
                }
            })
            .map_err(|e| format!("SPI LCD writer: {e}"))?;
        Ok(Self {
            pending,
            writer: Some(writer),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open() -> Result<Self, String> {
        Err("SPI LCD requires a CardputerZero".into())
    }

    pub fn present(&self, guest: Option<&Canvas>) {
        let (lock, wake) = &*self.pending;
        let mut state = lock.lock().unwrap();
        match guest {
            Some(guest) => state.pixels.copy_from_slice(&guest.pixels),
            None => state.pixels.fill(0),
        }
        state.ready = true;
        wake.notify_one();
    }

    pub fn failed(&self) -> bool {
        self.writer.as_ref().is_some_and(JoinHandle::is_finished)
    }
}

impl Drop for Term512 {
    fn drop(&mut self) {
        let (lock, wake) = &*self.pending;
        lock.lock().unwrap().closing = true;
        wake.notify_one();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::thread::sleep;
    use std::time::Duration;

    use super::{HEIGHT, MUX, POWER, SPI, WIDTH};

    // GPIO v2 masks index the offsets in the line request.
    const OFFSETS: [u32; 2] = [22, 26];
    const DC: u64 = 1 << 0;
    const RESET: u64 = 1 << 1;
    const INPUT: u64 = 1 << 2;
    const OUTPUT: u64 = 1 << 3;
    // Six RGB565 scanlines fit the stock 4096-byte spidev transfer buffer.
    const ROWS: usize = 6;
    const STRIP: usize = ROWS * WIDTH;

    // linux/gpio.h. Both lines use the same flags and zero attributes.
    #[repr(C, align(8))]
    #[derive(Default)]
    struct LineConfig {
        flags: u64,
        num_attrs: u32,
        padding: [u32; 5],
        attrs: [[u64; 3]; 10], // Ten unused 24-byte gpio_v2_line_config_attribute slots.
    }

    #[repr(C)]
    struct LineRequest {
        offsets: [u32; 64],
        consumer: [u8; 32],
        config: LineConfig,
        num_lines: u32,
        event_buffer_size: u32,
        padding: [u32; 5],
        fd: i32,
    }

    #[repr(C, align(8))]
    struct LineValues {
        bits: u64,
        mask: u64,
    }

    const _: () = {
        assert!(size_of::<LineRequest>() == 592);
        assert!(size_of::<LineConfig>() == 272);
        assert!(size_of::<LineValues>() == 16);
        assert!(std::mem::offset_of!(LineRequest, fd) == 588);
    };

    fn named_error(operation: &str, err: io::Error) -> io::Error {
        io::Error::new(err.kind(), format!("{operation}: {err}"))
    }

    fn led_is_off(path: &str) -> io::Result<bool> {
        let value =
            fs::read_to_string(path).map_err(|e| named_error(&format!("read {path}"), e))?;
        Ok(value.trim() == "0")
    }

    // The argument type also determines the size encoded in the ioctl number.
    macro_rules! ioctl {
        ($name:ident, $encode:ident, $group:expr, $nr:expr, $ty:ty) => {
            fn $name(fd: &impl AsRawFd, arg: &mut $ty) -> io::Result<()> {
                let code = libc::$encode::<$ty>($group, $nr);
                // SAFETY: arg has the UAPI type for this request and is live for the call.
                if unsafe { libc::ioctl(fd.as_raw_fd(), code, std::ptr::from_mut(arg)) } < 0 {
                    return Err(named_error(stringify!($name), io::Error::last_os_error()));
                }
                Ok(())
            }
        };
    }

    ioctl!(spi_ioc_wr_mode, _IOW, b'k' as u32, 1, u8);
    ioctl!(spi_ioc_wr_max_speed_hz, _IOW, b'k' as u32, 4, u32);
    ioctl!(gpio_v2_get_line_ioctl, _IOWR, 0xb4, 0x07, LineRequest);
    ioctl!(gpio_v2_line_set_config_ioctl, _IOWR, 0xb4, 0x0d, LineConfig);
    ioctl!(gpio_v2_line_set_values_ioctl, _IOWR, 0xb4, 0x0f, LineValues);

    fn request_lines() -> io::Result<OwnedFd> {
        const CONSUMER: &[u8] = b"r86-term512";
        let chip = File::open("/dev/gpiochip0").map_err(|e| named_error("open gpiochip0", e))?;
        let mut request = LineRequest {
            offsets: [0; 64],
            consumer: [0; 32],
            config: LineConfig {
                flags: OUTPUT,
                ..Default::default()
            },
            num_lines: OFFSETS.len() as u32,
            event_buffer_size: 0,
            padding: [0; 5],
            fd: 0,
        };
        request.offsets[..OFFSETS.len()].copy_from_slice(&OFFSETS);
        request.consumer[..CONSUMER.len()].copy_from_slice(CONSUMER);
        gpio_v2_get_line_ioctl(&chip, &mut request)?;
        // SAFETY: the successful ioctl returned a newly owned line fd in request.fd.
        Ok(unsafe { OwnedFd::from_raw_fd(request.fd) })
    }

    pub(super) struct Panel {
        pins: OwnedFd,
        spi: File,
    }

    impl Panel {
        pub(super) fn open() -> io::Result<Self> {
            if !led_is_off(MUX)? {
                return Err(io::Error::other("Set the EXT port to GPIO mode"));
            }
            let spi = File::options()
                .read(true)
                .write(true)
                .open(SPI)
                .map_err(|e| named_error("open spidev0.1", e))?;
            spi_ioc_wr_mode(&spi, &mut 0)?;
            spi_ioc_wr_max_speed_hz(&spi, &mut 20_000_000)?;
            let power_was_off = led_is_off(POWER)?;
            let mut panel = Self {
                spi,
                pins: request_lines()?,
            };
            if power_was_off {
                fs::write(POWER, "1\n").map_err(|e| named_error("enable EXT 5 V", e))?;
            }
            sleep(Duration::from_millis(150));
            if led_is_off(POWER)? {
                return Err(io::Error::other("EXT 5 V did not turn on"));
            }
            for (high, ms) in [(true, 30), (false, 30), (true, 150)] {
                panel.set_line(RESET, high)?;
                sleep(Duration::from_millis(ms));
            }
            let init: &[(u8, &[u8])] = &[
                (0xb7, &[0x35]),
                (0xbb, &[0x28]),
                (0xc0, &[0x0c]),
                (0xc2, &[0x01, 0xff]),
                (0xc3, &[0x10]),
                (0xc4, &[0x20]),
                (0xd0, &[0xa4, 0xa1]),
                (0xb0, &[0x00, 0xc0]), // Big-endian RGB565.
                (
                    0xe0,
                    &[
                        0xd0, 0x00, 0x02, 0x07, 0x0a, 0x28, 0x32, 0x44, 0x42, 0x06, 0x0e, 0x12,
                        0x14, 0x17,
                    ],
                ),
                (
                    0xe1,
                    &[
                        0xd0, 0x00, 0x02, 0x07, 0x0a, 0x28, 0x31, 0x54, 0x47, 0x0e, 0x1c, 0x17,
                        0x1b, 0x1e,
                    ],
                ),
                (0x11, &[]),
            ];
            for &(cmd, data) in init {
                panel.command(cmd, data)?;
            }
            sleep(Duration::from_millis(130));
            panel.command(0x38, &[])?;
            panel.command(0x29, &[])?;
            panel.command(0x20, &[])?;
            panel.command(0x3a, &[0x55])?; // 16-bit RGB565.
            panel.command(0x36, &[0x6c])?; // Rotation 1, MV | MX | MH | BGR.
            panel.command(0x2a, &[0, 0, 1, 0x3f])?; // Columns 0..319.
            Ok(panel)
        }

        fn set_line(&self, mask: u64, high: bool) -> io::Result<()> {
            let mut value = LineValues {
                bits: if high { mask } else { 0 },
                mask,
            };
            gpio_v2_line_set_values_ioctl(&self.pins, &mut value)
        }

        fn write(&self, data: &[u8]) -> io::Result<()> {
            (&self.spi)
                .write_all(data)
                .map_err(|e| named_error("write spidev0.1", e))
        }

        fn command(&mut self, cmd: u8, data: &[u8]) -> io::Result<()> {
            self.set_line(DC, false)?;
            self.write(&[cmd])?;
            self.set_line(DC, true)?;
            self.write(data)
        }

        pub(super) fn draw(&mut self, pixels: &[u16], previous: Option<&[u16]>) -> io::Result<()> {
            let mut wire = [0; STRIP * 2];
            for (i, strip) in pixels.chunks_exact(STRIP).enumerate() {
                if previous.is_some_and(|p| &p[i * STRIP..(i + 1) * STRIP] == strip) {
                    continue;
                }
                for (dest, pixel) in wire.chunks_exact_mut(2).zip(strip) {
                    dest.copy_from_slice(&pixel.to_be_bytes());
                }
                let y = i * ROWS;
                debug_assert!(y + ROWS <= HEIGHT);
                self.command(0x2b, &[0, y as u8, 0, (y + ROWS - 1) as u8])?;
                self.command(0x2c, &[])?;
                self.write(&wire)?;
            }
            Ok(())
        }
    }

    impl Drop for Panel {
        fn drop(&mut self) {
            if let Err(err) = self.command(0x28, &[]) {
                eprintln!("r86: turn off TERM512 display: {err}");
            }
            let mut inputs = LineConfig {
                flags: INPUT,
                ..Default::default()
            };
            if let Err(err) = gpio_v2_line_set_config_ioctl(&self.pins, &mut inputs) {
                eprintln!("r86: release TERM512 GPIO: {err}");
            }
            // The backlight is wired to the expansion supply.
            if let Err(err) = fs::write(POWER, "0\n") {
                eprintln!("r86: turn off TERM512 power: {err}");
            }
        }
    }
}
