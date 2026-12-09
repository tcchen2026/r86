//! libctru display and input for the shared handheld library and session.
use super::device::{Device, KeyEvent, request_stop};
use super::{guest_os, keymap as key, ui::Canvas, vm_store};
use std::ffi::{CStr, CString, c_char};
use std::path::Path;
use std::time::{Duration, Instant};

/// The lower LCD can report a stalled guest even when Wi-Fi is unavailable.
pub(super) struct VmProgress {
    at: Instant,
    step: u64,
    cache_shown: bool,
}

impl VmProgress {
    pub(super) fn new(step: u64) -> Self {
        r86::horizon::take_disk_activity();
        Self {
            at: Instant::now(),
            step,
            cache_shown: false,
        }
    }

    pub(super) fn update(&mut self, machine: &r86::machine::Machine) {
        if !self.cache_shown {
            if let Some(mib) = machine.jit_cache_mib() {
                println!("\x1b[19;1HJIT cache {mib} MiB\x1b[K");
            }
            self.cache_shown = true;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(self.at);
        if elapsed < Duration::from_secs(2) {
            return;
        }
        let step = machine.step_count();
        let rate = step.saturating_sub(self.step) / elapsed.as_millis() as u64;
        let disk = r86::horizon::take_disk_activity();
        let busy = 100 * disk.busy.as_micros() / elapsed.as_micros();
        let cpu = machine.cpu();
        println!(
            "\x1b[16;1H{}  {step} steps\x1b[K\n{rate} ksteps/s  {:04X}:{:08X}\x1b[K\nDisk R{} W{} KiB  {busy}% busy\x1b[K",
            machine.engine_label(),
            cpu.seg(r86::x86::SegmentReg::Cs).selector,
            cpu.eip,
            disk.read / 1024,
            disk.written / 1024,
        );
        self.at = now;
        self.step = step;
    }
}

impl Drop for VmProgress {
    fn drop(&mut self) {
        print!("\x1b[16;1H\x1b[J");
    }
}

pub(super) fn remote_status(message: &str) {
    println!("\x1b[20;1H{message}\x1b[K");
}

#[repr(C)]
#[derive(Default)]
struct Input {
    held: u32,
    dx: i16,
    dy: i16,
}

unsafe extern "C" {
    fn r86_3ds_init() -> i32;
    fn r86_3ds_error(text: *const c_char);
    fn gfxIsWide() -> bool;
    fn r86_3ds_vblanks() -> u32;
    fn r86_3ds_is_new() -> bool;
    fn r86_3ds_present(pixels: *const u16, count: usize) -> bool;
    fn r86_3ds_poll(input: &mut Input) -> i32;
    fn r86_3ds_keyboard(text: *mut c_char, capacity: usize, initial: *const c_char) -> bool;
}

pub(super) fn present(pixels: &[u16]) -> Result<(), String> {
    if unsafe { r86_3ds_present(pixels.as_ptr(), pixels.len()) } {
        Ok(())
    } else {
        Err("Cannot present the 3DS top framebuffer".into())
    }
}

pub struct Console {
    is_new: bool,
    renderer: super::ctr_display::Renderer,
    worker: Option<super::ctr_worker::Worker>,
    held: u32,
    delta: (i32, i32),
    events: Vec<KeyEvent>,
    repeat: Instant,
}

const BUTTONS: &[(u32, u16)] = &[
    (1, key::ENTER),
    (2, key::ESC),
    (4, key::OSK),
    (8, key::MENU),
    (1 << 4, key::RIGHT),
    (1 << 5, key::LEFT),
    (1 << 6, key::UP),
    (1 << 7, key::DOWN),
    (1 << 8, key::BTN_LEFT),
    (1 << 9, key::BTN_RIGHT),
    (1 << 10, key::TAB),
    (1 << 11, key::SPACE),
    (1 << 14, key::LEFT_CTRL),
    (1 << 15, key::LEFT_ALT),
];

impl Console {
    pub fn open() -> Result<Self, String> {
        let rc = unsafe { r86_3ds_init() };
        if rc != 0 {
            return Err(format!("Cannot initialize the 3DS frontend ({rc:#x})"));
        }
        std::panic::set_hook(Box::new(|info| {
            let message = format!("{info}");
            let _ = std::fs::write("/3ds/r86/last-error.txt", &message);
            eprintln!("{message}");
        }));
        let is_new = unsafe { r86_3ds_is_new() };
        let worker = if is_new {
            super::ctr_worker::Worker::start()
        } else {
            None
        };
        if is_new && worker.is_none() {
            println!("Core 2 unavailable. Display runs on core 0.");
        }
        Ok(Self {
            is_new,
            worker,
            renderer: Default::default(),
            held: 0,
            delta: (0, 0),
            events: Vec::new(),
            repeat: Instant::now(),
        })
    }

    fn poll(&mut self) {
        let mut input = Input::default();
        match unsafe { r86_3ds_poll(&mut input) } {
            -1 => {
                request_stop();
                return;
            }
            0 => return,
            _ => {}
        }
        let now = Instant::now();
        let changed = self.held ^ input.held;
        let repeat = changed == 0 && now >= self.repeat;
        for &(bit, code) in BUTTONS {
            if changed & bit != 0 {
                self.events.push(KeyEvent {
                    code,
                    value: i32::from(input.held & bit != 0),
                });
            } else if repeat && input.held & bit != 0 && (0xf0 & bit != 0) {
                self.events.push(KeyEvent { code, value: 2 });
            }
        }
        if changed != 0 || repeat {
            self.repeat = now + Duration::from_millis(if changed != 0 { 350 } else { 80 });
        }
        self.held = input.held;
        self.delta.0 += i32::from(input.dx);
        self.delta.1 += i32::from(input.dy);
    }
}

impl Device for Console {
    fn size(&self) -> (i32, i32) {
        (400, 240)
    }
    fn horizontal_samples(&self) -> i32 {
        if unsafe { gfxIsWide() } { 2 } else { 1 }
    }
    fn auto_refresh_hz(&self) -> u8 {
        if self.is_new { 20 } else { 10 }
    }
    fn guest_frame_slot(&self, _elapsed: Duration, hz: u8) -> u64 {
        super::device::vblank_slot(unsafe { r86_3ds_vblanks() }, hz)
    }
    fn present(&mut self, canvas: &Canvas) -> Result<(), String> {
        match &mut self.worker {
            Some(worker) => worker.canvas(&canvas.pixels),
            None => present(&canvas.pixels),
        }
    }
    fn present_graphics(
        &mut self,
        map: &std::sync::Arc<super::ctr_display::Nearest>,
        rows: r86::devices::vga::VgaRows<'_>,
        strip: &[u16],
    ) -> Result<(), String> {
        if let Some(worker) = &mut self.worker {
            return worker.graphics(map, rows, strip);
        }
        present(
            self.renderer
                .graphics(map, &rows.decoder, |_, y| rows.row(y), strip),
        )
    }
    fn read(&mut self, out: &mut Vec<KeyEvent>) {
        self.poll();
        out.append(&mut self.events);
    }
    fn pointer_motion(&mut self) -> (i32, i32) {
        std::mem::take(&mut self.delta)
    }
    fn wait(&mut self, timeout_ms: i32) {
        let end = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
        loop {
            self.poll();
            if !self.events.is_empty()
                || self.delta != (0, 0)
                || Instant::now() >= end
                || super::device::stop_requested()
            {
                return;
            }
            std::thread::sleep(
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(12)),
            );
        }
    }
    fn menu_keys(&self) -> &'static str {
        "START"
    }
    fn help(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("D-pad", "Arrow keys"),
            ("A / B", "Enter / Esc"),
            ("X / Y", "Tab / Space"),
            ("Circle Pad / touch", "Mouse motion"),
            ("R / L", "Left / right click"),
            ("ZL / ZR", "Ctrl / Alt"),
            ("SELECT", "Guest keyboard"),
            ("START", "VM menu"),
        ]
    }
}

pub fn report_error(message: &str) {
    let _ = std::fs::write("/3ds/r86/last-error.txt", message);
    let text = CString::new(message.replace('\0', " ")).unwrap();
    unsafe { r86_3ds_error(text.as_ptr()) };
}

pub fn edit_text(initial: &str, max: usize) -> Option<String> {
    let initial = CString::new(initial).ok()?;
    let mut text = vec![0; max * 4 + 1];
    if !unsafe { r86_3ds_keyboard(text.as_mut_ptr(), text.len(), initial.as_ptr()) } {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(text.as_ptr()) }
            .to_string_lossy()
            .chars()
            .take(max)
            .collect(),
    )
}

/// Adopt the standalone launcher's disk on the first library startup.
pub fn import_micro95(data: &Path) -> Result<(), String> {
    let library = data.join("VMs");
    let disk = data.join("micro95.img");
    if library.exists() || !disk.is_file() {
        return Ok(());
    }
    let mut vm = vm_store::Vm::new(&library, "Micro95".into(), guest_os::by_name("Windows 95"));
    vm.disk_mib = std::fs::metadata(&disk).map_err(|e| e.to_string())?.len() >> 20;
    vm.disk = disk;
    vm.memory = 16;
    vm.network = false;
    vm.create_existing()
}
