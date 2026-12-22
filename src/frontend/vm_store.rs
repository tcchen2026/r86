//! Persistent VM definitions (`<library>/<name>/vm.toml`), independent of any
//! UI. A VM owns its directory; its disk may live inside it or elsewhere.
use std::fs::{self, File};
#[cfg(not(target_os = "horizon"))]
use std::fs::{OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

use r86::FirmwareDisplay;
use r86::disk::Disk;
use r86::machine::{BootOrder, DEFAULT_JIT, Machine, NicModel};
use r86::network::SharedFolder;
use toml::{Table, Value};

use super::guest_os::OsPreset;

pub const CONFIG: &str = "vm.toml";
pub const BIOS: &str = "bios.bin";
pub const TOOLS_ISO: &str = "r86_tools.iso";

/// Only a permission error opening the hard disk can be fixed by reauthorizing it.
#[derive(Debug)]
pub struct StartError {
    pub message: String,
    pub disk_access_denied: bool,
}

impl From<String> for StartError {
    fn from(message: String) -> Self {
        Self {
            message,
            disk_access_denied: false,
        }
    }
}

impl From<StartError> for String {
    fn from(error: StartError) -> Self {
        error.message
    }
}

// vm.toml used "interp" for the old host-dependent automatic default.
// Explicit interpretation is stored as "interpreter"; CLI aliases are separate.
fn stored_engine(engine: &str) -> &str {
    match engine {
        "interp" => "auto",
        // Keep an x64 Windows VM's saved preference across builds with
        // WHP disabled. Such builds always run the interpreter on x64.
        #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
        "whp" => "auto",
        _ => engine,
    }
}

#[derive(Clone, Debug)]
pub struct Vm {
    pub directory: PathBuf,
    pub name: String,
    pub os: String,
    pub memory: u32,
    pub disk: PathBuf,
    #[cfg(not(target_os = "horizon"))]
    /// Guest writes to a frozen base live in RAM for one session.
    pub frozen: bool,
    pub disk_mib: u64,
    pub iso: Option<PathBuf>,
    pub cdrom: bool,
    pub usb_tablet: bool,
    pub engine: String,
    pub boot_order: String,
    pub bios: Option<PathBuf>,
    pub vga_bios: Option<PathBuf>,
    /// How graphics fill the screen: "aspect", "stretch" or "integer".
    pub scale: String,
    pub refresh_hz: u8,
    /// Sound playback level in percent; 0 mutes.
    pub volume: u8,
    /// User-mode NAT networking (DHCP, DNS, outbound TCP).
    pub network: bool,
    /// An explicit vm.toml setting takes precedence over the guest OS preset.
    nic_override: Option<NicModel>,
    /// Advertise the virtual Z: drive when networking is enabled.
    pub shared_folder: bool,
    pub shared_folders: Vec<SharedFolder>,
    pub notes: String,
}

/// The directory holding bios.bin and vgabios-stdvga.bin: beside the
/// executable, or `../share/r86` for packaged installs.
pub fn firmware_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let dir = exe.parent().ok_or("Invalid executable path")?;
    [dir.to_path_buf(), dir.join("../share/r86")]
        .into_iter()
        .find(|dir| dir.join(BIOS).is_file())
        .ok_or_else(|| {
            format!(
                "{BIOS} not found beside {} or in ../share/r86",
                exe.display()
            )
        })
}

/// VMs in a library, sorted by name. Unreadable definitions are returned as
/// errors so the UI can show them instead of hiding them.
pub fn list(root: &Path) -> Vec<Result<Vm, String>> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut vms: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.join(CONFIG).is_file()
                || cfg!(target_os = "horizon") && path.join("vm.toml.prev").is_file()
        })
        .map(|path| {
            let label = path.file_name().unwrap_or_default().to_string_lossy();
            Vm::load(path.clone()).map_err(|err| format!("{label}: {err}"))
        })
        .collect();
    vms.sort_by_key(|vm| match vm {
        Ok(vm) => vm.name.to_lowercase(),
        Err(err) => err.to_lowercase(),
    });
    vms
}

fn plain_name(name: &str) -> bool {
    name.trim() == name
        && !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
}

pub fn validate_name(name: &str) -> Result<(), String> {
    if !plain_name(name) || name.len() > 120 {
        return Err("Use a name of 1–120 characters, without path separators or special filename characters.".into());
    }
    Ok(())
}

fn transfer_disk_name(path: &Path) -> Result<&str, String> {
    let name = path.to_str().ok_or("Disk name must use valid UTF-8")?;
    if !plain_name(name)
        || [CONFIG, "vm.toml.new", "runtime.lock"]
            .iter()
            .any(|reserved| name.eq_ignore_ascii_case(reserved))
    {
        return Err("The transferred disk must have a plain file name, distinct from the VM configuration and lock.".into());
    }
    Ok(name)
}

pub fn name_exists(root: &Path, name: &str) -> bool {
    // Also avoid names differing only in case, so a library can move to other filesystems.
    fs::read_dir(root).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().to_lowercase() == name.to_lowercase())
    })
}

/// `base`, or `base 2`, `base 3`, ... if that name is taken.
pub fn suggested_name(root: &Path, base: &str) -> String {
    (1..)
        .map(|n| {
            if n == 1 {
                base.to_string()
            } else {
                format!("{base} {n}")
            }
        })
        .find(|name| !name_exists(root, name))
        .unwrap()
}

#[cfg(target_os = "horizon")]
pub fn lock_vm(directory: &Path) -> Result<r86::horizon::PathLock, String> {
    r86::horizon::PathLock::acquire(directory, true).map_err(|e| format!("Cannot lock VM: {e}"))
}

#[cfg(not(target_os = "horizon"))]
pub fn lock_vm(directory: &Path) -> Result<File, String> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("runtime.lock"))
        .map_err(|err| format!("Cannot open the VM lock: {err}"))?;
    file.try_lock().map_err(|err| match err {
        TryLockError::WouldBlock => {
            "This virtual machine is already running or being edited.".into()
        }
        TryLockError::Error(err) => format!("Cannot lock the virtual machine: {err}"),
    })?;
    Ok(file)
}

impl Vm {
    /// A new definition with the disk inside the VM directory.
    pub fn new(root: &Path, name: String, preset: &OsPreset) -> Self {
        let directory = root.join(&name);
        Self {
            disk: directory.join(format!("{name}.vhd")),
            #[cfg(not(target_os = "horizon"))]
            frozen: false,
            directory,
            name,
            os: preset.name.into(),
            memory: preset.memory_mib,
            disk_mib: preset.disk_mib,
            iso: None,
            cdrom: true,
            usb_tablet: false,
            engine: "auto".into(),
            boot_order: "disk".into(),
            bios: None,
            vga_bios: None,
            scale: "aspect".into(),
            refresh_hz: 0,
            volume: 100,
            network: true,
            nic_override: None,
            shared_folder: !cfg!(target_os = "horizon"),
            shared_folders: Vec::new(),
            notes: String::new(),
        }
    }

    fn nic_model(&self) -> NicModel {
        self.nic_override.unwrap_or(match self.os.as_str() {
            "Windows 7" => NicModel::Virtio,
            _ => NicModel::Ne2000,
        })
    }

    pub fn attach_network(
        &self,
        machine: &mut Machine,
        _warn: impl FnMut(String),
    ) -> Result<Option<r86::network::UserNetwork>, String> {
        if !self.network {
            return Ok(None);
        }
        let mut net = r86::network::UserNetwork::attach_nic(machine, self.nic_model(), &[], None)
            .map_err(|e| format!("network: {e}"))?;
        #[cfg(not(target_os = "horizon"))]
        if self.shared_folder {
            net.set_share(
                machine,
                Some(r86::network::Share::at_boot(&self.shared_folders, _warn)),
            );
        }
        Ok(Some(net))
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        SharedFolder::validate(&self.shared_folders)?;
        // Guest RAM ends below the VGA framebuffer at 3.5 GiB.
        if !(16..=3072).contains(&self.memory) {
            return Err("Memory must be between 16 MiB and 3 GiB.".into());
        }
        if !(1..=131072).contains(&self.disk_mib) {
            return Err("Disk capacity must be between 1 MiB and 128 GiB.".into());
        }
        if !matches!(
            stored_engine(&self.engine),
            "auto" | "interpreter" | "jit" | "whp"
        ) {
            return Err("Unknown CPU engine.".into());
        }
        if !matches!(self.boot_order.as_str(), "disk" | "cdrom") {
            return Err("Unknown boot order.".into());
        }
        if !matches!(self.scale.as_str(), "aspect" | "stretch" | "integer") {
            return Err("Unknown screen scaling.".into());
        }
        r86::display_clock::validate_refresh_hz(self.refresh_hz)?;
        if self.volume > 100 {
            return Err("Volume must be between 0 and 100.".into());
        }
        if self.disk.as_os_str().is_empty() {
            return Err("Choose a hard disk location.".into());
        }
        if !self.cdrom && self.iso.is_some() {
            return Err("Enable the CD-ROM drive before choosing an ISO.".into());
        }
        Ok(())
    }

    pub fn load(directory: PathBuf) -> Result<Self, String> {
        let text = fs::read_to_string(directory.join(CONFIG));
        #[cfg(target_os = "horizon")]
        let text = text.or_else(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                fs::read_to_string(directory.join("vm.toml.prev"))
            } else {
                Err(e)
            }
        });
        let text = text.map_err(|err| err.to_string())?;
        Self::from_toml(directory, &text)
    }

    fn from_toml(directory: PathBuf, text: &str) -> Result<Self, String> {
        let table: Table = text
            .parse()
            .map_err(|err| format!("Invalid VM configuration: {err}"))?;
        if table.get("version").and_then(Value::as_integer) != Some(1) {
            return Err("Unsupported VM configuration version.".into());
        }
        let text = |key: &str| -> Result<String, String> {
            table
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("Missing or invalid {key}"))
        };
        let number = |key: &str| -> Result<u64, String> {
            table
                .get(key)
                .and_then(Value::as_integer)
                .and_then(|n| n.try_into().ok())
                .ok_or_else(|| format!("Missing or invalid {key}"))
        };
        let path = |key: &str| -> Result<Option<PathBuf>, String> {
            match table.get(key) {
                None => Ok(None),
                Some(Value::String(value)) if !value.is_empty() => {
                    #[cfg(target_os = "horizon")]
                    {
                        if let Some(rest) = value.strip_prefix("sdmc:/") {
                            return Ok(Some(Path::new("/").join(rest)));
                        }
                        if value.starts_with("romfs:/") {
                            return Ok(Some(PathBuf::from(value)));
                        }
                    }
                    let p = PathBuf::from(value);
                    Ok(Some(if p.is_absolute() {
                        p
                    } else {
                        directory.join(p)
                    }))
                }
                _ => Err(format!("Invalid {key} path")),
            }
        };
        let shared_folder = match table.get("shared-folder") {
            None => !cfg!(target_os = "horizon"),
            Some(value) => value.as_bool().ok_or("Invalid shared-folder setting")?,
        };
        let mut shared_folders = Vec::new();
        if let Some(list) = table.get("shared-folders") {
            for entry in list.as_array().ok_or("Invalid shared-folders list")? {
                let entry = entry.as_table().ok_or("Invalid shared folder")?;
                let field = |key| {
                    entry
                        .get(key)
                        .and_then(Value::as_str)
                        .ok_or("Missing shared folder name or path")
                };
                shared_folders.push(SharedFolder {
                    name: field("name")?.into(),
                    path: field("path")?.into(),
                    read_only: match entry.get("read-only") {
                        Some(v) => v.as_bool().ok_or("Invalid read-only setting")?,
                        None => true,
                    },
                });
            }
        } else if shared_folder
            && table.contains_key("shared-folder")
            && !directory.as_os_str().is_empty()
        {
            // Older opted-in VMs used a fixed Share directory. Never grant
            // access based on the presence of a directory alone.
            let old = directory.join("Share");
            if old.is_dir() {
                shared_folders.push(SharedFolder {
                    name: "Share".into(),
                    path: std::path::absolute(old).map_err(|e| e.to_string())?,
                    read_only: false,
                });
            }
        }
        let vm = Self {
            name: text("name")?,
            os: text("os")?,
            memory: number("memory-mib")?
                .try_into()
                .map_err(|_| "Memory value is too large")?,
            disk_mib: number("disk-mib")?,
            disk: path("disk")?.ok_or("Missing disk path")?,
            #[cfg(not(target_os = "horizon"))]
            frozen: match table.get("hdd-frozen") {
                None => false,
                Some(Value::Boolean(value)) => *value,
                _ => return Err("Invalid hdd-frozen setting".into()),
            },
            iso: path("iso")?,
            bios: path("bios")?,
            vga_bios: path("vga-bios")?,
            cdrom: table
                .get("cdrom")
                .and_then(Value::as_bool)
                .ok_or("Missing cdrom setting")?,
            usb_tablet: match table.get("usb-tablet") {
                None => false,
                Some(Value::Boolean(value)) => *value,
                _ => return Err("Invalid usb-tablet setting".into()),
            },
            engine: stored_engine(&text("cpu-engine")?).into(),
            boot_order: text("boot-order")?,
            refresh_hz: if table.contains_key("refresh-hz") {
                u8::try_from(number("refresh-hz")?).map_err(|_| "Invalid refresh-hz")?
            } else {
                0
            },
            scale: match table.get("scale") {
                None => "aspect".into(),
                Some(_) => text("scale")?,
            },
            volume: match table.get("volume") {
                None => 100,
                Some(_) => number("volume")?.try_into().map_err(|_| "Invalid volume")?,
            },
            nic_override: match table.get("nic") {
                None => None,
                Some(_) => Some(text("nic")?.parse()?),
            },
            network: match table.get("network") {
                None => true,
                Some(value) => value.as_bool().ok_or("Invalid network setting")?,
            },
            shared_folder,
            shared_folders,
            notes: text("notes")?,
            directory,
        };
        vm.validate()?;
        Ok(vm)
    }

    pub fn save(&self) -> Result<(), String> {
        self.validate()?;
        let _lock = lock_vm(&self.directory)?;
        self.write_config()
    }

    /// Save while the caller already holds this VM's lock.
    pub fn save_locked(&self) -> Result<(), String> {
        self.validate()?;
        self.write_config()
    }

    /// The tools disc is temporary. Keep the saved CD intact even if another
    /// setting is saved while the guest has the tools disc mounted.
    pub fn save_cd_locked(&mut self, tools: &Path, iso: Option<PathBuf>) -> Result<(), String> {
        if iso.as_deref() == Some(tools) {
            return Ok(());
        }
        self.cdrom = true;
        self.iso = iso;
        self.save_locked()
    }

    /// Unavailable removable media leaves the drive empty for this boot.
    pub fn open_cd(&self) -> Option<(File, u64)> {
        let file = File::open(self.iso.as_ref()?).ok()?;
        let meta = file.metadata().ok()?;
        (meta.is_file() && meta.len() >= 2048).then_some((file, meta.len()))
    }

    /// Open the new directories before committing the settings. The running
    /// core can then revoke the old handles without a second fallible open.
    #[cfg(feature = "apple")]
    pub fn save_sharing_locked(
        &mut self,
        enabled: bool,
        folders: Vec<SharedFolder>,
    ) -> Result<Option<r86::network::Share>, String> {
        let share = if enabled {
            Some(r86::network::Share::folders(&folders)?)
        } else {
            None
        };
        let mut vm = self.clone();
        vm.shared_folder = enabled;
        vm.shared_folders = folders;
        vm.save_locked()?;
        *self = vm;
        Ok(share)
    }

    fn to_toml(&self) -> Result<String, String> {
        let mut table = Table::new();
        let engine = stored_engine(&self.engine).to_owned();
        for (key, value) in [
            ("name", &self.name),
            ("os", &self.os),
            ("cpu-engine", &engine),
            ("boot-order", &self.boot_order),
            ("scale", &self.scale),
            ("notes", &self.notes),
        ] {
            table.insert(key.into(), Value::String(value.clone()));
        }
        for (key, value) in [
            ("version", 1),
            ("memory-mib", u64::from(self.memory)),
            ("disk-mib", self.disk_mib),
            ("volume", u64::from(self.volume)),
            ("refresh-hz", u64::from(self.refresh_hz)),
        ] {
            table.insert(key.into(), Value::Integer(value as i64));
        }
        #[cfg(not(target_os = "horizon"))]
        if self.frozen {
            table.insert("hdd-frozen".into(), Value::Boolean(true));
        }
        table.insert("cdrom".into(), Value::Boolean(self.cdrom));
        table.insert("network".into(), Value::Boolean(self.network));
        if let Some(model) = self.nic_override {
            let name = match model {
                NicModel::Ne2000 => "ne2000",
                NicModel::Virtio => "virtio",
            };
            table.insert("nic".into(), Value::String(name.into()));
        }
        table.insert("shared-folder".into(), Value::Boolean(self.shared_folder));
        let mut folders = Vec::new();
        for folder in &self.shared_folders {
            let mut entry = Table::new();
            entry.insert("name".into(), Value::String(folder.name.clone()));
            entry.insert(
                "path".into(),
                Value::String(folder.path.to_string_lossy().into_owned()),
            );
            entry.insert("read-only".into(), Value::Boolean(folder.read_only));
            folders.push(Value::Table(entry));
        }
        table.insert("shared-folders".into(), Value::Array(folders));
        table.insert("usb-tablet".into(), Value::Boolean(self.usb_tablet));
        for (key, path) in [
            ("disk", Some(&self.disk)),
            ("iso", self.iso.as_ref()),
            ("bios", self.bios.as_ref()),
            ("vga-bios", self.vga_bios.as_ref()),
        ] {
            if let Some(path) = path {
                let stored = path.strip_prefix(&self.directory).unwrap_or(path);
                table.insert(
                    key.into(),
                    Value::String(stored.to_str().ok_or("Paths must use valid UTF-8")?.into()),
                );
            }
        }
        toml::to_string_pretty(&table).map_err(|err| err.to_string())
    }

    fn write_config(&self) -> Result<(), String> {
        let config = self.to_toml()?;
        let temp = self.directory.join("vm.toml.new");
        let result = (|| -> std::io::Result<()> {
            let mut file = File::create(&temp)?;
            file.write_all(config.as_bytes())?;
            file.sync_all()?;
            drop(file);
            let dest = self.directory.join(CONFIG);
            #[cfg(target_os = "horizon")]
            {
                // libctru replaces an SD file by deleting the destination first.
                // Keep the last complete definition readable through either rename.
                let prev = self.directory.join("vm.toml.prev");
                if dest.exists() {
                    fs::rename(&dest, &prev)?;
                }
                if let Err(error) = fs::rename(&temp, &dest) {
                    if prev.is_file() {
                        fs::rename(&prev, &dest)?;
                    }
                    return Err(error);
                }
                if prev.is_file() {
                    fs::remove_file(prev)?;
                }
            }
            #[cfg(not(target_os = "horizon"))]
            fs::rename(&temp, dest)?;
            // Makes the rename durable. Windows cannot open a directory as a
            // file and std offers no equivalent there.
            #[cfg(all(unix, not(target_os = "horizon")))]
            File::open(&self.directory)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result.map_err(|err| format!("Cannot save virtual machine: {err}"))
    }

    /// Copy a stopped VM's disk to a fresh path, returning a portable config.
    /// The caller owns the destination directory during the copy.
    pub fn export(directory: &Path, disk_out: &Path) -> Result<String, String> {
        let _lock = lock_vm(directory)?;
        let mut vm = Self::load(directory.to_path_buf())?;
        let _disk = Disk::open(&vm.disk, false)
            .map_err(|err| format!("Cannot open disk for transfer: {err}"))?;
        let source = vm.disk.clone();
        vm.disk = PathBuf::from(transfer_disk_name(Path::new(
            disk_out
                .file_name()
                .ok_or("Missing destination disk name")?,
        ))?);
        vm.directory = PathBuf::new();
        vm.iso = None;
        vm.bios = None;
        vm.vga_bios = None;
        vm.shared_folders.clear();
        let config = vm.to_toml()?;
        match fs::symlink_metadata(disk_out) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("Cannot access transfer destination: {err}")),
            Ok(_) => return Err("The transfer destination already exists.".into()),
        }
        if let Err(err) = fs::copy(&source, disk_out) {
            let _ = fs::remove_file(disk_out);
            return Err(format!("Cannot copy disk for transfer: {err}"));
        }
        Ok(config)
    }

    /// Adopt a transferred disk into a fresh VM directory. Validate the config
    /// before creating anything; a failed import keeps the incoming disk.
    pub fn import(root: &Path, config: &str, disk: &Path) -> Result<Self, String> {
        let mut vm = Self::from_toml(PathBuf::new(), config)?;
        let disk_name = transfer_disk_name(&vm.disk)?.to_owned();
        if !fs::symlink_metadata(disk)
            .map_err(|err| format!("Cannot inspect transferred disk: {err}"))?
            .is_file()
        {
            return Err("The transferred disk must be a regular file.".into());
        }
        let _disk = Disk::open(disk, false)
            .map_err(|err| format!("Cannot open transferred disk: {err}"))?;
        vm.name = suggested_name(root, &vm.name);
        vm.directory = root.join(&vm.name);
        vm.disk = vm.directory.join(disk_name);
        vm.iso = None;
        vm.bios = None;
        vm.vga_bios = None;
        vm.shared_folders.clear();
        vm.create_directory()?;
        let result = (|| {
            let _lock = lock_vm(&vm.directory)?;
            // Finish config writes before consuming the only incoming disk.
            vm.write_config()?;
            fs::rename(disk, &vm.disk)
                .or_else(|_| {
                    fs::copy(disk, &vm.disk)?;
                    fs::remove_file(disk)
                })
                .map_err(|err| format!("Cannot move transferred disk: {err}"))
        })();
        if let Err(err) = result {
            let _ = fs::remove_dir_all(&vm.directory);
            return Err(err);
        }
        Ok(vm)
    }

    /// Create the VM with a new empty dynamic VHD of `disk_mib`.
    pub fn create_blank(&self) -> Result<(), String> {
        self.create_with(|vm| {
            Disk::create_vhd(&vm.disk, vm.disk_mib * 1024 * 1024)
                .map_err(|err| format!("Cannot create disk: {err}"))
        })
    }

    /// Create the VM around an existing disk image, used in place.
    pub fn create_existing(&self) -> Result<(), String> {
        self.create_with(|vm| {
            Disk::open(&vm.disk, false)
                .map(drop)
                .map_err(|err| format!("Cannot open existing disk: {err}"))
        })
    }

    /// Reserve the VM directory, let `make_disk` create or check the disk,
    /// then save. On failure the new directory and its contents are removed.
    pub fn create_with(
        &self,
        make_disk: impl FnOnce(&Vm) -> Result<(), String>,
    ) -> Result<(), String> {
        self.create_directory()?;
        let result = make_disk(self).and_then(|()| self.save());
        if result.is_err() {
            let _ = fs::remove_dir_all(&self.directory);
        }
        result
    }

    fn create_directory(&self) -> Result<(), String> {
        self.validate()?;
        let root = self.directory.parent().ok_or("Invalid VM directory")?;
        fs::create_dir_all(root).map_err(|err| format!("Cannot create VM library: {err}"))?;
        if name_exists(root, &self.name) {
            return Err("That virtual machine name is already in use. Choose another name.".into());
        }
        // Atomic reservation catches another manager creating the same name.
        fs::create_dir(&self.directory).map_err(|err| format!("Cannot create VM directory: {err}"))
    }

    /// Remove the VM directory, including a disk stored inside it. A disk
    /// elsewhere (an existing image the VM was created from) is kept.
    pub fn delete(&self) -> Result<(), String> {
        let _lock = lock_vm(&self.directory)?;
        fs::remove_dir_all(&self.directory)
            .map_err(|err| format!("Cannot delete virtual machine: {err}"))
    }

    /// Build a powered-on PC for this VM. Unless the VM names its own ROMs,
    /// firmware comes from `firmware`: BIOS plus the frontend's `vga_bios`
    /// (frontends may ship a VGA BIOS with extra modes for their screen).
    /// The caller holds the VM lock for the machine's lifetime and flushes
    /// its disks when done.
    pub fn machine(&self, firmware: &Path, vga_bios: &str) -> Result<Machine, StartError> {
        self.validate()?;
        let read = |path: &Path| {
            fs::read(path).map_err(|err| format!("Cannot read {}: {err}", path.display()))
        };
        let mut machine =
            Machine::new_firmware(self.memory as usize * 1024 * 1024, FirmwareDisplay::Vga)?;
        if self.usb_tablet {
            machine.attach_usb_tablet();
        }
        machine.set_boot_order(if self.boot_order == "cdrom" {
            BootOrder::CdromFirst
        } else {
            BootOrder::DiskFirst
        });
        machine.load_bios_rom(&read(self.bios.as_deref().unwrap_or(&firmware.join(BIOS)))?)?;
        machine.load_option_rom(
            0x000c_0000,
            &read(self.vga_bios.as_deref().unwrap_or(&firmware.join(vga_bios)))?,
        )?;
        #[cfg(target_os = "horizon")]
        let writable = true;
        #[cfg(not(target_os = "horizon"))]
        let writable = !self.frozen;
        let disk = Disk::open(&self.disk, writable).map_err(|err| StartError {
            message: format!("Cannot open disk {}: {err}", self.disk.display()),
            disk_access_denied: matches!(
                err, r86::disk::DiskError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied
            ),
        })?;
        #[cfg(not(target_os = "horizon"))]
        let disk = if self.frozen { disk.frozen() } else { disk };
        machine.attach_disk(disk);
        if self.cdrom {
            let inserted = self
                .open_cd()
                .is_some_and(|(file, _)| machine.attach_file_cdrom(file, false).is_ok());
            if !inserted {
                machine.attach_secondary_cdrom(Vec::new());
            }
        }
        machine.set_jit_enabled(self.jit_enabled())?;
        machine.use_realtime_clock()?;
        machine.reset_bios();
        #[cfg(whp)]
        if self.use_whp() {
            machine.enable_whp(self.whp_fxsr())?;
        }
        Ok(machine)
    }

    // Only the NT-based Windows presets starting at Windows 2000 opt in.
    // The OS field is the saved preset, independent of the VM name.
    #[cfg(whp)]
    pub fn use_whp(&self) -> bool {
        self.engine == "whp" || (self.auto_whp() && Machine::whp_available())
    }

    // Windows 2000 can restore an uninitialized MXCSR when FXSR is
    // advertised without SSE. Select its legacy x87 save/restore path.
    #[cfg(whp)]
    fn whp_fxsr(&self) -> bool {
        self.os != "Windows 2000"
    }

    #[cfg(whp)]
    fn auto_whp(&self) -> bool {
        stored_engine(&self.engine) == "auto"
            && matches!(
                self.os.as_str(),
                "Windows 2000"
                    | "Windows XP"
                    | "Windows Vista"
                    | "Windows 7"
                    | "Windows 8"
                    | "Windows 8.1"
                    | "Windows 10"
                    | "Windows 11"
            )
    }

    /// Resolve the native engine without rewriting the saved preference.
    pub fn jit_enabled(&self) -> bool {
        DEFAULT_JIT && self.wants_jit()
    }

    /// Auto requests JIT for every guest OS, independently of this host's
    /// native JIT capability.
    pub fn wants_jit(&self) -> bool {
        matches!(stored_engine(&self.engine), "auto" | "jit")
    }
}

#[cfg(test)]
mod tests {
    use super::super::guest_os::PRESETS;
    use super::*;

    #[cfg(all(target_os = "windows", target_arch = "x86_64", not(whp)))]
    #[test]
    fn x64_interpreter_build_preserves_saved_engine_preferences() {
        for engine in ["auto", "whp", "interpreter"] {
            let mut vm = Vm::new(
                Path::new("VMs"),
                "Guest".into(),
                super::super::guest_os::by_name("Windows 2000"),
            );
            vm.engine = engine.into();
            let loaded = Vm::from_toml(vm.directory.clone(), &vm.to_toml().unwrap()).unwrap();
            assert_eq!(loaded.engine, engine);
            assert!(!loaded.jit_enabled());
        }
    }

    #[cfg(whp)]
    #[test]
    fn auto_whp_requires_an_eligible_windows_guest() {
        for preset in PRESETS {
            let mut vm = Vm::new(Path::new("VMs"), "Windows 2000".into(), preset);
            let eligible = matches!(preset.id, "win2000" | "winxp" | "win7");
            assert_eq!(vm.auto_whp(), eligible, "{}", preset.name);
            assert_eq!(vm.whp_fxsr(), preset.id != "win2000", "{}", preset.name);
            vm.engine = "interpreter".into();
            assert!(!vm.auto_whp());
            assert!(!vm.use_whp());
            vm.engine = "whp".into();
            assert!(vm.use_whp());
            let loaded = Vm::from_toml(vm.directory.clone(), &vm.to_toml().unwrap()).unwrap();
            assert_eq!(loaded.engine, "whp");
        }
    }

    #[test]
    fn windows_7_selects_virtio_unless_the_user_pinned_a_nic() {
        let preset = super::super::guest_os::by_name("Windows 7");
        let mut vm = Vm::new(Path::new("VMs"), "Windows XP 2".into(), preset);
        assert!(vm.network);
        assert_eq!(vm.nic_model(), NicModel::Virtio);
        let saved = vm.to_toml().unwrap();
        let load = |text: &str| Vm::from_toml(PathBuf::from("VMs/Guest"), text);
        vm = load(&saved).unwrap();
        assert_eq!(vm.nic_model(), NicModel::Virtio);
        vm.os = "Windows XP".into();
        assert_eq!(vm.nic_model(), NicModel::Ne2000);
        vm.os = "Windows 7".into();
        assert_eq!(vm.nic_model(), NicModel::Virtio);
        let pinned = load(&format!("nic = 'ne2000'\n{saved}")).unwrap();
        assert_eq!(
            load(&pinned.to_toml().unwrap()).unwrap().nic_model(),
            NicModel::Ne2000
        );
        assert!(load(&format!("nic = 'unknown'\n{saved}")).is_err());
    }

    #[test]
    fn refresh_hz_loads_auto_and_round_trips_only_supported_rates() {
        let mut vm = Vm::new(Path::new("VMs"), "Guest".into(), &PRESETS[0]);
        let mut table: Table = vm.to_toml().unwrap().parse().unwrap();
        table.remove("refresh-hz");
        let load =
            |t: &Table| Vm::from_toml(PathBuf::from("VMs/Guest"), &toml::to_string(t).unwrap());
        assert_eq!(load(&table).unwrap().refresh_hz, 0);
        for hz in [0, 10, 20, 30, 60] {
            vm.refresh_hz = hz;
            assert_eq!(
                Vm::from_toml(vm.directory.clone(), &vm.to_toml().unwrap())
                    .unwrap()
                    .refresh_hz,
                hz
            );
        }
        for invalid in [
            Value::Integer(-1),
            Value::Integer(15),
            Value::Integer(256),
            Value::String("20".into()),
        ] {
            table.insert("refresh-hz".into(), invalid);
            assert!(load(&table).is_err());
        }
    }

    #[cfg(not(target_os = "horizon"))]
    #[test]
    fn tools_disc_preserves_the_saved_cd_and_missing_images_boot_empty() {
        let root = std::env::temp_dir().join(format!("r86-vm-cd-{}", std::process::id()));
        let mut vm = Vm::new(&root, "Guest".into(), &PRESETS[0]);
        fs::create_dir_all(&vm.directory).unwrap();
        let lock = lock_vm(&vm.directory).unwrap();
        let tools = root.join(TOOLS_ISO);
        // A user image with the same filename is still a normal CD.
        let user = vm.directory.join(TOOLS_ISO);
        vm.save_cd_locked(&tools, Some(user.clone())).unwrap();
        let config = vm.directory.join(CONFIG);
        let original = format!(
            "# Keep this comment\n{}",
            fs::read_to_string(&config).unwrap()
        );
        fs::write(&config, &original).unwrap();
        vm.save_cd_locked(&tools, Some(tools.clone())).unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
        vm.volume = 25;
        vm.save_locked().unwrap();
        let saved = Vm::load(vm.directory.clone()).unwrap();
        assert_eq!(saved.iso, Some(user));
        assert!(saved.open_cd().is_none());
        let iso = saved.iso.as_ref().unwrap();
        fs::create_dir(iso).unwrap();
        assert!(saved.open_cd().is_none());
        fs::remove_dir(iso).unwrap();
        fs::write(iso, [0u8; 2048]).unwrap();
        assert_eq!(saved.open_cd().unwrap().1, 2048);
        vm.save_cd_locked(&tools, None).unwrap();
        assert!(Vm::load(vm.directory.clone()).unwrap().iso.is_none());
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(target_os = "horizon"))]
    #[test]
    fn names_disks_settings_and_locks_survive_reopen_without_overwriting() {
        let root = std::env::temp_dir().join(format!("r86-vm-store-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let name = suggested_name(&root, "Windows 98");
        let mut vm = Vm::new(&root, name.clone(), &PRESETS[2]);
        vm.disk_mib = 8;
        vm.notes = "quotes \" and newlines\n中文".into();
        vm.scale = "integer".into();
        vm.volume = 25;
        vm.network = false;
        assert_eq!(vm.nic_model(), NicModel::Ne2000);
        vm.nic_override = Some(NicModel::Virtio);
        assert!(vm.shared_folder && vm.shared_folders.is_empty());
        vm.usb_tablet = true;
        vm.create_blank().unwrap();
        let original = fs::read(&vm.disk).unwrap();
        assert!(vm.create_blank().is_err());
        assert_eq!(fs::read(&vm.disk).unwrap(), original);
        assert_eq!(suggested_name(&root, "Windows 98"), "Windows 98 2");
        assert!(name_exists(&root, &name.to_uppercase()));
        let reopened = Vm::load(vm.directory.clone()).unwrap();
        assert_eq!(reopened.disk, vm.disk);
        assert_eq!(reopened.notes, vm.notes);
        assert_eq!(reopened.scale, "integer");
        assert_eq!((reopened.volume, reopened.network), (25, false));
        assert_eq!(reopened.nic_model(), NicModel::Virtio);
        assert!(reopened.usb_tablet);
        assert!(reopened.shared_folder);
        assert!(!vm.directory.join("Share").exists());
        assert!(reopened.iso.is_none());
        assert!(!reopened.frozen);
        let lock = lock_vm(&vm.directory).unwrap();
        assert!(vm.save().is_err());
        assert!(vm.delete().is_err());
        drop(lock);
        vm.memory = 32;
        vm.frozen = true;
        vm.save().unwrap();
        let listed = list(&root);
        assert_eq!(listed.len(), 1);
        let saved = listed[0].as_ref().unwrap();
        assert_eq!(saved.memory, 32);
        assert!(saved.frozen);
        {
            let mut machine = saved
                .machine(Path::new("firmware/seabios"), "vgabios-stdvga.bin")
                .unwrap();
            let disk = machine.hdd_mut().unwrap();
            disk.write(0, &[0x5a; 512]).unwrap();
            disk.flush().unwrap();
        }
        assert_eq!(fs::read(&vm.disk).unwrap(), original);
        vm.delete().unwrap();
        assert!(list(&root).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(target_os = "horizon"))]
    #[test]
    fn shared_drive_defaults_empty_and_preserves_explicit_opt_out() {
        let path = std::env::temp_dir().join(format!("r86-share-settings-{}", std::process::id()));
        let mut vm = Vm::new(&path, "Test".into(), &PRESETS[0]);
        let mut legacy: Table = vm.to_toml().unwrap().parse().unwrap();
        legacy.remove("shared-folder");
        legacy.remove("shared-folders");
        let load =
            |t: &Table| Vm::from_toml(path.join("Test"), &toml::to_string(t).unwrap()).unwrap();
        assert!(load(&legacy).shared_folder);
        fs::create_dir_all(vm.directory.join("Share")).unwrap();
        assert!(load(&legacy).shared_folders.is_empty());
        legacy.insert("shared-folder".into(), Value::Boolean(true));
        let old = load(&legacy);
        assert_eq!(old.shared_folders[0].path, vm.directory.join("Share"));
        assert!(!old.shared_folders[0].read_only);
        vm.shared_folder = false;
        vm.shared_folders
            .push(SharedFolder::new(path.join("Documents")));
        let loaded = Vm::from_toml(vm.directory.clone(), &vm.to_toml().unwrap()).unwrap();
        assert!(!loaded.shared_folder);
        assert_eq!(loaded.shared_folders, vm.shared_folders);
        assert!(loaded.shared_folders[0].read_only);
        vm.shared_folder = true;
        vm.shared_folders.clear();
        assert!(
            Vm::from_toml(vm.directory.clone(), &vm.to_toml().unwrap())
                .unwrap()
                .shared_folders
                .is_empty()
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn invalid_names_cannot_escape_the_library() {
        for name in [
            "",
            "..",
            "../outside",
            "a/b",
            "a\\b",
            " spaced ",
            "line\nbreak",
        ] {
            assert!(validate_name(name).is_err(), "{name}");
        }
    }
}
