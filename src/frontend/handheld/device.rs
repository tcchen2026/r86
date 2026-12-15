//! The handheld's screen and keyboard interface, and stop signals.
use std::sync::atomic::{AtomicBool, Ordering};

use super::ui::{Canvas, Rect};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VmDisplay {
    #[default]
    Lcd,
    Hdmi,
    Term512,
}

impl VmDisplay {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lcd => "LCD",
            Self::Hdmi => "HDMI",
            Self::Term512 => "Ext-LCD(Term512)",
        }
    }
}

/// Screen and keyboard of the handheld (or of a desktop window imitating it).
pub trait Device {
    fn size(&self) -> (i32, i32);
    fn auto_refresh_hz(&self) -> u8 {
        60
    }
    fn guest_frame_slot(&self, elapsed: std::time::Duration, hz: u8) -> u64 {
        (elapsed.as_nanos() * u128::from(hz) / 1_000_000_000) as u64
    }
    /// Framebuffer samples across one square layout pixel.
    fn horizontal_samples(&self) -> i32 {
        1
    }
    fn present(&mut self, canvas: &Canvas) -> Result<(), String>;
    #[cfg(target_os = "horizon")]
    fn present_graphics(
        &mut self,
        map: &std::sync::Arc<super::ctr_display::ScaleMap>,
        rows: r86::devices::vga::VgaRows<'_>,
        strip: &[u16],
    ) -> Result<(), String>;
    /// The local UI and optional guest pixels. Menus use `present`.
    fn present_vm(&mut self, canvas: &Canvas, _guest: Option<&Canvas>) -> Result<(), String> {
        self.present(canvas)
    }
    fn display_choices(&self) -> Vec<VmDisplay> {
        Vec::new()
    }
    fn display(&self) -> VmDisplay {
        VmDisplay::Lcd
    }
    fn guest_size(&self) -> (i32, i32) {
        self.size()
    }
    /// Local background beneath session controls when the lid owns the guest.
    fn guest_notice(&self) -> Option<&Canvas> {
        None
    }
    fn set_display(&mut self, _output: VmDisplay, _vm_name: &str) -> Result<(), String> {
        Ok(())
    }
    fn take_display_disconnect(&mut self) -> Option<VmDisplay> {
        None
    }
    /// Whether the guest frame is shown as its own scaled layer
    /// (present_frame) instead of being drawn into the UI canvas.
    fn guest_layer(&self) -> bool {
        false
    }
    /// Show the guest above the optional on-screen keyboard and draw
    /// `ui_area` over it. Both UI rectangles use canvas coordinates.
    /// Only called when guest_layer is true.
    fn present_frame(
        &mut self,
        _rgba: &[u8],
        _info: r86::devices::VgaModeInfo,
        _stretch: bool,
        _keyboard: Option<Rect>,
        _ui: &Canvas,
        _ui_area: Option<Rect>,
    ) -> Result<(), String> {
        unreachable!("present_frame without a guest layer")
    }
    /// Relative pointer motion since the last call (a controller stick).
    fn pointer_motion(&mut self) -> (i32, i32) {
        (0, 0)
    }
    /// Sleep until input arrives, a stop is requested, or the timeout ends.
    fn wait(&mut self, timeout_ms: i32);
    /// Append pending key events, as evdev codes, without blocking.
    fn read(&mut self, out: &mut Vec<KeyEvent>);
    /// The chord that opens the in-VM menu, for on-screen hints.
    fn menu_keys(&self) -> &'static str;
    /// Mouse and menu controls as (control, action) rows, for the VM menu's
    /// help screen.
    fn help(&self) -> &'static [(&'static str, &'static str)];
}

#[derive(Clone, Copy, Debug)]
pub struct KeyEvent {
    pub code: u16,
    /// 0 release, 1 press, 2 autorepeat.
    pub value: i32,
}

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(not(target_os = "horizon"))]
extern "C" fn on_stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// SIGTERM (the launcher's hold-ESC exit), SIGINT and SIGHUP request a clean
/// stop. Without SA_RESTART, a blocked poll returns at once.
#[cfg(not(target_os = "horizon"))]
pub fn install_stop_signals() {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic, which is signal-safe.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_stop as *const () as usize;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

pub fn request_stop() {
    STOP.store(true, Ordering::Relaxed);
}

pub fn stop_requested() -> bool {
    STOP.load(Ordering::Relaxed)
}

#[cfg(any(target_os = "horizon", test))]
pub fn vblank_slot(counter: u32, hz: u8) -> u64 {
    u64::from(counter / (60 / u32::from(hz)))
}

#[cfg(test)]
mod refresh_tests {
    #[test]
    fn refresh_hz_divides_top_screen_vblanks() {
        for (hz, divisor) in [(10, 6), (20, 3), (30, 2), (60, 1)] {
            for n in 0..=60 {
                assert_eq!(super::vblank_slot(n, hz), u64::from(n / divisor));
            }
        }
    }
}
