//! Guest display and input. The image and absolute pointing use the same viewport.
use super::evdev;
use super::runner::{Command, Frame};
use super::session::Session;
use gtk::gdk::prelude::*;
use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use r86::devices::Ps2ButtonState;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Scaling {
    #[default]
    Aspect,
    Stretch,
    Integer,
}

#[derive(Clone, Copy)]
struct Viewport {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Viewport {
    fn new(width: f64, height: f64, guest: (i32, i32), scaling: Scaling, dpi: f64) -> Self {
        let (gw, gh) = (f64::from(guest.0), f64::from(guest.1));
        let (w, h) = match scaling {
            Scaling::Stretch => (width, height),
            Scaling::Integer => {
                let factor = ((width / gw).min(height / gh) * dpi).floor().max(1.) / dpi;
                (gw * factor, gh * factor)
            }
            Scaling::Aspect => {
                let ratio = if matches!(guest.1, 200 | 400) {
                    4. / 3.
                } else {
                    gw / gh
                };
                (width.min(height * ratio), height.min(width / ratio))
            }
        };
        Self {
            x: ((width - w) * 0.5).floor(),
            y: ((height - h) * 0.5).floor(),
            w,
            h,
        }
    }

    fn position(&self, (x, y): (f64, f64)) -> (u16, u16) {
        let scale = |p: f64, start: f64, len: f64| {
            ((p - start) / (len - 1.).max(1.) * 65535.).clamp(0., 65535.) as u16
        };
        (scale(x, self.x, self.w), scale(y, self.y, self.h))
    }
}

#[derive(Default)]
pub(super) struct Screen {
    pub area: gtk::DrawingArea,
    pub default_scale: Cell<Scaling>,
    scaling: Cell<Scaling>,
    send_super: Cell<bool>,
    pub smooth: Cell<bool>,
    pub speed: Cell<bool>,
    pub ips: Cell<u64>,
    pub absolute: Cell<bool>,
    pub captured: Cell<bool>,
    pub size: Cell<(i32, i32)>,
    image: RefCell<Option<cairo::ImageSurface>>,
    serial: Cell<u64>,
    buttons: Cell<u8>,
    last: Cell<(i32, i32)>,
    wheel: Cell<f64>,
}

impl Scaling {
    pub fn from_name(value: &str) -> Self {
        match value {
            "stretch" => Self::Stretch,
            "integer" => Self::Integer,
            _ => Self::Aspect,
        }
    }
}

impl Screen {
    pub fn configure(&self, prefs: &glib::KeyFile) {
        let scale = prefs.string("Desktop", "Scale").ok();
        self.scaling.set(match scale.as_deref() {
            None | Some("vm") => self.default_scale.get(),
            Some(s) => Scaling::from_name(s),
        });
        self.speed
            .set(prefs.boolean("Desktop", "Speed").unwrap_or(false));
        self.smooth
            .set(prefs.boolean("Desktop", "Smooth").unwrap_or(false));
        self.send_super
            .set(prefs.boolean("Desktop", "Super").unwrap_or(false));
        self.area.queue_draw();
    }

    pub fn update(&self, frame: &Frame) -> Result<(), String> {
        let size = (frame.width as i32, frame.height as i32);
        if self.serial.get() == frame.serial || size.0 == 0 || size.1 == 0 {
            return Ok(());
        }
        let mut slot = self.image.borrow_mut();
        if self.size.get() != size {
            let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, size.0, size.1)
                .map_err(|e| e.to_string())?;
            *slot = Some(surface);
            self.size.set(size);
        }
        let surface = slot.as_mut().unwrap();
        let mut bytes = surface.data().map_err(|e| e.to_string())?;
        // Cairo RGB24 stores native-endian 0x00RRGGBB words, four bytes per pixel.
        for (src, dst) in frame.rgba.chunks_exact(4).zip(bytes.chunks_exact_mut(4)) {
            dst.copy_from_slice(&u32::from_be_bytes([0, src[0], src[1], src[2]]).to_ne_bytes());
        }
        self.serial.set(frame.serial);
        self.area.queue_draw();
        Ok(())
    }

    fn viewport(&self) -> Viewport {
        Viewport::new(
            f64::from(self.area.allocated_width()),
            f64::from(self.area.allocated_height()),
            self.size.get(),
            self.scaling.get(),
            f64::from(self.area.scale_factor()),
        )
    }

    fn paint(&self, cr: &cairo::Context) -> Result<(), cairo::Error> {
        cr.set_source_rgb(0., 0., 0.);
        cr.paint()?;
        let image = self.image.borrow();
        let Some(surface) = image.as_ref() else {
            return Ok(());
        };
        let rect = self.viewport();
        cr.save()?;
        cr.rectangle(rect.x, rect.y, rect.w, rect.h);
        cr.clip();
        cr.translate(rect.x, rect.y);
        cr.scale(
            rect.w / f64::from(surface.width()),
            rect.h / f64::from(surface.height()),
        );
        cr.set_source_surface(surface, 0., 0.)?;
        cr.source().set_extend(cairo::Extend::Pad);
        cr.source().set_filter(
            if self.smooth.get() || rect.w < f64::from(surface.width()) {
                cairo::Filter::Bilinear
            } else {
                cairo::Filter::Nearest
            },
        );
        cr.paint()?;
        cr.restore()?;
        if self.speed.get() {
            cr.set_source_rgba(0., 0., 0., 0.72);
            cr.rectangle(8., 8., 126., 24.);
            cr.fill()?;
            cr.set_source_rgb(1., 1., 1.);
            cr.set_font_size(14.);
            cr.move_to(15., 25.);
            cr.show_text(&format!("{:.1} MIPS", self.ips.get() as f64 / 1e6))?;
        }
        Ok(())
    }

    fn capture(&self, point: (f64, f64)) {
        let Some(window) = self.area.window() else {
            return;
        };
        let Some(seat) = window.display().default_seat() else {
            return;
        };
        let cursor = gdk::Cursor::for_display(&window.display(), gdk::CursorType::BlankCursor);
        if seat.grab(
            &window,
            gdk::SeatCapabilities::POINTER,
            false,
            cursor.as_ref(),
            None,
            None,
        ) == gdk::GrabStatus::Success
        {
            self.captured.set(true);
            self.last.set((point.0 as i32, point.1 as i32));
        }
    }

    fn relative(&self, point: (f64, f64)) -> (i32, i32) {
        let (x, y) = (point.0 as i32, point.1 as i32);
        let previous = self.last.replace((x, y));
        let (w, h) = (self.area.allocated_width(), self.area.allocated_height());
        // Only X11 permits warping. Recenter at the edge, ignoring the synthetic motion.
        if (x < 8 || x >= w - 8 || y < 8 || y >= h - 8)
            && w > 32
            && h > 32
            && let Some(window) = self.area.window()
            && window.display().type_().name() == "GdkX11Display"
            && let Some(device) = window.display().default_seat().and_then(|s| s.pointer())
        {
            let (cx, cy) = window.root_coords(w / 2, h / 2);
            self.last.set((w / 2, h / 2));
            device.warp(&window.screen(), cx, cy);
        }
        (x - previous.0, y - previous.1)
    }
}

impl Session {
    pub(super) fn release_input(&self) {
        let s = &self.screen;
        if s.captured.replace(false)
            && let Some(seat) = s.area.display().default_seat()
        {
            seat.ungrab();
        }
        s.buttons.set(0);
        s.wheel.set(0.);
        self.send(Command::ReleaseInput);
    }

    fn mouse(&self, point: (f64, f64), button: Option<(u32, bool)>, wheel: i16) {
        let s = &self.screen;
        if let Some((_, true)) = button {
            s.area.grab_focus();
            if !s.absolute.get() && !s.captured.get() {
                s.capture(point);
                return;
            }
        }
        let mut buttons = s.buttons.get();
        if let Some((key, down)) = button {
            let mask = match key {
                1 => 1,
                2 => 4,
                3 => 2,
                _ => return,
            };
            if down {
                buttons |= mask
            } else {
                buttons &= !mask
            }
            s.buttons.set(buttons);
        }
        if s.absolute.get() && s.size.get().0 > 0 {
            let (x, y) = s.viewport().position(point);
            self.send(Command::Pointer(x, y, buttons, wheel));
        } else if s.captured.get() {
            let (dx, dy) = s.relative(point);
            self.send(Command::Mouse(
                dx,
                dy,
                Ps2ButtonState {
                    left: buttons & 1 != 0,
                    right: buttons & 2 != 0,
                    middle: buttons & 4 != 0,
                },
            ));
        }
    }

    fn keyboard(&self, e: &gdk::EventKey, down: bool) -> glib::Propagation {
        use gdk::keys::constants::{Alt_L, Alt_R, Control_L, Control_R, F11};
        if down && e.keyval() == F11 && e.state().contains(gdk::ModifierType::CONTROL_MASK) {
            self.release_input();
            self.fullscreen();
            return glib::Propagation::Stop;
        }
        if down
            && self.screen.captured.get()
            && (([Control_L, Control_R].contains(&e.keyval())
                && e.state().contains(gdk::ModifierType::MOD1_MASK))
                || ([Alt_L, Alt_R].contains(&e.keyval())
                    && e.state().contains(gdk::ModifierType::CONTROL_MASK)))
        {
            self.release_input();
            return glib::Propagation::Stop;
        }
        // Linux XKB keycodes use the evdev code plus eight on X11 and Wayland.
        let Some(code) = e.hardware_keycode().checked_sub(8) else {
            return glib::Propagation::Proceed;
        };
        if matches!(code, 125 | 126) && !self.screen.send_super.get() {
            return glib::Propagation::Proceed;
        }
        if let Some(key) = evdev::guest_key(code) {
            self.send(Command::Key(key, down));
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    pub(super) fn connect_screen(self: &Rc<Self>) {
        let area = &self.screen.area;
        area.set_can_focus(true);
        area.add_events(
            gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK,
        );
        area.connect_draw(glib::clone!(@weak self as s => @default-return glib::Propagation::Proceed, move |_, cr| {
            if let Err(e) = s.screen.paint(cr) { s.message(&e.to_string()); }
            glib::Propagation::Stop
        }));
        area.connect_key_press_event(
            glib::clone!(@weak self as s => @default-return glib::Propagation::Proceed,
            move |_, e| s.keyboard(e, true)),
        );
        area.connect_key_release_event(
            glib::clone!(@weak self as s => @default-return glib::Propagation::Proceed,
            move |_, e| s.keyboard(e, false)),
        );
        area.connect_focus_out_event(
            glib::clone!(@weak self as s => @default-return glib::Propagation::Proceed,
            move |_, _| { s.release_input(); glib::Propagation::Proceed }),
        );
        area.connect_motion_notify_event(
            glib::clone!(@weak self as s => @default-return glib::Propagation::Proceed,
            move |_, e| { s.mouse(e.position(), None, 0); glib::Propagation::Stop }),
        );
        area.connect_button_press_event(
            glib::clone!(@weak self as s => @default-return glib::Propagation::Proceed,
            move |_, e| { s.mouse(e.position(), Some((e.button(), true)), 0); glib::Propagation::Stop }),
        );
        area.connect_button_release_event(glib::clone!(@weak self as s => @default-return glib::Propagation::Proceed,
            move |_, e| { s.mouse(e.position(), Some((e.button(), false)), 0); glib::Propagation::Stop }));
        area.connect_scroll_event(
            glib::clone!(@weak self as s => @default-return glib::Propagation::Proceed, move |_, e| {
                let delta = match e.direction() {
                    gdk::ScrollDirection::Up => -1.,
                    gdk::ScrollDirection::Down => 1.,
                    gdk::ScrollDirection::Smooth => e.delta().1,
                    _ => 0.,
                } + s.screen.wheel.get();
                s.screen.wheel.set(delta.fract());
                if delta.abs() >= 1. { s.mouse(e.position(), None, delta as i16); }
                glib::Propagation::Stop
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_pointer_uses_the_scaled_guest_area() {
        let r = Viewport::new(1280., 720., (320, 200), Scaling::Aspect, 1.);
        assert_eq!((r.x, r.y, r.w, r.h), (160., 0., 960., 720.));
        assert_eq!(r.position((0., 0.)), (0, 0));
        assert_eq!(r.position((1119., 719.)), (65535, 65535));
        let r = Viewport::new(1200., 800., (800, 600), Scaling::Integer, 1.);
        assert_eq!(r.position((200., 100.)), (0, 0));
        assert_eq!(r.position((999., 699.)), (65535, 65535));
    }
}
