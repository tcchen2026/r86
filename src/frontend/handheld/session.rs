//! A running VM on the handheld screen. One thread interleaves guest slices,
//! keyboard input, display updates and remote-management requests. The
//! in-VM menu (Fn+Esc, Start on a controller, or Ctrl+Alt+M on other
//! keyboards) pauses the guest.
//!
//! Remote management serves the r86 web console (ws_frontend::Remote) on the
//! Wi-Fi: screen, keyboard, mouse, power, virtual CD and, while the VM is off,
//! its disk's files. While it is on, a powered-off VM stays in the session
//! and the panel shows the address instead of returning to the library.
//!
//! A fatal error ends the session with a report in the run's log
//! (run_log.rs); clean runs also save events after an undefined opcode, or in
//! debug builds after native-JIT execution.
use std::cell::RefCell;
use std::fs::File;
use std::net::TcpListener;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use r86::devices::{Ps2ButtonState, RenderMode, VgaModeInfo};
use r86::machine::{GuestStepStatus, Machine};

use super::device::{Device, KeyEvent, VmDisplay, stop_requested};
use super::keymap;
use super::osk::Osk;
use super::screens::{Action, Ctx, Outcome, OverlayLabels, Stack, VmOverlay};
use super::text80;
use super::ui::{self, BLACK, Canvas, Font, Rect, TEXT};
use crate::guest_os;
use crate::keys::{InputKey, inject_input_key};
use crate::run_log;
use crate::vm_store::{self, Vm};
use crate::ws_frontend::Remote;

/// Guest instructions between input polls: a few milliseconds on a Cortex-A53.
const SLICE_STEPS: u64 = if cfg!(target_os = "horizon") {
    32_768
} else {
    200_000
};
const TOAST: Duration = Duration::from_secs(4);
/// The shared VGA BIOS offers twice the CardputerZero panel size, 640x340,
/// at 16 bpp (1A0h) and 32 bpp (1A3h).
const HANDHELD_VGA_BIOS: &str = "vgabios-stdvga.bin";
/// The guest tools disc, installed beside the firmware by ports/share.sh.
const TOOLS_ISO: &str = "r86_tools.iso";
/// Remote management listens on the first free port.
const REMOTE_PORTS: std::ops::RangeInclusive<u16> = 8086..=8095;
/// How often a held session checks for remote requests: quickly while a
/// browser is connected, slowly otherwise to save the battery.
const REMOTE_POLL_MS: i32 = 20;
const REMOTE_IDLE_MS: i32 = 200;

pub enum End {
    PoweredOff,
    TurnedOff,
    Signal,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Aspect,
    Stretch,
    Integer,
}

impl View {
    fn label(self) -> &'static str {
        match self {
            View::Aspect => "keep aspect",
            View::Stretch => "stretch",
            View::Integer => "integer",
        }
    }
}

/// The rows the integer view shows of a graphics frame taller than the panel.
#[derive(Clone, Copy)]
enum Crop {
    Upper,
    Middle,
    Lower,
}

impl Crop {
    fn label(self) -> &'static str {
        match self {
            Crop::Upper => "upper",
            Crop::Middle => "middle",
            Crop::Lower => "lower",
        }
    }
}

#[derive(Default)]
struct Modifiers {
    fn_key: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
}

struct Session<'a> {
    vm: Vm,
    machine: Machine,
    network: Option<r86::network::UserNetwork>,
    audio: r86::audio_output::AudioOutput,
    ctx: &'a Ctx,
    view: View,
    crop: Crop,
    /// Keys this frontend holds down in the guest, by evdev code.
    held: Vec<(u16, InputKey)>,
    buttons: Ps2ButtonState,
    /// Approximate guest pointer position, for wide frames at integer scale.
    pointer: (i32, i32),
    modifiers: Modifiers,
    rgba: Vec<u8>,
    scanout: r86::scanout::Scanout,
    guest_layout: Option<(Rect, Rect)>,
    frame: (i32, i32),
    guest: Canvas,
    overlay: Option<Stack>,
    labels: Rc<RefCell<OverlayLabels>>,
    toast: Option<(String, Instant)>,
    redraw: bool,
    reset_count: u64,
    /// Drawing 80-column text natively, so the cursor blinks.
    native_text: bool,
    blink_phase: u128,
    remote: Option<Remote>,
    #[cfg(target_os = "horizon")]
    remote_start: Option<std::thread::JoinHandle<Result<Remote, String>>>,
    /// What the panel last showed for a remote-held VM: (off, clients).
    remote_shown: Option<(bool, usize)>,
    /// The last display mode shown, for the run's events.
    display: Option<VgaModeInfo>,
    /// The on-screen keyboard; it keeps its selection while hidden.
    osk: Osk,
    osk_shown: bool,
}

/// Run `vm` until it powers off, the user turns it off, or a stop signal.
/// With `remote`, the VM starts powered off under remote management. An
/// error names the report in the run's log.
pub fn run(
    vm: Vm,
    ctx: &Ctx,
    device: &mut dyn Device,
    canvas: &mut Canvas,
    remote: bool,
) -> Result<End, String> {
    let _lock = vm_store::lock_vm(&vm.directory)?;
    run_log::start(&ctx.logs, &vm);
    let end = run_locked(vm, ctx, device, canvas, remote).map_err(|error| {
        // Reported already, unless the machine was never built.
        match run_log::fatal(&error, None, None) {
            Some(log) => format!("{error}\n\nDetails: {}", log.display()),
            None => error,
        }
    });
    run_log::end();
    end
}

fn run_locked(
    mut vm: Vm,
    ctx: &Ctx,
    device: &mut dyn Device,
    canvas: &mut Canvas,
    remote: bool,
) -> Result<End, String> {
    // Remote management also serves the disk's files, so a moved or deleted
    // CD image leaves the drive empty for this session instead of failing.
    let missing_cd = remote && vm.iso.as_ref().is_some_and(|iso| !iso.exists());
    if missing_cd {
        vm.iso = None;
    }
    let mut machine = vm.machine(&ctx.share, HANDHELD_VGA_BIOS)?;
    // Only the CardputerZero panel uses the small mode; TrimUI uses desktop.
    machine.set_recommended_display_mode(Some(if device.size() == (320, 170) {
        r86::machine::RECOMMENDED_CARDPUTER_MODE
    } else {
        r86::machine::RECOMMENDED_DESKTOP_MODE
    }));
    // r86's logo and the engine label for 3 s, as in the apps (ESC: boot menu).
    machine.enable_boot_splash();
    let network = if vm.network {
        machine.attach_network();
        Some(r86::network::UserNetwork::new(&[]).map_err(|e| format!("network: {e}"))?)
    } else {
        None
    };
    let mut audio = r86::audio_output::AudioOutput::handheld();
    audio.set_volume(&mut machine, vm.volume);
    let remote = if remote {
        machine.power_off()?;
        Some(start_remote(ctx.iso.clone(), ctx.share.join(TOOLS_ISO))?)
    } else {
        None
    };
    let view = match vm.scale.as_str() {
        "stretch" => View::Stretch,
        "integer" => View::Integer,
        _ => View::Aspect,
    };
    // Windows keeps its taskbar at the bottom.
    let crop = if guest_os::by_name(&vm.os).id.starts_with("win") {
        Crop::Lower
    } else {
        Crop::Middle
    };
    let mut session = Session {
        reset_count: machine.reset_count(),
        vm,
        machine,
        network,
        audio,
        view,
        crop,
        ctx,
        held: Vec::new(),
        buttons: Ps2ButtonState::default(),
        pointer: (0, 0),
        modifiers: Modifiers::default(),
        rgba: Vec::new(),
        scanout: r86::scanout::Scanout::new(device.sparse_guest_updates()),
        guest_layout: None,
        frame: (0, 0),
        guest: Canvas::with_horizontal_samples(
            canvas.width,
            canvas.height,
            device.horizontal_samples(),
        ),
        overlay: None,
        labels: Rc::new(RefCell::new(OverlayLabels::default())),
        toast: None,
        redraw: true,
        native_text: false,
        blink_phase: 0,
        remote,
        #[cfg(target_os = "horizon")]
        remote_start: None,
        remote_shown: None,
        display: None,
        osk: Osk::new(),
        osk_shown: false,
    };
    if missing_cd {
        session.notify("The CD image is missing; the drive is empty");
    } else if session.remote.is_none() {
        session.notify(&format!("{}: r86 menu", device.menu_keys()));
    }
    let result = session.run(device, canvas);
    #[cfg(target_os = "horizon")]
    super::ctr::release_guest_video();
    run_log::poll(&session.machine);
    let display_closed = device.set_display(VmDisplay::Lcd, &session.vm.name);
    let flushed = session.machine.flush_disks();
    let failed = [
        result.as_ref().err(),
        display_closed.as_ref().err(),
        flushed.as_ref().err(),
    ];
    if let Some(error) = failed.into_iter().flatten().next() {
        run_log::fatal(error, Some(&mut session.machine), None);
    }
    let end = result?;
    display_closed?;
    flushed.map(|()| end)
}

impl Session<'_> {
    fn run(&mut self, device: &mut dyn Device, canvas: &mut Canvas) -> Result<End, String> {
        let mut events = Vec::new();
        let started = Instant::now();
        let mut last_frame = device.guest_frame_slot(Duration::ZERO);
        #[cfg(target_os = "horizon")]
        let mut progress = super::ctr::VmProgress::new(self.machine.step_count());
        loop {
            #[cfg(target_os = "horizon")]
            progress.update(&self.machine);
            #[cfg(target_os = "horizon")]
            if self
                .remote_start
                .as_ref()
                .is_some_and(|job| job.is_finished())
            {
                let job = self.remote_start.take().unwrap();
                let result = job
                    .join()
                    .unwrap_or_else(|_| Err("Remote startup failed".into()));
                self.finish_remote_start(result);
                *self.labels.borrow_mut() = self.current_labels(device);
                self.redraw = true;
            }
            if stop_requested() {
                return Ok(End::Signal);
            }
            device.read(&mut events);
            for event in events.drain(..) {
                if let Some(end) = self.key(event, device)? {
                    return Ok(end);
                }
            }
            if let Some(lost) = device.take_display_disconnect() {
                self.release_guest_input();
                self.refresh_display(device);
                *self.labels.borrow_mut() = self.current_labels(device);
                self.notify(&format!("{} disconnected", lost.label()));
            }
            if self
                .toast
                .as_ref()
                .is_some_and(|(_, until)| Instant::now() >= *until)
            {
                self.toast = None;
                self.redraw = true;
            }
            let (dx, dy) = device.pointer_motion();
            if (dx, dy) != (0, 0) && self.overlay.is_none() && !self.machine.powered_off() {
                self.move_pointer(dx, dy);
            }
            if let Some(remote) = &mut self.remote {
                remote.poll(&mut self.machine);
                if let Some(iso) = remote.take_disc_change() {
                    self.vm.cdrom = true;
                    self.vm.iso = iso;
                    // This session holds the VM lock.
                    self.vm.save_locked()?;
                }
            }
            if self.machine.reset_count() != self.reset_count {
                // A board reset drops device input; forget what we held.
                self.reset_count = self.machine.reset_count();
                #[cfg(target_os = "horizon")]
                {
                    self.scanout.invalidate();
                }
                self.event("reset by the guest or the web console");
                self.forget_input();
            }
            if let Some(overlay) = &mut self.overlay {
                if self.redraw {
                    if device.display() != VmDisplay::Lcd {
                        canvas.fill(ui::BG);
                    } else {
                        canvas.pixels.copy_from_slice(&self.guest.pixels);
                    }
                    overlay.draw(canvas, self.ctx);
                    if let Some((text, _)) = &self.toast {
                        draw_toast(canvas, text, canvas.height, |_, _| {});
                    }
                    if device.display() == VmDisplay::Term512 {
                        let guest = (!self.machine.powered_off()).then_some(&self.guest);
                        device.present_vm(canvas, guest)?;
                    } else {
                        device.present(canvas)?;
                    }
                    self.redraw = false;
                }
                device.wait(self.remote_wait(500));
                continue;
            }
            if self.held_by_remote(device, canvas)? {
                device.wait(self.remote_wait(REMOTE_IDLE_MS));
                continue;
            }
            self.remote_shown = None;
            if let Some(network) = &mut self.network {
                network
                    .poll(&mut self.machine)
                    .map_err(|e| format!("network: {e}"))?;
            }
            let report = match &mut self.remote {
                Some(remote) => remote.run_slice(&mut self.machine, SLICE_STEPS)?,
                None => self.machine.run_steps(SLICE_STEPS)?,
            };
            run_log::poll(&self.machine);
            self.audio.pump(&mut self.machine)?;
            let mut idle = None;
            match report.stop {
                Some(GuestStepStatus::Halted) => {
                    let wait = self.machine.halted_wait_duration();
                    idle = Some(self.network.as_ref().map_or(wait, |n| n.limit_wait(wait)));
                }
                // Remote management keeps a powered-off VM; see held_by_remote.
                Some(GuestStepStatus::PoweredOff) if self.remote.is_some() => self.redraw = true,
                Some(GuestStepStatus::PoweredOff) => return Ok(End::PoweredOff),
                Some(GuestStepStatus::Stopped { message, eip }) => {
                    let at = eip.map_or(String::new(), |eip| format!(" at EIP {eip:#010x}"));
                    let error = format!("The VM stopped{at}: {message}");
                    run_log::fatal(&error, Some(&mut self.machine), eip);
                    return Err(error);
                }
                _ => {}
            }
            let now = Instant::now();
            // VGA blinks the cursor every 16 frames at 60 Hz.
            let phase = started.elapsed().as_millis() / 267;
            if self.native_text && phase != self.blink_phase {
                self.redraw = true;
            }
            self.blink_phase = phase;
            let slot = device.guest_frame_slot(now.duration_since(started));
            if slot != last_frame {
                last_frame = slot;
                if self.redraw || self.scanout.pending(self.machine.vga()) {
                    let note = self.toast.as_ref().map(|(text, _)| text.clone());
                    self.show_frame(device, canvas, note.as_deref())?;
                    self.redraw = false;
                    // A slow drawing pass may have crossed more display slots.
                    last_frame = device.guest_frame_slot(started.elapsed());
                }
            }
            if let Some(idle) = idle {
                device.wait(idle.min(Duration::from_millis(16)).as_millis() as i32);
            }
        }
    }

    /// Under remote management, a powered-off VM shows the console address,
    /// and a VM paused from the browser shows its last frame with a note.
    /// Returns whether the guest must not run now.
    fn held_by_remote(
        &mut self,
        device: &mut dyn Device,
        canvas: &mut Canvas,
    ) -> Result<bool, String> {
        let Some(remote) = &self.remote else {
            return Ok(false);
        };
        let off = self.machine.powered_off();
        if !off && remote.running() {
            return Ok(false);
        }
        let state = (off, remote.clients());
        if self.remote_shown == Some(state) && !self.redraw {
            return Ok(true);
        }
        if off {
            draw_remote_off(canvas, &self.vm.name, &remote.url(), state.1);
            if let Some((text, _)) = &self.toast {
                draw_toast(canvas, text, canvas.height, |_, _| {});
            }
            device.present_vm(canvas, None)?;
        } else {
            let note = self
                .toast
                .as_ref()
                .map_or("Paused from the browser", |(text, _)| text)
                .to_string();
            self.show_frame(device, canvas, Some(&note))?;
        }
        self.remote_shown = Some(state);
        self.redraw = false;
        Ok(true)
    }

    /// Milliseconds to sleep while the guest is not running.
    fn remote_wait(&self, idle: i32) -> i32 {
        match &self.remote {
            Some(remote) if remote.clients() > 0 => REMOTE_POLL_MS,
            Some(_) => idle.min(REMOTE_IDLE_MS),
            None => idle,
        }
    }

    fn notify(&mut self, text: &str) {
        self.toast = Some((text.into(), Instant::now() + TOAST));
        self.redraw = true;
    }

    /// Records an event of this run (run_log.rs), in memory.
    fn event(&self, text: &str) {
        run_log::event(self.machine.step_count(), text);
    }

    /// Present the guest frame with an optional note: as its own scaled
    /// layer when the device has one, else drawn into the UI canvas.
    fn show_frame(
        &mut self,
        device: &mut dyn Device,
        canvas: &mut Canvas,
        note: Option<&str>,
    ) -> Result<(), String> {
        let info = self.machine.vga().mode_info();
        // Blanking flickers during mode sets; the modes themselves are events.
        if info.mode != RenderMode::Blank && self.display != Some(info) {
            self.display = Some(info);
            let mode = format!(
                "{:?} {}x{}x{}",
                info.mode, info.width, info.height, info.bpp
            );
            self.event(&format!("display {mode}"));
        }
        #[cfg(target_os = "horizon")]
        {
            let native_text = info.mode == RenderMode::Text
                && self.view != View::Integer
                && text80::fits(&self.machine.vga().text_snapshot(), &self.guest);
            if info.mode != RenderMode::Blank && info.width != 0 && info.height != 0 && !native_text
            {
                return self.present_gpu_guest(canvas, info, note);
            }
            self.scanout.invalidate();
        }
        let layer = device.guest_layer() && self.render_rgba(info);
        if layer {
            self.guest_layout = None;
            self.native_text = false;
        } else {
            self.render_guest();
            if note.is_none() && !self.osk_shown && device.guest_notice().is_none() {
                return if self.scanout.regions.is_empty() {
                    Ok(())
                } else {
                    device.present_guest_regions(&self.guest, &self.scanout.regions)
                };
            }
            let background = device.guest_notice().unwrap_or(&self.guest);
            canvas.pixels.copy_from_slice(&background.pixels);
        }
        // The keyboard sits at the bottom and a note just above it; on a
        // guest layer only that strip of the canvas is shown.
        let osk = self.osk_shown.then(|| self.osk.draw(canvas, |_, _| {}));
        let bottom = osk.map_or(canvas.height, |area| area.y);
        let toast = note.map(|text| draw_toast(canvas, text, bottom, |_, _| {}));
        if !layer {
            return device.present_vm(canvas, Some(&self.guest));
        }
        let area = match (toast, osk) {
            (Some(toast), Some(osk)) => Some(Rect {
                h: osk.y + osk.h - toast.y,
                ..toast
            }),
            (toast, osk) => toast.or(osk),
        };
        // The guest moves above the keyboard instead of hiding under it.
        let view = Rect {
            x: 0,
            y: 0,
            w: canvas.width,
            h: osk.map_or(canvas.height, |area| area.y),
        };
        let stretch = self.view == View::Stretch;
        device.present_frame(&self.rgba, self.frame, stretch, view, canvas, area)
    }

    #[cfg(target_os = "horizon")]
    fn present_gpu_guest(
        &mut self,
        canvas: &mut Canvas,
        info: VgaModeInfo,
        note: Option<&str>,
    ) -> Result<(), String> {
        let (w, h) = (i32::from(info.width), i32::from(info.height));
        self.guest_layout = None;
        if !self.render_rgba(info) {
            return Err("Invalid 3DS guest scanout".into());
        }
        if self.scanout.regions.is_empty() && !self.redraw {
            return Ok(());
        }
        let (src, dst) = self.guest_rects(w, h, info.mode == RenderMode::Text);
        let backdrop = |c: &mut Canvas, area: Rect| {
            c.rect(area, BLACK);
            if let Some(clip) = dst
                .intersection(Rect {
                    x: 0,
                    y: area.y,
                    w: c.columns(),
                    h: area.h,
                })
                .and_then(|r| r.intersection(c.bounds()))
            {
                c.blit_nearest(dst, &self.rgba, w as usize, src, clip);
            }
        };
        let keyboard = self.osk_shown.then(|| self.osk.draw(canvas, backdrop));
        let bottom = keyboard.map_or(canvas.height, |r| r.y);
        let toast = note.map(|text| draw_toast(canvas, text, bottom, backdrop));
        let mut overlays = [Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        }; 2];
        let mut count = 0;
        for r in [keyboard, toast].into_iter().flatten() {
            let left = r.x.clamp(0, canvas.width);
            let right = (r.x + r.w).clamp(left, canvas.width);
            let top = r.y.clamp(0, canvas.height);
            let end = (r.y + r.h).clamp(top, canvas.height);
            let samples = canvas.columns() / canvas.width;
            overlays[count] = Rect {
                x: left * samples,
                y: top,
                w: (right - left) * samples,
                h: end - top,
            };
            count += 1;
        }
        super::ctr::present_guest(
            &self.rgba,
            (w, h),
            &self.scanout.regions,
            src,
            dst,
            canvas,
            &overlays[..count],
        )
    }

    /// Decode VGA damage into the retained native-resolution image.
    fn render_rgba(&mut self, info: VgaModeInfo) -> bool {
        let (w, h) = (i32::from(info.width), i32::from(info.height));
        self.rgba.resize(w as usize * h as usize * 4, 0);
        if self.native_text {
            self.scanout.invalidate();
            self.native_text = false;
        }
        let rendered = self
            .scanout
            .render(self.machine.vga(), &mut self.rgba)
            .is_some();
        if self.frame != (w, h) {
            self.frame = (w, h);
            self.pointer = (w / 2, h / 2);
        }
        rendered && w != 0 && h != 0 && info.mode != RenderMode::Blank
    }

    fn render_guest(&mut self) {
        let info = self.machine.vga().mode_info();
        // Native 80-column text fills the panel; integer scale shows the
        // 720x400 text 1:1 around the cursor instead.
        if self.view != View::Integer && info.mode == RenderMode::Text {
            let vga = self.machine.vga();
            let text = vga.text_snapshot();
            if text80::fits(&text, &self.guest) {
                let colors: [u16; 16] = std::array::from_fn(|i| {
                    let [r, g, b, _] = vga.attribute_rgba(i as u8);
                    ui::rgb(r, g, b)
                });
                self.guest.fill(BLACK);
                text80::draw(
                    &mut self.guest,
                    &text,
                    &colors,
                    self.blink_phase.is_multiple_of(2),
                );
                self.scanout.observe(vga);
                self.native_text = true;
                self.guest_layout = None;
                self.scanout.regions.clear();
                self.scanout.regions.push(self.guest.bounds());
                return;
            }
        }
        if !self.render_rgba(info) {
            self.guest.fill(BLACK);
            self.guest_layout = None;
            self.scanout.regions.clear();
            self.scanout.regions.push(self.guest.bounds());
            return;
        }
        // On Horizon a CPU menu preview consumed the VGA damage without uploading it.
        #[cfg(target_os = "horizon")]
        {
            self.scanout.invalidate();
        }
        let (w, h) = self.frame;
        let (from, to) = self.guest_rects(w, h, info.mode == RenderMode::Text);
        let full = self.guest_layout.replace((from, to)) != Some((from, to)) || self.redraw;
        if full {
            self.guest.fill(BLACK);
            self.guest
                .blit_region(to, &self.rgba, w as usize, from, from);
            self.scanout.regions.clear();
            self.scanout.regions.push(self.guest.bounds());
        } else {
            self.scanout.regions.retain_mut(|r| {
                if let Some(clip) = self.guest.blit_region(to, &self.rgba, w as usize, from, *r) {
                    *r = clip;
                    true
                } else {
                    false
                }
            });
        }
    }

    /// Source pixels and destination LCD samples for both CPU and GPU presentation.
    fn guest_rects(&self, w: i32, h: i32, text: bool) -> (Rect, Rect) {
        let c = &self.guest;
        let whole = Rect { x: 0, y: 0, w, h };
        match self.view {
            View::Stretch => (
                whole,
                Rect {
                    x: 0,
                    y: 0,
                    w: c.columns(),
                    h: c.height,
                },
            ),
            View::Aspect => (whole, c.aspect_rect(whole).expect("visible guest frame")),
            View::Integer => {
                let k = if w <= c.width {
                    (c.width / w).min(c.height / h).max(1)
                } else {
                    1
                };
                let (fx, fy) = if w > c.width {
                    self.focus(w, h)
                } else {
                    (w / 2, h / 2)
                };
                let (vw, vh) = ((c.width / k).min(w), (c.height / k).min(h));
                let y = match self.crop {
                    _ if text => (fy - vh / 2).clamp(0, h - vh),
                    Crop::Upper => 0,
                    Crop::Middle => (h - vh) / 2,
                    Crop::Lower => h - vh,
                };
                let samples = c.columns() / c.width;
                (
                    Rect {
                        x: (fx - vw / 2).clamp(0, w - vw),
                        y,
                        w: vw,
                        h: vh,
                    },
                    Rect {
                        x: ((c.width - vw * k) / 2) * samples,
                        y: (c.height - vh * k) / 2,
                        w: vw * k * samples,
                        h: vh * k,
                    },
                )
            }
        }
    }

    /// The zoomed view follows the text cursor, or the approximate pointer.
    fn focus(&self, w: i32, h: i32) -> (i32, i32) {
        if self.machine.vga().mode_info().mode == RenderMode::Text {
            let text = self.machine.vga().text_snapshot();
            if let Some((col, row)) = text.cursor {
                let cell_w = w / i32::from(text.cols.max(1));
                let cell_h = h / i32::from(text.rows.max(1));
                return (
                    i32::from(col) * cell_w + cell_w / 2,
                    i32::from(row) * cell_h + cell_h / 2,
                );
            }
        }
        self.pointer
    }

    fn refresh_display(&mut self, device: &dyn Device) {
        let (w, h) = device.guest_size();
        if (w, h) != (self.guest.width, self.guest.height) {
            self.guest = Canvas::with_horizontal_samples(w, h, device.horizontal_samples());
        }
        if device.display() != VmDisplay::Hdmi {
            #[cfg(target_os = "horizon")]
            {
                self.scanout.invalidate();
            }
            self.render_guest();
        }
    }

    fn current_labels(&self, device: &dyn Device) -> OverlayLabels {
        OverlayLabels {
            name: self.vm.name.clone(),
            view: self.view.label(),
            crop: (self.view == View::Integer && !device.guest_layer()).then(|| self.crop.label()),
            display: device.display(),
            display_choices: device.display_choices(),
            cd: self.vm.iso.as_ref().map(|iso| {
                iso.file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            }),
            remote: self.remote.as_ref().map(Remote::url),
            volume: self.vm.volume,
            tools: Some(self.ctx.share.join(TOOLS_ISO)).filter(|iso| iso.is_file()),
        }
    }

    fn key(&mut self, event: KeyEvent, device: &mut dyn Device) -> Result<Option<End>, String> {
        let down = event.value != 0;
        match event.code {
            keymap::FN => self.modifiers.fn_key = down,
            keymap::LEFT_CTRL | keymap::RIGHT_CTRL => self.modifiers.ctrl = down,
            keymap::LEFT_ALT | keymap::RIGHT_ALT => self.modifiers.alt = down,
            keymap::LEFT_SHIFT | keymap::RIGHT_SHIFT => self.modifiers.shift = down,
            _ => {}
        }
        let menu_chord = (self.modifiers.fn_key && event.code == keymap::ESC)
            || (self.modifiers.ctrl && self.modifiers.alt && event.code == keymap::KEY_M)
            || event.code == keymap::MENU;
        if let Some(overlay) = &mut self.overlay {
            if event.value == 1 && menu_chord {
                return self.act(Action::Resume, device);
            }
            let ui_key = (event.value != 0)
                .then(|| keymap::ui_key(event.code, self.modifiers.shift))
                .flatten();
            if let Some(key) = ui_key {
                self.redraw = true;
                match overlay.key(key, self.ctx) {
                    Some(Outcome::Action(action)) => return self.act(action, device),
                    Some(Outcome::Closed) => return self.act(Action::Resume, device),
                    _ => {}
                }
            }
            return Ok(None);
        }
        if let Some(remote) = &mut self.remote
            && self.machine.powered_off()
        {
            match (event.value, event.code) {
                (1, keymap::ENTER) => {
                    remote.power_on(&mut self.machine)?;
                    self.redraw = true;
                }
                (1, keymap::ESC) => return Ok(Some(End::TurnedOff)),
                _ => {}
            }
            return Ok(None);
        }
        if event.value == 1 && menu_chord {
            self.release_guest_input();
            if device.display() != VmDisplay::Hdmi {
                self.render_guest();
            }
            *self.labels.borrow_mut() = self.current_labels(device);
            let overlay = VmOverlay::new(self.labels.clone());
            self.overlay = Some(Stack::new(Box::new(overlay)));
            self.toast = None;
            self.redraw = true;
            return Ok(None);
        }
        let osk_chord = self.modifiers.ctrl && self.modifiers.alt && event.code == keymap::KEY_K;
        if event.code == keymap::OSK || osk_chord {
            if event.value == 1 {
                self.toggle_osk();
            }
            return Ok(None);
        }
        if self.osk_shown
            && let keymap::UP
            | keymap::DOWN
            | keymap::LEFT
            | keymap::RIGHT
            | keymap::ENTER
            | keymap::ESC = event.code
        {
            let osk = &mut self.osk;
            let effects = match (event.code, event.value) {
                (keymap::ENTER, 1) => osk.press(),
                (keymap::ENTER, 2) => osk.repeat(),
                (keymap::ENTER, 0) => osk.release(),
                (keymap::ESC, 1) => {
                    self.toggle_osk();
                    return Ok(None);
                }
                (keymap::ESC | keymap::ENTER, _) => Vec::new(),
                (code, 1 | 2) => {
                    osk.step(code);
                    Vec::new()
                }
                _ => return Ok(None),
            };
            for (code, value) in effects {
                self.guest_key(KeyEvent { code, value });
            }
            self.redraw = true;
            return Ok(None);
        }
        if let keymap::BTN_LEFT | keymap::BTN_RIGHT = event.code {
            if event.value != 2 {
                let down = event.value == 1;
                if event.code == keymap::BTN_LEFT {
                    self.buttons.left = down;
                } else {
                    self.buttons.right = down;
                }
                self.machine.inject_mouse(0, 0, self.buttons);
            }
            return Ok(None);
        }
        if event.code == keymap::ESC && event.value == 1 {
            // Esc stays the guest's; remind the user how to reach r86.
            self.notify(&format!("{}: r86 menu", self.ctx.menu_keys));
        }
        self.guest_key(event);
        Ok(None)
    }

    /// Show or hide the on-screen keyboard; hiding releases its keys.
    fn toggle_osk(&mut self) {
        self.osk_shown = !self.osk_shown;
        if !self.osk_shown {
            for (code, value) in self.osk.release_all() {
                self.guest_key(KeyEvent { code, value });
            }
        }
        self.redraw = true;
    }

    /// After a reset the guest holds nothing; forget what this frontend held.
    fn forget_input(&mut self) {
        self.held.clear();
        self.buttons = Ps2ButtonState::default();
        self.osk.forget();
    }

    /// Press, repeat or release a guest key, tracking what this frontend holds.
    fn guest_key(&mut self, event: KeyEvent) {
        let held = self.held.iter().position(|(code, _)| *code == event.code);
        match (event.value, held) {
            (0, Some(index)) => {
                let (_, key) = self.held.remove(index);
                inject_input_key(&mut self.machine, key, false);
            }
            // Autorepeat re-sends make codes, as a PC keyboard's typematic does.
            (2, Some(index)) => inject_input_key(&mut self.machine, self.held[index].1, true),
            (1, None) => {
                if let Some(key) = keymap::guest_key(event.code) {
                    self.held.push((event.code, key));
                    inject_input_key(&mut self.machine, key, true);
                }
            }
            _ => {}
        }
    }

    /// Move the PS/2 mouse and the approximate pointer that zoomed views follow.
    fn move_pointer(&mut self, dx: i32, dy: i32) {
        self.machine
            .inject_mouse(dx as i16, dy as i16, self.buttons);
        let (w, h) = self.frame;
        self.pointer = (
            (self.pointer.0 + dx).clamp(0, w.max(1) - 1),
            (self.pointer.1 + dy).clamp(0, h.max(1) - 1),
        );
        if self.view == View::Integer {
            self.redraw = true;
        }
    }

    fn release_guest_input(&mut self) {
        for (_, key) in self.held.drain(..) {
            inject_input_key(&mut self.machine, key, false);
        }
        self.osk.forget();
        if self.buttons != Ps2ButtonState::default() {
            self.buttons = Ps2ButtonState::default();
            self.machine.inject_mouse(0, 0, self.buttons);
        }
    }

    fn act(&mut self, action: Action, device: &mut dyn Device) -> Result<Option<End>, String> {
        let mut close = true;
        match action {
            Action::Resume => {
                if let Some(remote) = &mut self.remote
                    && !remote.running()
                    && !self.machine.powered_off()
                {
                    remote.set_running(&self.machine, true);
                }
            }
            Action::CycleView => {
                self.view = match self.view {
                    View::Aspect => View::Stretch,
                    View::Stretch => View::Integer,
                    View::Integer => View::Aspect,
                };
                if self.view == View::Integer {
                    self.pointer = (self.frame.0 / 2, self.frame.1 / 2);
                }
                if device.display() != VmDisplay::Hdmi {
                    self.render_guest();
                }
                close = false;
            }
            Action::CycleCrop => {
                self.crop = match self.crop {
                    Crop::Upper => Crop::Middle,
                    Crop::Middle => Crop::Lower,
                    Crop::Lower => Crop::Upper,
                };
                self.render_guest();
                close = false;
            }
            Action::Display(output) => {
                match device.set_display(output, &self.vm.name) {
                    Ok(()) => self.refresh_display(device),
                    Err(err) => {
                        eprintln!("r86: {}: {err}", output.label());
                        self.notify(&err);
                    }
                }
                close = false;
            }
            Action::CycleVolume => {
                // 100, 75, 50, 25, off, then back to 100.
                let volume = self.vm.volume;
                self.vm.volume = if volume == 0 {
                    100
                } else {
                    (volume - 1) / 25 * 25
                };
                self.audio.set_volume(&mut self.machine, self.vm.volume);
                if let Err(err) = self.vm.save_locked() {
                    eprintln!("r86: cannot save the volume: {err}");
                }
                close = false;
            }
            Action::CtrlAltDel => {
                self.event("Ctrl+Alt+Del");
                for name in ["controlleft", "altleft", "delete"] {
                    crate::keys::inject_named_key(&mut self.machine, name, true)?;
                }
                for name in ["delete", "altleft", "controlleft"] {
                    crate::keys::inject_named_key(&mut self.machine, name, false)?;
                }
            }
            Action::Cd(path) => {
                let result = match &path {
                    Some(path) => File::open(path)
                        .map_err(|err| format!("Cannot open {}: {err}", path.display()))
                        .and_then(|file| self.machine.change_file_cdrom(file)),
                    None => self
                        .machine
                        .change_cdrom(Vec::new())
                        .map_err(str::to_string),
                };
                match result {
                    Ok(()) => {
                        let name = path.as_deref().and_then(std::path::Path::file_name);
                        self.event(&name.map_or("CD ejected".into(), |name| {
                            format!("CD inserted: {}", name.to_string_lossy())
                        }));
                        self.vm.cdrom = true;
                        self.vm.iso = path;
                        // This session holds the VM lock.
                        self.vm.save_locked()?;
                        let name = self.current_labels(device).cd;
                        if let Some(remote) = &mut self.remote {
                            remote.media_changed(&self.machine, name);
                        }
                        self.notify(if self.vm.iso.is_some() {
                            "CD inserted"
                        } else {
                            "CD ejected"
                        });
                    }
                    Err(err) => {
                        self.event(&err);
                        self.notify(&err);
                    }
                }
            }
            Action::PowerButton => {
                self.event("power button");
                self.machine.press_power_button();
                self.notify("Power button pressed");
            }
            Action::Reset => {
                self.event("reset from the menu");
                match &mut self.remote {
                    Some(remote) => remote.reset(&mut self.machine)?,
                    None => self.machine.reboot()?,
                }
                self.reset_count = self.machine.reset_count();
                self.forget_input();
            }
            // Under remote management the VM stays, off, for the browser.
            Action::TurnOff => match &mut self.remote {
                Some(remote) => remote.power_off(&mut self.machine)?,
                None => return Ok(Some(End::TurnedOff)),
            },
            Action::Remote => {
                if let Some(remote) = self.remote.take() {
                    remote.close(&mut self.machine);
                    self.event("remote management stopped");
                    self.notify("Remote management stopped");
                    #[cfg(target_os = "horizon")]
                    super::ctr::remote_status("Remote off");
                } else {
                    let iso = self.ctx.iso.clone();
                    let tools = self.ctx.share.join(TOOLS_ISO);
                    #[cfg(target_os = "horizon")]
                    if self.remote_start.is_none() {
                        super::ctr::remote_status("Starting remote console...");
                        match std::thread::Builder::new()
                            .stack_size(256 << 10)
                            .spawn(move || start_remote(iso, tools))
                        {
                            Ok(job) => self.remote_start = Some(job),
                            Err(e) => {
                                self.finish_remote_start(Err(e.to_string()));
                            }
                        }
                    }
                    #[cfg(not(target_os = "horizon"))]
                    {
                        close = !self.finish_remote_start(start_remote(iso, tools));
                    }
                }
            }
        }
        if close {
            self.overlay = None;
        }
        *self.labels.borrow_mut() = self.current_labels(device);
        self.redraw = true;
        Ok(None)
    }

    fn finish_remote_start(&mut self, result: Result<Remote, String>) -> bool {
        match result {
            Ok(mut remote) => {
                let url = remote.url();
                self.event(&format!("remote management at {url}"));
                #[cfg(target_os = "horizon")]
                super::ctr::remote_status(&url);
                remote.set_running(&self.machine, true);
                self.remote = Some(remote);
                true
            }
            Err(err) => {
                #[cfg(target_os = "horizon")]
                super::ctr::remote_status(&err);
                self.event(&err);
                self.notify(&err);
                false
            }
        }
    }
}

/// The console's port on the home Wi-Fi, for remote management and imports;
/// anyone on that network can use it.
pub fn console_listener() -> Result<TcpListener, String> {
    REMOTE_PORTS
        .clone()
        .find_map(|port| TcpListener::bind(("0.0.0.0", port)).ok())
        .ok_or_else(|| "No free network port (8086-8095).".into())
}

/// Discs from the browser are saved in the CD folder, beside the others.
fn start_remote(iso: PathBuf, tools: PathBuf) -> Result<Remote, String> {
    let listener = console_listener()?;
    let remote = Remote::new(listener, SLICE_STEPS, None, false, Some(iso), tools, None)?;
    // On 3DS the UI thread displays the address on the lower LCD.
    #[cfg(not(target_os = "horizon"))]
    eprintln!("r86-handheld: remote management at {}", remote.url());
    Ok(remote)
}

fn draw_remote_off(c: &mut Canvas, name: &str, url: &str, clients: usize) {
    c.fill(ui::BG);
    ui::header(c, name, "off");
    c.text_centered(30, "Remote management: on a phone or", TEXT, Font::Small);
    c.text_centered(40, "computer on the same Wi-Fi, open", TEXT, Font::Small);
    c.text_centered(64, url, ui::ACCENT, Font::Normal);
    let status = match clients {
        0 => "No browser connected".to_string(),
        1 => "1 browser connected".to_string(),
        n => format!("{n} browsers connected"),
    };
    c.text_centered(104, &status, ui::MUTED, Font::Small);
    c.text_centered(
        118,
        "The VM is off; its disk can be changed.",
        ui::MUTED,
        Font::Small,
    );
    ui::footer(c, "Enter: power on   Esc: exit");
}

/// A note across the canvas, ending at `bottom`; returns its area.
fn draw_toast(
    c: &mut Canvas,
    text: &str,
    bottom: i32,
    backdrop: impl FnOnce(&mut Canvas, Rect),
) -> Rect {
    let columns = (c.width / 8 - 2) as usize;
    let lines = ui::wrap(text, columns);
    let h = lines.len() as i32 * 10 + 6;
    let area = Rect {
        x: 0,
        y: bottom - h,
        w: c.width,
        h,
    };
    backdrop(c, area);
    c.dim(area);
    c.dim(area);
    for (i, line) in lines.iter().enumerate() {
        c.text(8, area.y + 3 + i as i32 * 10, line, TEXT, Font::Small);
    }
    area
}
