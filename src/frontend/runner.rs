//! One running VM: its native core or web host, and state the app may touch.
//! The core thread owns the Machine, disks, network, VM lock, the run's log
//! (run_log.rs) and, while remote management is on, the web console
//! (ws_frontend::Remote). The app queues input and commands, copies the
//! latest frame and pulls audio. Shared by the Mac, Windows and GTK apps.
//! Web VMs keep CPU/devices in a Worker; web_host.rs
//! owns their native disks and updates the same Shared state.

use std::collections::VecDeque;
use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use r86::devices::{Ps2ButtonState, RenderMode, VgaModeInfo};
use r86::machine::{DisplayMode, GuestStepStatus, Machine};
use r86::network::UserNetwork;

use super::keys::{self, InputKey};
use super::run_log;
use super::vm_store::Vm;
use super::ws_frontend::Remote;

#[path = "vm_control.rs"]
mod vm_control;

const SLICE_STEPS: u64 = 200_000;
/// About a quarter second of 48 kHz stereo; older samples are dropped.
const AUDIO_SAMPLES: usize = 48_000 / 4 * 2;
/// The guest tools disc beside the firmware, for the console's media tools.
const TOOLS_ISO: &str = "r86_tools.iso";
/// Remote management listens on the first free port.
const REMOTE_PORTS: std::ops::RangeInclusive<u16> = 8086..=8095;
/// The longest a waiting core leaves a connected browser's requests queued.
const REMOTE_POLL: Duration = Duration::from_millis(20);

pub enum Command {
    Pause(bool),
    Reset,
    /// Boot the machine held by a powered-off web console.
    PowerOn,
    PowerButton,
    CtrlAltDel,
    /// Release held keys and buttons, as when the window loses focus.
    ReleaseInput,
    Key(InputKey, bool),
    Mouse(i32, i32, Ps2ButtonState),
    /// Absolute position, 0..=65535 across the screen, buttons (1 left, 2
    /// right, 4 middle) and wheel steps, for the guest's r86 tools helper.
    Pointer(u16, u16, u8, i16),
    Cd(Option<PathBuf>),
    Volume(u8),
    #[cfg(feature = "apple")]
    Sharing(
        bool,
        Vec<r86::network::SharedFolder>,
        std::sync::mpsc::Sender<Result<(), String>>,
    ),
    /// Start or stop the web console at Status::remote.
    Remote(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum State {
    Running = 0,
    Paused = 1,
    Off = 2,
    Failed = 3,
    /// Guest off, console and disk lock still live.
    ManagedOff = 4,
}

#[derive(Default)]
pub struct Frame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub serial: u64,
}

pub struct Status {
    pub state: State,
    /// Guest instructions per second over the latest reporting interval.
    pub ips: u64,
    pub messages: VecDeque<String>,
    /// The web console's address while remote management is on.
    pub remote: Option<String>,
    /// The report of the fatal error that ended the run (run_log.rs).
    pub log: Option<PathBuf>,
}

#[derive(Default)]
struct Input {
    commands: Vec<Command>,
    stop: bool,
}

pub struct Shared {
    input: Mutex<Input>,
    wake: Condvar,
    pub frame: Mutex<Frame>,
    pub audio: Mutex<VecDeque<i16>>,
    pub status: Mutex<Status>,
    /// The guest's r86 tools helper takes absolute pointer input.
    pub pointer: AtomicBool,
}

pub struct Running {
    #[cfg(whp)]
    pub engine: &'static str,
    pub shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    #[cfg(feature = "apple")]
    web: Option<super::web_host::Link>,
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking core thread reports itself; its data stays usable.
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl Shared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            input: Mutex::default(),
            wake: Condvar::new(),
            frame: Mutex::default(),
            audio: Mutex::default(),
            status: Mutex::new(Status {
                state: State::Running,
                ips: 0,
                messages: VecDeque::new(),
                remote: None,
                log: None,
            }),
            pointer: AtomicBool::new(false),
        })
    }

    #[cfg(feature = "apple")]
    pub(super) fn take_commands(&self) -> Option<Vec<Command>> {
        let mut input = lock(&self.input);
        (!input.stop).then(|| std::mem::take(&mut input.commands))
    }
}

impl Running {
    /// Lock the VM, build its machine and start the core thread. A fatal
    /// error's report goes to `logs` (run_log.rs).
    pub fn start(
        vm: Vm,
        firmware: PathBuf,
        logs: PathBuf,
        recommended_mode: Option<DisplayMode>,
    ) -> Result<Self, String> {
        let lock_file = super::vm_store::lock_vm(&vm.directory)?;
        let no_jit = std::env::args().any(|arg| arg == "--no-jit");
        let shared = Shared::new();
        let thread_shared = shared.clone();
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("r86 core".into())
            .spawn(move || {
                let config = launch_config(&vm, no_jit);
                run_log::start(&logs, &config);
                // MAP_JIT ownership starts here, including partial startup
                // failures. Machine/Engine never move between app/core threads.
                let core = (|| -> Result<Core, String> {
                    set_core_qos()?;
                    let mut machine = config.machine(&firmware, "vgabios-stdvga.bin")?;
                    vm_control::prepare(&mut machine, recommended_mode);
                    let network = vm.attach_network(&mut machine, |warning| {
                        lock(&thread_shared.status).messages.push_back(warning);
                    })?;
                    if vm.volume > 0 {
                        machine.enable_audio();
                    }
                    Ok(Core {
                        vm,
                        machine,
                        network,
                        remote: None,
                        tools_iso: firmware.join(TOOLS_ISO),
                        shared: thread_shared,
                        input: vm_control::Input::default(),
                        boots: 0,
                        display: None,
                        samples: Vec::new(),
                    })
                })();
                match core {
                    Ok(core) => {
                        if ready.send(Ok(core.machine.engine_label())).is_ok() {
                            core.run(lock_file);
                        }
                    }
                    Err(error) => {
                        run_log::fatal(&error, None, None);
                        let _ = ready.send(Err(error));
                    }
                }
                run_log::end();
            })
            .map_err(|err| format!("Cannot start the VM thread: {err}"))?;
        // Preserve synchronous launch errors without constructing native state
        // on the app thread. Stop/reset/media commands already use Shared.input.
        let _engine = match started
            .recv()
            .unwrap_or_else(|_| Err("VM thread failed during startup".into()))
        {
            Ok(engine) => engine,
            Err(error) => {
                let _ = thread.join();
                return Err(error);
            }
        };
        Ok(Self {
            #[cfg(whp)]
            engine: _engine,
            shared,
            thread: Some(thread),
            #[cfg(feature = "apple")]
            web: None,
        })
    }

    #[cfg(feature = "apple")]
    pub fn start_web(
        vm: Vm,
        firmware: PathBuf,
        logs: PathBuf,
        recommended: Option<DisplayMode>,
        frozen: bool,
    ) -> Result<Self, String> {
        let shared = Shared::new();
        let (web, thread) =
            super::web_host::start(vm, firmware, logs, recommended, frozen, shared.clone())?;
        Ok(Self {
            shared,
            thread: Some(thread),
            web: Some(web),
        })
    }

    #[cfg(feature = "apple")]
    pub fn web_url(&self) -> Option<&str> {
        self.web.as_ref().map(|link| link.url.as_str())
    }

    #[cfg(feature = "apple")]
    pub fn web_state(&self) -> u32 {
        self.web
            .as_ref()
            .map_or(0, |link| link.state.load(Ordering::Acquire))
    }

    /// Last page counters, for the Linux web-host check driver.
    #[cfg(feature = "apple")]
    #[allow(dead_code)]
    pub fn web_report(&self) -> String {
        self.web
            .as_ref()
            .map_or_else(String::new, |link| lock(&link.report).clone())
    }

    pub fn send(&self, command: Command) {
        lock(&self.shared.input).commands.push(command);
        self.shared.wake.notify_one();
        #[cfg(feature = "apple")]
        if let Some(web) = &self.web {
            web.wake();
        }
    }

    /// Return only after the core has revoked the old directory handles.
    #[cfg(feature = "apple")]
    pub fn set_sharing(
        &self,
        enabled: bool,
        folders: Vec<r86::network::SharedFolder>,
    ) -> Result<(), String> {
        if self.web.is_some() {
            return Err("Shared folders require a native session.".into());
        }
        let (send, receive) = std::sync::mpsc::channel();
        {
            let mut input = lock(&self.shared.input);
            if input.stop {
                return Err("The machine has stopped.".into());
            }
            input
                .commands
                .push(Command::Sharing(enabled, folders, send));
        }
        self.shared.wake.notify_one();
        receive.recv().map_err(|_| "The machine has stopped.")?
    }

    /// Turn off now: stop the core thread, which flushes disks and unlocks.
    pub fn stop(&mut self) {
        lock(&self.shared.input).stop = true;
        self.shared.wake.notify_one();
        #[cfg(feature = "apple")]
        if let Some(web) = &self.web {
            web.wake();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// Runtime overrides must not change the preference saved by media/volume edits.
fn launch_config(vm: &Vm, no_jit: bool) -> Vm {
    let mut config = vm.clone();
    if no_jit {
        config.engine = "interpreter".into();
    }
    config
}

fn set_core_qos() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: changes only this core thread's requested scheduling class.
        let error = unsafe {
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0)
        };
        if error != 0 {
            return Err(format!(
                "Cannot set the VM thread's user-interactive QoS: {}",
                std::io::Error::from_raw_os_error(error)
            ));
        }
    }
    Ok(())
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::super::guest_os;
    use super::*;

    #[cfg(feature = "apple")]
    fn paused_vm(vm: Vm, prepare: impl FnOnce(&mut Machine) + Send + 'static) -> Running {
        let guard = super::super::vm_store::lock_vm(&vm.directory).unwrap();
        let shared = Shared::new();
        let thread_shared = shared.clone();
        let thread = std::thread::spawn(move || {
            let mut machine = Machine::new_firmware(2 << 20, r86::FirmwareDisplay::Vga).unwrap();
            prepare(&mut machine);
            let network = vm.attach_network(&mut machine, |_| unreachable!()).unwrap();
            let mut input = vm_control::Input::default();
            input.paused = true;
            Core {
                vm,
                machine,
                network,
                input,
                shared: thread_shared,
                remote: None,
                tools_iso: PathBuf::new(),
                boots: 0,
                display: None,
                samples: Vec::new(),
            }
            .run(guard);
        });
        Running {
            #[cfg(whp)]
            engine: "interpreter",
            shared,
            thread: Some(thread),
            web: None,
        }
    }

    #[cfg(feature = "apple")]
    #[test]
    fn sharing_while_paused_updates_the_locked_vm_and_returns_on_stop() {
        use r86::network::SharedFolder;
        use std::fs;
        let root = std::env::temp_dir().join(format!("r86-paused-share-{}", std::process::id()));
        let folder = SharedFolder::new(root.join("Docs"));
        let vm = Vm::new(&root, "VM".into(), guest_os::by_name("Windows 2000"));
        let dir = vm.directory.clone();
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir(&folder.path).unwrap();
        vm.save().unwrap();
        let mut running = paused_vm(vm, |_| {});
        running.set_sharing(true, vec![folder.clone()]).unwrap();
        let missing = SharedFolder::new(root.join("missing"));
        assert!(running.set_sharing(true, vec![missing]).is_err());
        assert_eq!(Vm::load(dir.clone()).unwrap().shared_folders, [folder]);
        running.set_sharing(false, vec![]).unwrap();
        running.stop();
        assert!(running.set_sharing(true, vec![]).is_err());
        assert!(!Vm::load(dir).unwrap().shared_folder);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(all(feature = "apple", not(target_os = "ios")))]
    #[test]
    fn web_shutdown_keeps_disk_access_until_local_shutdown_or_console_close() {
        use super::super::{vm_store, ws_frontend::import_tests::Browser};
        use std::fs;
        let root = std::env::temp_dir().join(format!("r86-managed-off-{}", std::process::id()));
        let vm = Vm::new(&root, "VM".into(), guest_os::by_name("DOS"));
        fs::create_dir_all(&vm.directory).unwrap();
        vm.save().unwrap();

        // The ACPI fixture waits for a power button and enters S5. All disk
        // edits below go to a separate FAT volume in memory.
        let start = || {
            let running = paused_vm(vm.clone(), |m| {
                let mut image = vec![0; 8 << 20];
                fatfs::format_volume(
                    std::io::Cursor::new(&mut image),
                    fatfs::FormatVolumeOptions::new(),
                )
                .unwrap();
                m.attach_hdd(image, true);
                m.load_bootsector(include_bytes!("../../tests/bootsectors/acpi_button.bin"))
                    .unwrap();
                m.enter_bootsector();
                m.use_realtime_clock().unwrap();
            });
            running.send(Command::Remote(true));
            let deadline = Instant::now() + Duration::from_secs(5);
            let port = loop {
                if let Some(url) = &lock(&running.shared.status).remote {
                    break url
                        .trim_end_matches('/')
                        .rsplit(':')
                        .next()
                        .unwrap()
                        .parse()
                        .unwrap();
                }
                assert!(Instant::now() < deadline, "console did not start");
                std::thread::sleep(Duration::from_millis(5));
            };
            (running, port)
        };
        let wait = |running: &Running, state| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while lock(&running.shared.status).state != state {
                assert!(
                    Instant::now() < deadline,
                    "expected {state:?}, got {:?}",
                    lock(&running.shared.status).state
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let connect = |port| {
            let mut client = Browser::connect(port);
            assert!(client.recv().contains("\"type\":\"hello\""));
            client
        };
        let ok = |client: &mut Browser, command: &str| {
            let reply = client.call(1, command.as_bytes());
            assert!(reply.contains("\"ok\":true"), "{reply}");
            reply
        };
        let (running, port) = start();
        let mut client = connect(port);
        let list = br#"{"cmd":"files-drives"}"#;
        assert!(client.call(1, list).contains("\"ok\":false")); // Paused still owns its filesystem.
        ok(&mut client, r#"{"cmd":"power-off"}"#);
        wait(&running, State::ManagedOff);
        assert!(vm_store::lock_vm(&vm.directory).is_err());
        let put = r#"{"cmd":"files-put","path":"C:/HELLO.TXT","size":5}"#;
        ok(&mut client, put);
        assert!(client.call(2, b"hello").contains("\"saved\":true"));
        drop(client);
        let mut client = connect(port);
        ok(&mut client, r#"{"cmd":"files-get","path":"C:/HELLO.TXT"}"#);
        assert_eq!(client.recv(), "hello");
        ok(&mut client, r#"{"cmd":"power-on"}"#);
        wait(&running, State::Running);
        assert!(client.call(1, list).contains("\"ok\":false"));
        let status = ok(&mut client, r#"{"cmd":"status"}"#);
        assert!(status.contains("\"halted\":true"), "{status}");
        ok(&mut client, r#"{"cmd":"power-button"}"#);
        wait(&running, State::ManagedOff);
        assert!(client.call(1, list).contains("\"fat\":true"));
        running.send(Command::PowerOn);
        wait(&running, State::Running);
        let status = ok(&mut client, r#"{"cmd":"status"}"#);
        assert!(status.contains("\"halted\":true"), "{status}");
        running.send(Command::PowerButton);
        wait(&running, State::Off);
        assert!(lock(&running.shared.status).remote.is_none());
        drop(running);

        let (running, port) = start();
        let mut client = connect(port);
        ok(&mut client, r#"{"cmd":"power-off"}"#);
        wait(&running, State::ManagedOff);
        // A reset interrupts an upload without leaving a partial guest file.
        ok(&mut client, put);
        client.call(2, b"he");
        ok(&mut client, r#"{"cmd":"reset"}"#);
        wait(&running, State::Paused);
        ok(&mut client, r#"{"cmd":"power-off"}"#);
        wait(&running, State::ManagedOff);
        let files = ok(&mut client, r#"{"cmd":"files-list","path":"C:/"}"#);
        assert!(!files.contains("HELLO.TXT"));
        running.send(Command::Remote(false));
        wait(&running, State::Off);
        assert!(vm_store::lock_vm(&vm.directory).is_ok());
        drop(running);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn engine_override_preserves_the_saved_preference() {
        let mut vm = Vm::new(
            std::path::Path::new("unused"),
            "VM".into(),
            guest_os::by_name("Windows 98"),
        );
        assert_eq!(vm.engine, "auto");
        for engine in ["auto", "jit", "interpreter", "interp"] {
            vm.engine = engine.into();
            assert_eq!(launch_config(&vm, false).engine, engine);
            assert_eq!(
                launch_config(&vm, false).wants_jit(),
                engine != "interpreter"
            );
            assert!(!launch_config(&vm, true).jit_enabled());
            assert_eq!(vm.engine, engine);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn core_thread_requests_user_interactive_qos() {
        std::thread::spawn(|| {
            set_core_qos().unwrap();
            let mut priority = 1;
            let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
            // SAFETY: current pthread handle and matching writable scalars.
            let error = unsafe {
                libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut priority)
            };
            assert_eq!(error, 0);
            assert_eq!(
                class as u32,
                libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE as u32
            );
            assert_eq!(priority, 0);
        })
        .join()
        .unwrap();
    }
}

struct Core {
    vm: Vm,
    machine: Machine,
    network: Option<UserNetwork>,
    remote: Option<Remote>,
    tools_iso: PathBuf,
    shared: Arc<Shared>,
    input: vm_control::Input,
    /// The machine's reset count, to notice the guest's resets.
    boots: u64,
    /// The last display mode shown, for the run's events.
    display: Option<VgaModeInfo>,
    samples: Vec<i16>,
}

impl Core {
    fn run(mut self, lock_file: File) {
        let shared = self.shared.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.execute()));
        #[cfg(feature = "apple")]
        {
            let mut input = lock(&shared.input);
            input.stop = true;
            input.commands.clear();
        }
        let (state, message) = match result {
            Ok(Ok(())) => (State::Off, None),
            Ok(Err(err)) => (State::Failed, Some(err)),
            Err(panic) => {
                let text = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown panic");
                (State::Failed, Some(format!("r86 internal error: {text}")))
            }
        };
        if let Some(remote) = self.remote.take() {
            remote.close(&mut self.machine);
        }
        run_log::poll(&self.machine);
        let flushed =
            (self.machine.flush_disks().err()).map(|err| format!("Disk flush failed: {err}"));
        // A stop or panic already wrote the run's report.
        let log = match message.as_ref().or(flushed.as_ref()) {
            Some(error) => run_log::fatal(error, Some(&mut self.machine), None),
            None => None,
        };
        drop(lock_file);
        let mut status = lock(&shared.status);
        status.state = state;
        status.ips = 0;
        status.remote = None;
        status.log = log;
        status.messages.extend(message);
        status.messages.extend(flushed);
    }

    fn execute(&mut self) -> Result<(), String> {
        let mut display_clock = r86::display_clock::DisplayClock::new(
            Instant::now(),
            r86::display_clock::frame_period(r86::display_clock::refresh_rate(
                self.vm.refresh_hz,
                60,
            )),
        );
        let mut second = (Instant::now(), self.machine.step_count());
        let mut managed_off = false;
        loop {
            let commands = {
                let mut input = lock(&self.shared.input);
                if input.stop {
                    return Ok(());
                }
                std::mem::take(&mut input.commands)
            };
            for command in commands {
                self.apply(command)?;
            }
            // Only a web request keeps an off guest in this session. Check
            // before serving more requests after S5 or a local console close.
            if self.machine.powered_off()
                && !self
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.requested_shutdown(&self.machine))
            {
                return Ok(());
            }
            if let Some(remote) = &mut self.remote {
                remote.poll(&mut self.machine);
                if let Some(iso) = remote.take_disc_change() {
                    let name = iso.as_deref().and_then(Path::file_name);
                    let name = name.map_or("ejected or in memory".into(), |n| n.to_string_lossy());
                    self.event(&format!("CD from the web console: {name}"));
                    Self::save_cd(&mut self.vm, &self.tools_iso, iso)?;
                }
            }
            if self.machine.powered_off() {
                if !managed_off {
                    self.event("powered off for remote disk access");
                    self.input = vm_control::Input::default();
                    self.shared.pointer.store(false, Ordering::Relaxed);
                    lock(&self.shared.audio).clear();
                    self.publish_state(State::ManagedOff, 0);
                    managed_off = true;
                }
                // The same core owns the disk, even between browser connections.
                // No guest slices, timers, network polling or frames while off.
                self.wait(Duration::from_millis(250));
                continue;
            }
            if managed_off {
                self.event("powered on from remote management");
                self.boots = self.machine.reset_count();
                second = (Instant::now(), self.machine.step_count());
                self.publish_state(State::Running, 0);
                managed_off = false;
            }
            if let Some(remote) = &self.remote {
                // Its Pause and Resume are the app's.
                let paused = !remote.running();
                if paused != self.input.paused {
                    self.event(if paused {
                        "paused from the web console"
                    } else {
                        "resumed from the web console"
                    });
                    if paused {
                        self.release_input();
                    } else {
                        self.publish_state(State::Running, 0);
                    }
                    self.input.paused = paused;
                }
            }
            if display_clock.tick(Instant::now()) {
                self.publish_frame();
                display_clock.tick(Instant::now());
            }
            if self.input.paused {
                self.publish_state(State::Paused, 0);
                self.wait(display_clock.until_next(Instant::now()));
                second = (Instant::now(), self.machine.step_count());
                continue;
            }
            if let Some(network) = &mut self.network {
                network
                    .poll(&mut self.machine)
                    .map_err(|e| format!("network: {e}"))?;
            }
            let report = match &mut self.remote {
                Some(remote) => remote.run_slice(&mut self.machine, SLICE_STEPS)?,
                None => self.machine.run_realtime_slice(SLICE_STEPS)?,
            };
            run_log::poll(&self.machine);
            self.pump_audio();
            if self.machine.reset_count() != self.boots {
                self.boots = self.machine.reset_count();
                self.event("reset by the guest");
            }
            (self.shared.pointer).store(self.machine.guest_pointer_active(), Ordering::Relaxed);
            let now = Instant::now();
            if now.duration_since(second.0) >= Duration::from_secs(1) {
                let steps = self.machine.step_count();
                let elapsed = now.duration_since(second.0).as_secs_f64();
                self.publish_state(State::Running, ((steps - second.1) as f64 / elapsed) as u64);
                second = (now, steps);
            }
            match report.stop {
                Some(GuestStepStatus::Halted) => {
                    let Some(wait) =
                        r86::network::halted_wait(&self.machine, self.network.as_ref())
                    else {
                        continue;
                    };
                    self.wait(wait);
                }
                Some(GuestStepStatus::PoweredOff) => self.event("powered off by the guest"),
                Some(GuestStepStatus::Stopped { message, eip }) => {
                    let at = eip.map_or(String::new(), |eip| format!(" at EIP {eip:#010x}"));
                    let error = format!("The VM stopped{at}: {message}");
                    run_log::fatal(&error, Some(&mut self.machine), eip);
                    return Err(error);
                }
                _ => {}
            }
        }
    }

    /// The running machine holds the open disc. An AppImage mount goes away
    /// at exit, so the next session must not try to reopen its tools path.
    fn save_cd(vm: &mut Vm, tools: &Path, path: Option<PathBuf>) -> Result<(), String> {
        vm.cdrom = true;
        vm.iso = path
            .filter(|p| !cfg!(all(target_os = "linux", feature = "gtk-frontend")) || p != tools);
        vm.save_locked()
    }

    fn apply(&mut self, command: Command) -> Result<(), String> {
        // A window can still have input or controls queued during shutdown.
        if self.machine.powered_off()
            && matches!(
                command,
                Command::Key(..)
                    | Command::Mouse(..)
                    | Command::Pointer(..)
                    | Command::CtrlAltDel
                    | Command::ReleaseInput
                    | Command::Pause(_)
                    | Command::Reset
            )
        {
            return Ok(());
        }
        match command {
            Command::Pause(paused) => {
                if paused != self.input.paused {
                    self.event(if paused { "paused" } else { "resumed" });
                }
                if let Some(remote) = &mut self.remote {
                    remote.set_running(&self.machine, !paused);
                }
                self.input.control(&mut self.machine, u32::from(!paused))?;
                if !paused {
                    self.publish_state(State::Running, 0);
                }
            }
            Command::Reset => {
                self.event("reset");
                match &mut self.remote {
                    Some(remote) => {
                        remote.reset(&mut self.machine)?;
                        self.input.clear();
                    }
                    None => self.input.control(&mut self.machine, 2)?,
                }
                self.boots = self.machine.reset_count();
            }
            Command::PowerOn => {
                if self.machine.powered_off()
                    && let Some(remote) = &mut self.remote
                {
                    remote.power_on(&mut self.machine)?;
                }
            }
            Command::PowerButton => {
                self.event("power button");
                if let Some(remote) = &mut self.remote {
                    remote.local_power_button(&mut self.machine);
                } else {
                    self.input.control(&mut self.machine, 3)?;
                }
            }
            Command::CtrlAltDel => {
                self.event("Ctrl+Alt+Del");
                self.input.control(&mut self.machine, 4)?;
            }
            Command::ReleaseInput => self.release_input(),
            Command::Key(key, down) => self.input.key(&mut self.machine, key, down),
            Command::Mouse(dx, dy, buttons) => self.input.mouse(&mut self.machine, dx, dy, buttons),
            Command::Pointer(x, y, buttons, wheel) => {
                self.input.pointer(&mut self.machine, x, y, buttons, wheel)
            }
            Command::Cd(path) => {
                let name = path.as_deref().and_then(Path::file_name);
                let name = name.map(|n| n.to_string_lossy().into_owned());
                let result = match &path {
                    Some(path) => File::open(path)
                        .map_err(|err| format!("Cannot open {}: {err}", path.display()))
                        .and_then(|file| self.machine.change_file_cdrom(file)),
                    None => self
                        .machine
                        .change_cdrom(Vec::new())
                        .map_err(str::to_string),
                };
                let message =
                    match result {
                        Ok(()) => {
                            self.event(&name.as_ref().map_or("CD ejected".into(), |name| {
                                format!("CD inserted: {name}")
                            }));
                            if let Some(remote) = &mut self.remote {
                                remote.media_changed(&self.machine, name);
                            }
                            let inserted = path.is_some();
                            Self::save_cd(&mut self.vm, &self.tools_iso, path)?;
                            if inserted {
                                "CD inserted".into()
                            } else {
                                "CD ejected".into()
                            }
                        }
                        Err(err) => {
                            self.event(&err);
                            err
                        }
                    };
                lock(&self.shared.status).messages.push_back(message);
            }
            #[cfg(feature = "apple")]
            Command::Sharing(enabled, folders, reply) => {
                let result = (|| {
                    let share = self.vm.save_sharing_locked(enabled, folders)?;
                    if let Some(net) = &mut self.network {
                        net.set_share(&mut self.machine, share);
                    }
                    Ok(())
                })();
                let _ = reply.send(result);
            }
            Command::Volume(volume) => {
                let was = self.vm.volume > 0;
                self.vm.volume = volume.min(100);
                // Enabling restarts the stream: only on leaving mute.
                match (was, self.vm.volume > 0) {
                    (false, true) => self.machine.enable_audio(),
                    (true, false) => {
                        self.machine.disable_audio();
                        lock(&self.shared.audio).clear();
                    }
                    _ => {}
                }
                self.vm.save_locked()?;
            }
            Command::Remote(on) => {
                if on == self.remote.is_some() {
                    return Ok(());
                }
                let message = match self.remote.take() {
                    Some(remote) => {
                        remote.close(&mut self.machine);
                        "Remote management stopped".to_string()
                    }
                    None => match self.start_remote() {
                        Ok(remote) => {
                            let message = format!("Remote management: open {}", remote.url());
                            self.remote = Some(remote);
                            message
                        }
                        Err(err) => err,
                    },
                };
                self.event(&message);
                let mut status = lock(&self.shared.status);
                status.remote = self.remote.as_ref().map(Remote::url);
                status.messages.push_back(message);
            }
        }
        Ok(())
    }

    /// iOS serves the local network with a fresh access code. The Mac and Windows
    /// apps serve this computer only, so other devices cannot connect and Windows'
    /// firewall does not ask. Uploaded discs stay in memory.
    fn start_remote(&self) -> Result<Remote, String> {
        let host = if cfg!(target_os = "ios") {
            "0.0.0.0"
        } else {
            "127.0.0.1"
        };
        let listener = REMOTE_PORTS
            .clone()
            .find_map(|port| TcpListener::bind((host, port)).ok())
            .ok_or("No free port for remote management (8086-8095).")?;
        #[cfg(target_os = "ios")]
        let access = Some(super::ws::AccessCode::random()?);
        #[cfg(not(target_os = "ios"))]
        let access = None;
        let mut remote = Remote::new(
            listener,
            SLICE_STEPS,
            None,
            false,
            None,
            self.tools_iso.clone(),
            access,
        )?;
        remote.set_running(&self.machine, !self.input.paused);
        Ok(remote)
    }

    /// Records an event of this run (run_log.rs), in memory.
    fn event(&self, text: &str) {
        run_log::event(self.machine.step_count(), text);
    }

    /// `wait`, cut short while a browser is connected so that its requests
    /// are answered promptly.
    fn wait(&self, wait: Duration) {
        let wait = match &self.remote {
            Some(remote) if remote.clients() > 0 => wait.min(REMOTE_POLL),
            _ => wait,
        };
        let input = lock(&self.shared.input);
        if input.commands.is_empty() && !input.stop {
            drop(self.shared.wake.wait_timeout(input, wait));
        }
    }

    /// Release everything the app holds in the guest, as on focus loss.
    fn release_input(&mut self) {
        self.input.release(&mut self.machine);
    }

    fn pump_audio(&mut self) {
        if self.vm.volume == 0 {
            return;
        }
        self.machine.drain_audio(&mut self.samples);
        if self.samples.is_empty() {
            return;
        }
        if self.vm.volume < 100 {
            let volume = i32::from(self.vm.volume);
            for sample in &mut self.samples {
                *sample = (i32::from(*sample) * volume / 100) as i16;
            }
        }
        let mut audio = lock(&self.shared.audio);
        audio.extend(&self.samples);
        let excess = audio.len().saturating_sub(AUDIO_SAMPLES);
        audio.drain(..excess);
    }

    fn publish_frame(&mut self) {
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
        let (width, height) = (u32::from(info.width), u32::from(info.height));
        let mut frame = lock(&self.shared.frame);
        frame.rgba.resize(width as usize * height as usize * 4, 0);
        self.machine
            .vga()
            .render_rgba(&mut frame.rgba)
            .expect("sized RGBA buffer");
        frame.width = width;
        frame.height = height;
        frame.serial += 1;
        drop(frame);
    }

    fn publish_state(&self, state: State, ips: u64) {
        let mut status = lock(&self.shared.status);
        status.state = state;
        status.ips = ips;
    }
}
