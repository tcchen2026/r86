//! Free operating systems offered by the new-VM wizard, and the background
//! job that prepares one: install FreeDOS from r86's DOS kit onto a new disk,
//! or download a live CD, verify its SHA-256 and unpack it.
//!
//! The 3DS offers the bundled FreeDOS kit. Other handhelds also offer a live CD.
#[cfg(not(target_os = "horizon"))]
#[path = "catalog/download.rs"]
mod download;

#[cfg(not(target_os = "horizon"))]
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use super::vm_store::Vm;

pub struct FreeOs {
    pub title: &'static str,
    pub detail: &'static str,
    /// Suggested VM name.
    pub name: &'static str,
    /// guest_os preset name.
    pub preset: &'static str,
    pub memory_mib: u32,
    pub disk_mib: u64,
    /// Shown before downloading; 0 when the OS ships with r86.
    pub download_mib: u64,
    pub media: Media,
}

pub enum Media {
    /// FreeDOS installed from the DOS kit in r86's share directory onto a new
    /// disk of the chosen size.
    FreeDos,
    /// A CD image inside a zip archive, attached to a VM with a blank disk.
    #[cfg(not(target_os = "horizon"))]
    ZippedIso {
        url: &'static str,
        zip: &'static str,
        zip_size: u64,
        zip_sha256: &'static str,
        iso: &'static str,
    },
}

pub const CATALOG: &[FreeOs] = &[
    #[cfg(not(target_os = "horizon"))]
    FreeOs {
        title: "ReactOS 0.4.15",
        detail: "Windows-like, live CD",
        name: "ReactOS",
        preset: "ReactOS",
        memory_mib: 128,
        disk_mib: 4096,
        download_mib: 82,
        media: Media::ZippedIso {
            url: "https://sourceforge.net/projects/reactos/files/ReactOS/0.4.15/ReactOS-0.4.15-release-1-gdbb43bbaeb2-x86-live.zip/download",
            zip: "ReactOS-0.4.15-release-1-gdbb43bbaeb2-x86-live.zip",
            zip_size: 85_540_881,
            zip_sha256: "ab5e4a1686b0c6d8c61b5c536dd94de36befe1d2345cec1b865f3ca43b2b2e54",
            iso: "ReactOS-0.4.15-release-1-gdbb43bbaeb2-x86-live.iso",
        },
    },
    FreeOs {
        title: "FreeDOS",
        detail: "ready to use",
        name: "FreeDOS",
        preset: "DOS",
        memory_mib: 32,
        disk_mib: 512,
        download_mib: 0,
        media: Media::FreeDos,
    },
];

#[derive(Default)]
struct State {
    stage: Mutex<String>,
    progress: Mutex<(u64, u64)>,
    cancel: AtomicBool,
}

impl State {
    fn stage(&self, stage: &str, total: u64) {
        *self.stage.lock().unwrap() = stage.into();
        *self.progress.lock().unwrap() = (0, total);
    }
    #[cfg(not(target_os = "horizon"))]
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Cancelled.".into())
        } else {
            Ok(())
        }
    }
}

/// A preparation running on a worker thread. The UI polls it.
pub struct Job {
    state: Arc<State>,
    handle: Option<JoinHandle<Result<Vm, String>>>,
}

impl Job {
    /// (stage, bytes done, bytes total or 0 when unknown).
    pub fn status(&self) -> (String, u64, u64) {
        let stage = self.state.stage.lock().unwrap().clone();
        let (done, total) = *self.state.progress.lock().unwrap();
        (stage, done, total)
    }

    pub fn cancel(&self) {
        self.state.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.state.cancel.load(Ordering::Relaxed)
    }

    pub fn finished(&mut self) -> Option<Result<Vm, String>> {
        if !self.handle.as_ref()?.is_finished() {
            return None;
        }
        Some(
            self.handle
                .take()?
                .join()
                .unwrap_or_else(|_| Err("The preparation thread failed.".into())),
        )
    }
}

/// Create `vm` (memory, name and library already set) with `os` installed
/// or its CD attached. Downloaded CD images are kept in `iso_dir` for reuse.
pub fn install(os: &'static FreeOs, vm: Vm, share: PathBuf, _iso_dir: PathBuf) -> Job {
    spawn(move |worker| {
        let mut vm = vm;
        match &os.media {
            Media::FreeDos => plant(&mut vm, "freedos", &share, worker)?,
            #[cfg(not(target_os = "horizon"))]
            Media::ZippedIso {
                url,
                zip,
                zip_size,
                zip_sha256,
                iso,
            } => {
                let iso_dir = _iso_dir;
                fs::create_dir_all(&iso_dir)
                    .map_err(|err| format!("Cannot create {}: {err}", iso_dir.display()))?;
                let iso_path = iso_dir.join(iso);
                if !iso_path.is_file() {
                    let zip_path = iso_dir.join(zip);
                    if !zip_path.is_file() {
                        worker.stage("Downloading", *zip_size);
                        download::fetch(url, &zip_path, worker)?;
                    }
                    worker.stage("Checking the download", 0);
                    download::verify(&zip_path, *zip_size, zip_sha256)?;
                    worker.stage("Unpacking", 0);
                    download::unzip(&zip_path, iso, &iso_path, worker)?;
                    let _ = fs::remove_file(&zip_path);
                }
                vm.iso = Some(iso_path);
                worker.stage("Creating the VM", 0);
                vm.create_blank()?;
            }
        }
        Ok(vm)
    })
}

/// Create `vm` on a new disk with FreeDOS set up to run the Windows setup
/// (`os_id` "win31", "win95", "win98" or "winme") from the VM's CD on first
/// boot.
pub fn install_windows(os_id: &'static str, vm: Vm, share: PathBuf) -> Job {
    spawn(move |worker| {
        let mut vm = vm;
        plant(&mut vm, os_id, &share, worker)?;
        Ok(vm)
    })
}

fn spawn(work: impl FnOnce(&State) -> Result<Vm, String> + Send + 'static) -> Job {
    let state = Arc::new(State::default());
    let worker = state.clone();
    Job {
        state,
        handle: Some(std::thread::spawn(move || work(&worker))),
    }
}

/// Create `vm` with a new `vm.disk_mib` disk holding FreeDOS from the kit.
fn plant(vm: &mut Vm, os_id: &str, share: &Path, state: &State) -> Result<(), String> {
    state.stage("Installing FreeDOS", 0);
    vm.create_with(|vm| {
        r86::dos_disk::create(&vm.disk, vm.disk_mib, os_id, share, |done, total| {
            *state.progress.lock().unwrap() = (done, total);
        })
    })
}
