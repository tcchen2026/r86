//! C API for the r86 Apple apps (apple/). The authoritative declarations are in
//! apple/r86/Bridge/r86.h; keep both in step.
//!
//! - Library calls take the app's library root or a VM directory
//!   and return NULL on success or an error string. Lists are JSON.
//! - A running VM is an opaque `R86Vm` owning its core or web-host thread. Any thread may
//!   call the r86_vm_* functions; the audio callback only reads audio.
//! - Strings are UTF-8. Every returned string is freed with r86_string_free.

#[path = "../disk_files.rs"]
mod disk_files;
#[path = "../guest_os.rs"]
#[allow(dead_code)] // Shared with the other frontends.
mod guest_os;
mod keymap;
#[path = "../keys.rs"]
#[allow(dead_code)]
mod keys;
#[path = "../media.rs"]
mod media;
#[path = "../protocol.rs"]
#[allow(dead_code)]
mod protocol;
#[path = "../run_log.rs"]
mod run_log;
#[path = "../runner.rs"]
mod runner;
#[path = "../vm_store.rs"]
#[allow(dead_code)]
mod vm_store;
#[path = "../web_host.rs"]
mod web_host;
#[path = "../ws.rs"]
mod ws;
// Remote management; r86-run's server loop and debugger jobs are unused.
#[path = "../ws_frontend.rs"]
#[allow(dead_code)]
mod ws_frontend;

use std::ffi::{CStr, CString, c_char};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use r86::devices::Ps2ButtonState;
use runner::{Command, Running};
use vm_store::Vm;

pub struct R86Vm(Running);

#[repr(C)]
pub struct R86Status {
    /// 0 running, 1 paused, 2 off, 3 failed, 4 off with a live web console.
    pub state: u32,
    pub cd_at_boot: bool,
    pub instructions_per_second: u64,
}

#[repr(C)]
pub struct R86Frame {
    pub width: u32,
    pub height: u32,
    pub serial: u64,
}

/// # Safety
/// `s` is NULL or a valid NUL-terminated string.
unsafe fn text(s: *const c_char) -> Option<String> {
    // SAFETY: the caller passes NULL or a valid C string.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
}

fn out(s: String) -> *mut c_char {
    CString::new(s.replace('\0', " "))
        .expect("NUL bytes were replaced")
        .into_raw()
}

fn result(r: Result<(), String>) -> *mut c_char {
    r.err().map_or(std::ptr::null_mut(), out)
}

fn json(s: &str) -> String {
    let mut quoted = String::with_capacity(s.len() + 2);
    quoted.push('"');
    for c in s.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            c if (c as u32) < 0x20 => {
                let _ = write!(quoted, "\\u{:04x}", c as u32);
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

fn path_json(path: Option<&Path>) -> String {
    path.map_or("null".into(), |p| json(&p.to_string_lossy()))
}

fn vm_json(vm: &Vm) -> String {
    let folders = vm
        .shared_folders
        .iter()
        .map(|folder| {
            format!(
                r#"{{"name":{},"path":{},"readOnly":{}}}"#,
                json(&folder.name),
                json(&folder.path.to_string_lossy()),
                folder.read_only
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        concat!(
            "{{\"directory\":{},\"name\":{},\"os\":{},\"memoryMiB\":{},\"disk\":{},",
            "\"diskMiB\":{},\"iso\":{},\"cdrom\":{},\"bootOrder\":{},\"scale\":{},",
            "\"volume\":{},\"network\":{},\"sharedFolder\":{},\"sharedFolders\":[{}],\"notes\":{},\"engine\":{}}}"
        ),
        json(&vm.directory.to_string_lossy()),
        json(&vm.name),
        json(&vm.os),
        vm.memory,
        json(&vm.disk.to_string_lossy()),
        vm.disk_mib,
        path_json(vm.iso.as_deref()),
        vm.cdrom,
        json(&vm.boot_order),
        json(&vm.scale),
        vm.volume,
        vm.network,
        vm.shared_folder,
        folders,
        json(&vm.notes),
        json(&vm.engine),
    )
}

/// The VMs under `root` as a JSON array; unreadable ones are
/// `{"directory": ..., "error": ...}`.
///
/// # Safety
/// `root` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_list(root: *const c_char) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let root = PathBuf::from(unsafe { text(root) }.unwrap_or_default());
    let items: Vec<String> = vm_store::list(&root)
        .iter()
        .map(|vm| match vm {
            Ok(vm) => vm_json(vm),
            Err(err) => format!("{{\"error\":{}}}", json(err)),
        })
        .collect();
    out(format!("[{}]", items.join(",")))
}

/// OS presets as a JSON array of {name, memoryMiB, diskMiB, diskChoices,
/// dosSetup}; dosSetup is the r86_library_create_dos setup that installs
/// the OS from its CD, or null.
#[unsafe(no_mangle)]
pub extern "C" fn r86_presets() -> *mut c_char {
    let items: Vec<String> = guest_os::PRESETS
        .iter()
        .map(|p| {
            format!(
                "{{\"name\":{},\"memoryMiB\":{},\"diskMiB\":{},\"diskChoices\":{:?},\"dosSetup\":{}}}",
                json(p.name),
                p.memory_mib,
                p.disk_mib,
                guest_os::disk_choices(p),
                guest_os::dos_setup(p).map_or("null".into(), json)
            )
        })
        .collect();
    out(format!("[{}]", items.join(",")))
}

/// The memory sizes (MiB) the new-VM wizard and settings offer, as JSON.
#[unsafe(no_mangle)]
pub extern "C" fn r86_memory_choices() -> *mut c_char {
    out(format!("{:?}", guest_os::MEMORY_CHOICES))
}

/// The preset name an ISO image looks like, or "" if unknown.
///
/// # Safety
/// `path` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_detect_iso(path: *const c_char) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let path = PathBuf::from(unsafe { text(path) }.unwrap_or_default());
    let name = guest_os::detect_iso(&path)
        .ok()
        .flatten()
        .map_or("", |p| p.name);
    out(name.into())
}

/// The preset name a disk image looks like, or "" if unknown.
///
/// # Safety
/// `path` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_detect_disk(path: *const c_char) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let path = PathBuf::from(unsafe { text(path) }.unwrap_or_default());
    let name = guest_os::detect_disk(&path)
        .ok()
        .flatten()
        .map_or("", |p| p.name);
    out(name.into())
}

/// `base`, or `base 2`, ... if that name is taken in `root`.
///
/// # Safety
/// Both arguments are valid C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_suggest_name(
    root: *const c_char,
    base: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let (root, base) = unsafe { (text(root), text(base)) };
    out(vm_store::suggested_name(
        Path::new(&root.unwrap_or_default()),
        &base.unwrap_or_default(),
    ))
}

/// A new VM definition as the new-VM wizard leaves it (cpu-engine auto).
///
/// # Safety
/// `root`, `name` and `os` are valid C strings.
unsafe fn new_vm(
    root: *const c_char,
    name: *const c_char,
    os: *const c_char,
    memory_mib: u32,
    disk_mib: u64,
) -> Vm {
    // SAFETY: forwarded caller contract.
    let (root, name, os) = unsafe { (text(root), text(name), text(os)) };
    let preset = guest_os::by_name(&os.unwrap_or_default());
    let mut vm = Vm::new(
        Path::new(&root.unwrap_or_default()),
        name.unwrap_or_default(),
        preset,
    );
    vm.memory = memory_mib;
    vm.disk_mib = disk_mib;
    vm
}

/// Create `root/name` with a new dynamic VHD and an optional CD image. It
/// boots from the disk first, as on the handheld: a blank disk falls through
/// to the CD.
///
/// # Safety
/// `root`, `name` and `os` are valid C strings; `iso` is NULL or one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_create(
    root: *const c_char,
    name: *const c_char,
    os: *const c_char,
    memory_mib: u32,
    disk_mib: u64,
    iso: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let mut vm = unsafe { new_vm(root, name, os, memory_mib, disk_mib) };
    // SAFETY: forwarded caller contract.
    vm.iso = unsafe { text(iso) }
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    result(vm.create_blank())
}

/// Create `root/name` like r86_library_create, its new disk holding FreeDOS
/// from the DOS kit `share/dos.zip`, set up for `setup`: "freedos", or
/// "win31" | "win95" | "win98" | "winme" to run Windows setup from the CD on
/// first boot. Blocks while it copies the kit; call it off the main thread.
///
/// # Safety
/// `root`, `name`, `os`, `share` and `setup` are valid C strings; `iso` is
/// NULL or one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_create_dos(
    root: *const c_char,
    name: *const c_char,
    os: *const c_char,
    memory_mib: u32,
    disk_mib: u64,
    iso: *const c_char,
    share: *const c_char,
    setup: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let mut vm = unsafe { new_vm(root, name, os, memory_mib, disk_mib) };
    // SAFETY: forwarded caller contract.
    let (iso, share, setup) = unsafe { (text(iso), text(share), text(setup)) };
    vm.iso = iso.filter(|p| !p.is_empty()).map(PathBuf::from);
    let (share, setup) = (share.unwrap_or_default(), setup.unwrap_or_default());
    result(vm.create_with(|vm| {
        r86::dos_disk::create(&vm.disk, vm.disk_mib, &setup, Path::new(&share), |_, _| {})
    }))
}

/// Create `root/name` around the existing disk image `disk`, used in place.
///
/// # Safety
/// `root`, `name`, `os` and `disk` are valid C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_create_existing(
    root: *const c_char,
    name: *const c_char,
    os: *const c_char,
    memory_mib: u32,
    disk: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let mut vm = unsafe { new_vm(root, name, os, memory_mib, 0) };
    // SAFETY: forwarded caller contract.
    vm.disk = PathBuf::from(unsafe { text(disk) }.unwrap_or_default());
    vm.disk_mib = std::fs::metadata(&vm.disk)
        .map_or(0, |m| m.len() >> 20)
        .max(1);
    result(vm.create_existing())
}

/// Copy a stopped VM's disk to a fresh path and return its portable vm.toml
/// in `*config`. ISO and firmware paths are omitted. The caller owns the
/// destination directory during the copy. Blocks; call off the main thread.
///
/// # Safety
/// `directory` and `disk_out` are valid C strings; `config` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_export(
    directory: *const c_char,
    disk_out: *const c_char,
    config: *mut *mut c_char,
) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let (directory, disk_out) = unsafe {
        *config = std::ptr::null_mut();
        (text(directory), text(disk_out))
    };
    result((|| {
        let directory = directory.ok_or("Missing VM directory")?;
        let disk_out = disk_out.ok_or("Missing disk destination")?;
        let portable = Vm::export(Path::new(&directory), Path::new(&disk_out))?;
        // SAFETY: the caller provides a writable output pointer.
        unsafe { *config = out(portable) };
        Ok(())
    })())
}

/// Move a received disk into a fresh VM folder under `root`, using its
/// portable vm.toml. Return the new folder in `*directory`. Blocks; call
/// off the main thread. On failure the incoming disk is kept.
///
/// # Safety
/// `root`, `config` and `disk` are valid C strings; `directory` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_import(
    root: *const c_char,
    config: *const c_char,
    disk: *const c_char,
    directory: *mut *mut c_char,
) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let (root, config, disk) = unsafe {
        *directory = std::ptr::null_mut();
        (text(root), text(config), text(disk))
    };
    result((|| {
        let root = root.ok_or("Missing VM library")?;
        let config = config.ok_or("Missing VM configuration")?;
        let disk = disk.ok_or("Missing transferred disk")?;
        let vm = Vm::import(Path::new(&root), &config, Path::new(&disk))?;
        // SAFETY: the caller provides a writable output pointer. All path
        // components came from the UTF-8 root and validated configuration.
        unsafe { *directory = out(vm.directory.to_string_lossy().into_owned()) };
        Ok(())
    })())
}

/// Change one setting of a stopped VM. Keys and values as in vm.toml:
/// os, memory-mib, boot-order, disk, iso ("" ejects), cdrom, scale, volume,
/// network, notes, cpu-engine (auto | jit | interpreter; legacy interp means auto).
///
/// # Safety
/// All arguments are valid C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_set(
    directory: *const c_char,
    key: *const c_char,
    value: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let (directory, key, value) = unsafe { (text(directory), text(key), text(value)) };
    let (key, value) = (key.unwrap_or_default(), value.unwrap_or_default());
    result(
        Vm::load(PathBuf::from(directory.unwrap_or_default())).and_then(|mut vm| {
            let number = || value.parse::<u32>().map_err(|_| format!("Invalid {key}"));
            let flag = || value.parse::<bool>().map_err(|_| format!("Invalid {key}"));
            match key.as_str() {
                "os" => vm.os = guest_os::by_name(&value).name.into(),
                "memory-mib" => vm.memory = number()?,
                "boot-order" => vm.boot_order = value,
                "disk" => {
                    let path = PathBuf::from(value);
                    if !path.is_absolute() {
                        return Err("Choose an existing disk image.".into());
                    }
                    let disk = r86::disk::Disk::open(&path, false)
                        .map_err(|err| format!("Cannot open the selected disk: {err}"))?;
                    vm.disk_mib = disk.sectors().div_ceil(2048);
                    vm.disk = path;
                }
                "iso" => vm.iso = (!value.is_empty()).then(|| PathBuf::from(&value)),
                "cdrom" => vm.cdrom = flag()?,
                "scale" => vm.scale = value,
                "volume" => vm.volume = number()?.min(100) as u8,
                "network" => vm.network = flag()?,
                "shared-folder" => vm.shared_folder = flag()?,
                "notes" => vm.notes = value,
                "cpu-engine" => vm.engine = value,
                _ => return Err(format!("Unknown setting {key}")),
            }
            if vm.iso.is_some() {
                vm.cdrom = true;
            }
            vm.save()
        }),
    )
}

#[repr(C)]
pub struct R86SharedFolder {
    pub name: *const c_char,
    pub path: *const c_char,
    pub read_only: bool,
}

/// Apply the entire list atomically with the drive switch.
///
/// # Safety
/// The VM is live or null. All strings are valid UTF-8 C strings. The
/// caller holds count folder records until this call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_set_shared_folders(
    running: *const R86Vm,
    directory: *const c_char,
    enabled: bool,
    folders: *const R86SharedFolder,
    count: usize,
) -> *mut c_char {
    result((|| {
        // SAFETY: the caller holds the records and strings for this call.
        let entries = if count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(folders, count) }
        };
        let mut list = Vec::with_capacity(entries.len());
        for entry in entries {
            let (name, path) = unsafe { (text(entry.name), text(entry.path)) };
            list.push(r86::network::SharedFolder {
                name: name.ok_or("Missing folder name")?,
                path: path.ok_or("Missing folder path")?.into(),
                read_only: entry.read_only,
            });
        }
        if let Some(vm) = unsafe { running.as_ref() } {
            return vm.0.set_sharing(enabled, list);
        }
        let directory = unsafe { text(directory) }.ok_or("Missing VM directory")?;
        let directory = PathBuf::from(directory);
        let _lock = vm_store::lock_vm(&directory)?;
        Vm::load(directory)?.save_sharing_locked(enabled, list)?;
        Ok(())
    })())
}

/// Delete a stopped VM's directory, including a disk stored inside it.
///
/// # Safety
/// `directory` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_library_delete(directory: *const c_char) -> *mut c_char {
    // SAFETY: forwarded caller contract.
    let directory = PathBuf::from(unsafe { text(directory) }.unwrap_or_default());
    result(Vm::load(directory).and_then(|vm| vm.delete()))
}

/// # Safety
/// `s` is NULL or a string returned by this library, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_string_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: `s` came from CString::into_raw in this library.
        drop(unsafe { CString::from_raw(s) });
    }
}

/// Start the VM in `directory` with ROMs from `firmware`; a fatal error's
/// report goes to `logs` (run_log.rs). On failure returns NULL and stores an
/// error string in `*error`. The recommendation is 16 bpp; (0, 0) means none.
///
/// # Safety
/// `directory`, `firmware` and `logs` are valid C strings. `error` is writable
/// and `disk_access_denied` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_start(
    directory: *const c_char,
    firmware: *const c_char,
    logs: *const c_char,
    recommended_width: u16,
    recommended_height: u16,
    error: *mut *mut c_char,
    disk_access_denied: *mut bool,
) -> *mut R86Vm {
    // SAFETY: forwarded caller contract.
    let (directory, firmware, logs) = unsafe { (text(directory), text(firmware), text(logs)) };
    let path = |s: Option<String>| PathBuf::from(s.unwrap_or_default());
    let started = (|| {
        let mode = match (recommended_width, recommended_height) {
            (0, 0) => None,
            (0, _) | (_, 0) => {
                return Err("Recommended width and height must both be set or both zero"
                    .to_string()
                    .into());
            }
            (width, height) => Some((width, height, 16)),
        };
        Running::start(Vm::load(path(directory))?, path(firmware), path(logs), mode)
    })();
    if !disk_access_denied.is_null() {
        // SAFETY: the caller supplied a writable flag.
        unsafe { *disk_access_denied = matches!(&started, Err(e) if e.disk_access_denied) };
    }
    match started {
        Ok(running) => Box::into_raw(Box::new(R86Vm(running))),
        Err(err) => {
            // SAFETY: the caller passes a writable pointer.
            unsafe { *error = out(err.message) };
            std::ptr::null_mut()
        }
    }
}

/// Start the loopback disk host for a web VM. NULL/NULL means use the
/// native engine. See r86.h for selection and startup/fallback states.
///
/// # Safety
/// The paths are valid C strings and `error` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_start_web(
    directory: *const c_char,
    firmware: *const c_char,
    logs: *const c_char,
    recommended_width: u16,
    recommended_height: u16,
    error: *mut *mut c_char,
) -> *mut R86Vm {
    // SAFETY: forwarded caller contract.
    unsafe { *error = std::ptr::null_mut() };
    let (directory, firmware, logs) = unsafe { (text(directory), text(firmware), text(logs)) };
    let path = |s: Option<String>| PathBuf::from(s.unwrap_or_default());
    let started = (|| {
        let vm = Vm::load(path(directory))?;
        if !vm.wants_jit() || vm.memory > 512 {
            return Ok(None);
        }
        let mode = match (recommended_width, recommended_height) {
            (0, 0) => None,
            (0, _) | (_, 0) => {
                return Err("Recommended width and height must both be set or both zero".into());
            }
            (width, height) => Some((width, height, 16)),
        };
        Running::start_web(vm, path(firmware), path(logs), mode, false).map(Some)
    })();
    match started {
        Ok(Some(running)) => Box::into_raw(Box::new(R86Vm(running))),
        Ok(None) => std::ptr::null_mut(),
        Err(err) => {
            // SAFETY: the caller passes a writable pointer.
            unsafe { *error = out(err) };
            std::ptr::null_mut()
        }
    }
}

/// The web engine's page URL, or NULL for a native VM.
///
/// # Safety
/// `vm` is a live handle. Free the returned string with r86_string_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_web_url(vm: *const R86Vm) -> *mut c_char {
    // SAFETY: caller contract.
    unsafe { &*vm }
        .0
        .web_url()
        .map_or(std::ptr::null_mut(), |url| out(url.into()))
}

/// 0 waiting, 1 page running, 2 unsupported device (free and start native).
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_web_state(vm: *const R86Vm) -> u32 {
    // SAFETY: caller contract.
    unsafe { &*vm }.0.web_state()
}

/// Turn the VM off now (no guest shutdown), flush its disks and free it.
///
/// # Safety
/// `vm` came from r86_vm_start and is not used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_free(vm: *mut R86Vm) {
    // SAFETY: caller contract; dropping stops and joins the core thread.
    drop(unsafe { Box::from_raw(vm) });
}

/// 0 pause, 1 resume, 2 reset, 3 power button, 4 Ctrl+Alt+Del,
/// 5 release held keys and buttons, 6 power on from the offline console.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_command(vm: *const R86Vm, command: u32) {
    let command = match command {
        0 => Command::Pause(true),
        1 => Command::Pause(false),
        2 => Command::Reset,
        3 => Command::PowerButton,
        4 => Command::CtrlAltDel,
        5 => Command::ReleaseInput,
        6 => Command::PowerOn,
        _ => return,
    };
    // SAFETY: caller contract.
    unsafe { &*vm }.0.send(command);
}

/// A macOS virtual key code (kVK_*) pressed or released.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_key(vm: *const R86Vm, mac_key_code: u16, down: bool) {
    if let Some(key) = keymap::mac_key(mac_key_code) {
        // SAFETY: caller contract.
        unsafe { &*vm }.0.send(Command::Key(key, down));
    }
}

/// A USB HID keyboard page 7 usage (UIKeyboardHIDUsage) pressed or released.
/// Unknown usages are ignored.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_hid_key(vm: *const R86Vm, usage: u16, down: bool) {
    if let Some(key) = keymap::hid_key(usage) {
        // SAFETY: caller contract.
        unsafe { &*vm }.0.send(Command::Key(key, down));
    }
}

/// Relative motion in guest pixels (y grows downwards) and buttons:
/// bit 0 left, bit 1 right, bit 2 middle.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_mouse(vm: *const R86Vm, dx: i32, dy: i32, buttons: u32) {
    let buttons = Ps2ButtonState {
        left: buttons & 1 != 0,
        right: buttons & 2 != 0,
        middle: buttons & 4 != 0,
    };
    // SAFETY: caller contract.
    unsafe { &*vm }.0.send(Command::Mouse(dx, dy, buttons));
}

/// Absolute position, 0..=65535 across the guest screen on each axis,
/// buttons as for r86_vm_mouse and wheel steps (positive scrolls down), for
/// the guest's r86 tools helper while r86_vm_pointer_active is true.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_pointer(
    vm: *const R86Vm,
    x: u16,
    y: u16,
    buttons: u32,
    wheel: i16,
) {
    // SAFETY: caller contract.
    unsafe { &*vm }
        .0
        .send(Command::Pointer(x, y, (buttons & 7) as u8, wheel));
}

/// The guest's r86 tools helper takes absolute pointer input: the pointer
/// needs no capture.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_pointer_active(vm: *const R86Vm) -> bool {
    // SAFETY: caller contract.
    unsafe { &*vm }.0.shared.pointer.load(Ordering::Relaxed)
}

/// Insert a CD image, or eject with NULL. The outcome arrives as a message.
///
/// # Safety
/// `vm` is a live handle; `path` is NULL or a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_change_cd(vm: *const R86Vm, path: *const c_char) {
    // SAFETY: caller contract.
    let path = unsafe { text(path) }.map(PathBuf::from);
    unsafe { &*vm }.0.send(Command::Cd(path));
}

/// Playback level in percent; 0 mutes and stops the sound mixer. Saved.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_set_volume(vm: *const R86Vm, percent: u32) {
    // SAFETY: caller contract.
    unsafe { &*vm }
        .0
        .send(Command::Volume(percent.min(100) as u8));
}

/// Start or stop the web console: iOS LAN with an access code, macOS loopback.
/// Web shutdown keeps the console online. Local shutdown ends the session.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_set_remote(vm: *const R86Vm, on: bool) {
    // SAFETY: caller contract.
    unsafe { &*vm }.0.send(Command::Remote(on));
}

/// The report of the fatal error that ended the VM's run, else NULL.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_log(vm: *const R86Vm) -> *mut c_char {
    // SAFETY: caller contract.
    let shared = &unsafe { &*vm }.0.shared;
    let log = runner::lock(&shared.status).log.clone();
    log.map_or(std::ptr::null_mut(), |path| {
        out(path.to_string_lossy().into_owned())
    })
}

/// The web console's address while remote management is on, else NULL.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_remote_url(vm: *const R86Vm) -> *mut c_char {
    // SAFETY: caller contract.
    let shared = &unsafe { &*vm }.0.shared;
    let url = runner::lock(&shared.status).remote.clone();
    url.map_or(std::ptr::null_mut(), out)
}

/// # Safety
/// `vm` is a live handle; `status` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_status(vm: *const R86Vm, status: *mut R86Status) {
    // SAFETY: caller contract.
    let shared = &unsafe { &*vm }.0.shared;
    let s = runner::lock(&shared.status);
    // SAFETY: caller contract.
    unsafe {
        *status = R86Status {
            state: s.state as u32,
            cd_at_boot: s.cd_at_boot,
            instructions_per_second: s.ips,
        }
    };
}

/// The next message for the user (CD changes, errors), or NULL.
///
/// # Safety
/// `vm` is a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_take_message(vm: *const R86Vm) -> *mut c_char {
    // SAFETY: caller contract.
    let shared = &unsafe { &*vm }.0.shared;
    runner::lock(&shared.status)
        .messages
        .pop_front()
        .map_or(std::ptr::null_mut(), out)
}

/// Copy the latest frame (RGBA, `width * 4` bytes per row) into `pixels` if
/// its serial differs from `have_serial`. Always fills `frame`; returns true
/// only when it copied, which needs `capacity >= width * height * 4`.
/// Web VMs report dimensions only. NULL pixels with capacity 0 is safe.
///
/// # Safety
/// `vm` is a live handle; `pixels` has `capacity` writable bytes; `frame`
/// is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_frame(
    vm: *const R86Vm,
    have_serial: u64,
    pixels: *mut u8,
    capacity: usize,
    frame: *mut R86Frame,
) -> bool {
    // SAFETY: caller contract.
    let shared = &unsafe { &*vm }.0.shared;
    let f = runner::lock(&shared.frame);
    // SAFETY: caller contract.
    unsafe {
        *frame = R86Frame {
            width: f.width,
            height: f.height,
            serial: f.serial,
        }
    };
    if f.serial == have_serial || f.rgba.len() > capacity || f.rgba.is_empty() {
        return false;
    }
    // SAFETY: `pixels` has at least `capacity >= f.rgba.len()` bytes.
    unsafe { std::ptr::copy_nonoverlapping(f.rgba.as_ptr(), pixels, f.rgba.len()) };
    true
}

/// Pull up to `frames` 48 kHz stereo frames (interleaved i16) for playback.
/// Never blocks; returns the number of frames written. Callers fill the
/// rest with silence.
///
/// # Safety
/// `vm` is a live handle; `samples` has room for `frames * 2` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn r86_vm_audio_read(
    vm: *const R86Vm,
    samples: *mut i16,
    frames: usize,
) -> usize {
    // SAFETY: caller contract.
    let shared = &unsafe { &*vm }.0.shared;
    let Ok(mut audio) = shared.audio.try_lock() else {
        return 0;
    };
    let count = (audio.len() / 2).min(frames);
    if count == 0 {
        return 0;
    }
    // SAFETY: room for `frames * 2 >= count * 2` values.
    let out = unsafe { std::slice::from_raw_parts_mut(samples, count * 2) };
    for (slot, sample) in out.iter_mut().zip(audio.drain(..count * 2)) {
        *slot = sample;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_disk_requires_a_stopped_vm_and_a_valid_image() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("r86-change-disk-{}", std::process::id()));
        let mut vm = Vm::new(&root, "VM".into(), guest_os::by_name("Windows 98"));
        vm.disk_mib = 1;
        vm.create_blank().unwrap();
        let other = root.join("VM.vhd");
        let directory = CString::new(vm.directory.to_str().unwrap()).unwrap();
        let image = CString::new(other.to_str().unwrap()).unwrap();
        let change = || {
            // SAFETY: the strings live across the call and we own any returned message.
            let error =
                unsafe { r86_library_set(directory.as_ptr(), c"disk".as_ptr(), image.as_ptr()) };
            if error.is_null() {
                return true;
            }
            unsafe { r86_string_free(error) };
            false
        };
        assert!(!change());
        r86::disk::Disk::create_vhd(&other, 3 << 20).unwrap();
        let lock = vm_store::lock_vm(&vm.directory).unwrap();
        assert!(!change());
        assert_eq!(Vm::load(vm.directory.clone()).unwrap().disk, vm.disk);
        drop(lock);
        assert!(change());
        let saved = Vm::load(vm.directory.clone()).unwrap();
        assert_eq!(saved.disk, other);
        assert_eq!(saved.disk_mib, 3);
        assert!(vm.disk.is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shared_folders_round_trip_and_reject_invalid_replacements() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("r86-share-api-{}", std::process::id()));
        let host = root.join("Host Data");
        fs::create_dir_all(&host).unwrap();
        let mut vm = Vm::new(&root, "VM".into(), guest_os::by_name("Windows 2000"));
        vm.disk_mib = 1;
        vm.create_blank().unwrap();
        let directory = CString::new(vm.directory.to_str().unwrap()).unwrap();
        let path = CString::new(host.to_str().unwrap()).unwrap();
        let mut entry = R86SharedFolder {
            name: c"Documents".as_ptr(),
            path: path.as_ptr(),
            read_only: true,
        };
        let apply = |folder: &R86SharedFolder| {
            // SAFETY: the directory, record and both strings outlive the call.
            unsafe { r86_set_shared_folders(std::ptr::null(), directory.as_ptr(), true, folder, 1) }
        };
        assert!(apply(&entry).is_null());
        let saved = Vm::load(vm.directory.clone()).unwrap();
        assert!(saved.shared_folder);
        assert_eq!(saved.shared_folders[0].path, host);
        assert!(vm_json(&saved).contains(r#""sharedFolders":[{"name":"Documents""#));
        assert!(vm_json(&saved).contains(r#""readOnly":true"#));
        entry.name = c"..".as_ptr();
        entry.read_only = false;
        let error = apply(&entry);
        assert!(!error.is_null());
        // SAFETY: free the API error once, then disable with a zero-length list.
        unsafe {
            r86_string_free(error);
            assert_eq!(
                Vm::load(vm.directory.clone()).unwrap().shared_folders,
                saved.shared_folders
            );
            assert!(
                r86_set_shared_folders(
                    std::ptr::null(),
                    directory.as_ptr(),
                    false,
                    std::ptr::null(),
                    0
                )
                .is_null()
            );
        }
        let off = Vm::load(vm.directory).unwrap();
        assert!(!off.shared_folder && off.shared_folders.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn web_selection_and_null_pixel_size_query() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("r86-web-api-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut vm = Vm::new(&root, "VM".into(), guest_os::by_name("Windows 2000"));
        vm.disk_mib = 1;
        vm.memory = 16;
        vm.cdrom = false;
        vm.create_blank().unwrap();
        let firmware = root.join("firmware");
        fs::create_dir_all(firmware.join("web")).unwrap();
        for name in [
            "vm.html",
            "vm.mjs",
            "vm-worker.mjs",
            "wasm.mjs",
            "jit.mjs",
            "r86-jit.wasm",
        ] {
            fs::write(firmware.join("web").join(name), []).unwrap();
        }
        for name in ["bios.bin", "vgabios-stdvga.bin"] {
            fs::write(firmware.join(name), []).unwrap();
        }
        let directory = CString::new(vm.directory.to_str().unwrap()).unwrap();
        let firmware = CString::new(firmware.to_str().unwrap()).unwrap();
        let logs = CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: live strings/handles and writable outputs. The web frame
        // contract explicitly permits a NULL pixel buffer with zero capacity.
        unsafe {
            for (engine, memory, os) in [
                ("interpreter", 16, "Windows 2000"),
                ("interpreter", 16, "DOS"),
                ("jit", 513, "Windows 2000"),
                ("auto", 513, "DOS"),
            ] {
                vm.engine = engine.into();
                vm.memory = memory;
                vm.os = os.into();
                vm.save().unwrap();
                let mut error = std::ptr::dangling_mut();
                assert!(
                    r86_vm_start_web(
                        directory.as_ptr(),
                        firmware.as_ptr(),
                        logs.as_ptr(),
                        0,
                        0,
                        &mut error
                    )
                    .is_null()
                );
                assert!(error.is_null());
            }
            vm.engine = "interp".into();
            vm.memory = 16;
            vm.os = "DOS".into();
            vm.save().unwrap();
            let mut error = std::ptr::null_mut();
            let handle = r86_vm_start_web(
                directory.as_ptr(),
                firmware.as_ptr(),
                logs.as_ptr(),
                936,
                666,
                &mut error,
            );
            assert!(error.is_null());
            assert!(!handle.is_null());
            let owned = Box::from_raw(handle);
            assert_eq!(r86_vm_web_state(handle), 0);
            let url = CString::from_raw(r86_vm_web_url(handle))
                .into_string()
                .unwrap();
            assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/app/vm.html"));
            {
                let mut frame = runner::lock(&owned.0.shared.frame);
                frame.width = 936;
                frame.height = 666;
                frame.serial = 2;
            }
            let mut frame = R86Frame {
                width: 0,
                height: 0,
                serial: 0,
            };
            assert!(!r86_vm_frame(
                handle,
                0,
                std::ptr::null_mut(),
                0,
                &mut frame
            ));
            assert_eq!((frame.width, frame.height, frame.serial), (936, 666, 2));
            assert_eq!(r86_vm_audio_read(handle, std::ptr::null_mut(), 0), 0);
            r86_vm_free(Box::into_raw(owned));
            let _unlocked = vm_store::lock_vm(&vm.directory).unwrap();
            let host = url
                .strip_prefix("http://")
                .unwrap()
                .split('/')
                .next()
                .unwrap();
            assert!(std::net::TcpStream::connect(host).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn vm_transfer_round_trips_without_overwriting_or_accepting_bad_config() {
        use std::fs;

        let root = std::env::temp_dir().join(format!("r86-apple-transfer-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let destination = root.join("received");
        fs::create_dir(&destination).unwrap();
        let mut vm = Vm::new(&root.join("source"), "VM".into(), guest_os::by_name("DOS"));
        vm.disk_mib = 1;
        vm.iso = Some(root.join("setup.iso"));
        vm.bios = Some(root.join("custom-bios.bin"));
        vm.vga_bios = Some(root.join("custom-vga.bin"));
        vm.network = false;
        vm.volume = 35;
        vm.notes = "Transferred VM".into();
        vm.shared_folders
            .push(r86::network::SharedFolder::new(root.join("private")));
        vm.create_blank().unwrap();
        let bytes = fs::read(&vm.disk).unwrap();
        let original = fs::read(vm.directory.join(vm_store::CONFIG)).unwrap();
        let outgoing = root.join("copy.vhd");
        let directory_c = CString::new(vm.directory.to_str().unwrap()).unwrap();
        let outgoing_c = CString::new(outgoing.to_str().unwrap()).unwrap();
        let destination_c = CString::new(destination.to_str().unwrap()).unwrap();
        // SAFETY: the inputs are live C strings, output pointers are writable,
        // and each successful output/error is reclaimed exactly once.
        unsafe {
            let mut config = std::ptr::null_mut();
            let lock = vm_store::lock_vm(&vm.directory).unwrap();
            let error = r86_library_export(directory_c.as_ptr(), outgoing_c.as_ptr(), &mut config);
            assert!(!error.is_null());
            assert!(
                CString::from_raw(error)
                    .to_str()
                    .unwrap()
                    .contains("already running")
            );
            assert!(config.is_null());
            assert!(!outgoing.exists());
            drop(lock);

            assert!(
                r86_library_export(directory_c.as_ptr(), outgoing_c.as_ptr(), &mut config)
                    .is_null()
            );
            let config = CString::from_raw(config);
            let portable: toml::Table = config.to_str().unwrap().parse().unwrap();
            assert_eq!(portable["disk"].as_str(), Some("copy.vhd"));
            assert!(portable["shared-folders"].as_array().unwrap().is_empty());
            for key in ["iso", "bios", "vga-bios"] {
                assert!(!portable.contains_key(key));
            }
            assert_eq!(fs::read(&outgoing).unwrap(), bytes);
            let mut duplicate = std::ptr::null_mut();
            let error =
                r86_library_export(directory_c.as_ptr(), outgoing_c.as_ptr(), &mut duplicate);
            assert!(!error.is_null());
            r86_string_free(error);
            assert!(duplicate.is_null());
            assert_eq!(fs::read(&outgoing).unwrap(), bytes);

            for name in ["VM", "VM 2"] {
                if !outgoing.exists() {
                    fs::copy(&vm.disk, &outgoing).unwrap();
                }
                let mut directory = std::ptr::null_mut();
                assert!(
                    r86_library_import(
                        destination_c.as_ptr(),
                        config.as_ptr(),
                        outgoing_c.as_ptr(),
                        &mut directory
                    )
                    .is_null()
                );
                let directory = CString::from_raw(directory);
                let directory = PathBuf::from(directory.to_str().unwrap());
                assert_eq!(directory, destination.join(name));
                assert!(!outgoing.exists());
                let received = Vm::load(directory.clone()).unwrap();
                assert_eq!(received.name, name);
                assert!(received.shared_folders.is_empty());
                assert_eq!(received.disk, directory.join("copy.vhd"));
                assert_eq!(fs::read(&received.disk).unwrap(), bytes);
                assert!(
                    received.iso.is_none()
                        && received.bios.is_none()
                        && received.vga_bios.is_none()
                );
                assert_eq!(received.memory, vm.memory);
                assert_eq!(received.engine, vm.engine);
                assert_eq!(received.notes, vm.notes);
                assert!(!received.network);
                assert_eq!(received.volume, 35);
                let stored: toml::Table = fs::read_to_string(directory.join(vm_store::CONFIG))
                    .unwrap()
                    .parse()
                    .unwrap();
                assert_eq!(stored["disk"], portable["disk"]);
            }

            fs::copy(&vm.disk, &outgoing).unwrap();
            let entries = || {
                let mut names: Vec<_> = fs::read_dir(&destination)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect();
                names.sort();
                names
            };
            let before = entries();
            for (key, value) in [
                ("disk", toml::Value::String("../escape.vhd".into())),
                ("disk", toml::Value::String("sub\\disk.vhd".into())),
                ("disk", toml::Value::String("VM.TOML".into())),
                ("disk", toml::Value::String("runtime.lock".into())),
                ("version", toml::Value::Integer(2)),
                ("memory-mib", toml::Value::Integer(0)),
            ] {
                let mut bad = portable.clone();
                bad.insert(key.into(), value);
                let bad = CString::new(toml::to_string_pretty(&bad).unwrap()).unwrap();
                let mut directory = std::ptr::null_mut();
                let error = r86_library_import(
                    destination_c.as_ptr(),
                    bad.as_ptr(),
                    outgoing_c.as_ptr(),
                    &mut directory,
                );
                assert!(!error.is_null());
                r86_string_free(error);
                assert!(directory.is_null());
                assert_eq!(entries(), before);
                assert_eq!(fs::read(&outgoing).unwrap(), bytes);
            }
        }
        assert_eq!(fs::read(&vm.disk).unwrap(), bytes);
        assert_eq!(
            fs::read(vm.directory.join(vm_store::CONFIG)).unwrap(),
            original
        );
        assert!(!destination.join("escape.vhd").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn engine_choices_round_trip_through_the_c_api() {
        let root = std::env::temp_dir().join(format!("r86-apple-engine-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let root_c = CString::new(root.to_str().unwrap()).unwrap();
        let directory = root.join("VM");
        let directory_c = CString::new(directory.to_str().unwrap()).unwrap();
        // SAFETY: all arguments below are live C strings or the documented NULL.
        unsafe {
            assert!(
                r86_library_create(
                    root_c.as_ptr(),
                    c"VM".as_ptr(),
                    c"Windows 98".as_ptr(),
                    16,
                    1,
                    std::ptr::null(),
                )
                .is_null()
            );
            assert_eq!(Vm::load(directory.clone()).unwrap().engine, "auto");
            let config = directory.join(vm_store::CONFIG);
            let mut legacy: toml::Table =
                std::fs::read_to_string(&config).unwrap().parse().unwrap();
            legacy.insert("cpu-engine".into(), toml::Value::String("interp".into()));
            std::fs::write(&config, toml::to_string(&legacy).unwrap()).unwrap();
            let migrated = Vm::load(directory.clone()).unwrap();
            assert_eq!(migrated.engine, "auto");
            assert!(migrated.wants_jit());
            migrated.save().unwrap();
            let saved: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
            assert_eq!(saved["cpu-engine"].as_str(), Some("auto"));
            for engine in ["jit", "interpreter", "interp", "auto"] {
                let value = CString::new(engine).unwrap();
                assert!(
                    r86_library_set(directory_c.as_ptr(), c"cpu-engine".as_ptr(), value.as_ptr())
                        .is_null()
                );
                let vm = Vm::load(directory.clone()).unwrap();
                let stored = if engine == "interp" { "auto" } else { engine };
                assert_eq!(vm.engine, stored);
                assert_eq!(vm.wants_jit(), engine != "interpreter");
                assert_eq!(
                    vm.jit_enabled(),
                    r86::machine::DEFAULT_JIT && engine != "interpreter"
                );
                let listed = CString::from_raw(r86_library_list(root_c.as_ptr()));
                assert!(
                    listed
                        .to_str()
                        .unwrap()
                        .contains(&format!("\"engine\":\"{stored}\""))
                );
            }
            let error = r86_library_set(
                directory_c.as_ptr(),
                c"cpu-engine".as_ptr(),
                c"unknown".as_ptr(),
            );
            assert!(!error.is_null());
            assert!(
                CString::from_raw(error)
                    .to_str()
                    .unwrap()
                    .contains("Unknown CPU engine")
            );
            assert_eq!(Vm::load(directory.clone()).unwrap().engine, "auto");
            let guard = vm_store::lock_vm(&directory).unwrap();
            let error = r86_library_set(
                directory_c.as_ptr(),
                c"cpu-engine".as_ptr(),
                c"jit".as_ptr(),
            );
            assert!(!error.is_null());
            r86_string_free(error);
            assert_eq!(Vm::load(directory.clone()).unwrap().engine, "auto");
            drop(guard);
        }
        // Auto requests JIT regardless of the OS name; the host decides availability.
        let mut vm = Vm::load(directory).unwrap();
        for os in guest_os::PRESETS
            .iter()
            .map(|preset| preset.name)
            .chain(["unknown"])
        {
            vm.os = os.into();
            assert!(vm.wants_jit(), "{os}");
            assert_eq!(vm.jit_enabled(), r86::machine::DEFAULT_JIT, "{os}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
