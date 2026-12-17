//! "Edit this VM": the handheld's VM settings (handheld/screens.rs Settings)
//! that the Windows app uses: OS type, memory, CD, boot order, CPU and network.
//! The VM must be off; saving takes its lock.

use std::cell::RefCell;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::guest_os::{self, MEMORY_CHOICES, PRESETS};
use crate::ui::{
    enable, instance, item, message_box, open_file, resource, send_text, set_icons, set_text,
    size_text, text_of, with,
};
use crate::vm_store::Vm;

// Dialog and control IDs, as in r86-win.rc.
const IDD_EDIT_VM: u16 = 102;
const ID_OS: i32 = 40;
const ID_MEMORY: i32 = 41;
const ID_CD: i32 = 42;
const ID_CHOOSE: i32 = 43;
const ID_EJECT: i32 = 44;
const ID_BOOT: i32 = 45;
const ID_NETWORK: i32 = 46;
const ID_DISK: i32 = 47;
const ID_ENGINE: i32 = 48;
const ID_SHARE: i32 = 49;
const ID_FOLDERS: i32 = 50;
const ID_ADD: i32 = 51;
const ID_CHANGE: i32 = 52;
const ID_REMOVE: i32 = 53;
const ID_ALIAS: i32 = 54;
const ID_READ_ONLY: i32 = 55;
const ID_OK: i32 = IDOK.0;
const ID_CANCEL: i32 = IDCANCEL.0;

#[cfg(whp)]
fn whp_selection(engine: &str) -> usize {
    match engine {
        "whp" => 1,
        "interpreter" | "jit" => 2,
        _ => 0,
    }
}

fn choose_folder(owner: HWND) -> Option<PathBuf> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    // SAFETY: the dialog lives on this UI thread inside the COM apartment.
    // Release the shell's string and all interfaces before uninitializing COM.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
        let chosen = (|| {
            let picker: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            picker
                .SetOptions(picker.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
                .ok()?;
            picker.Show(Some(owner)).ok()?;
            let path = picker
                .GetResult()
                .ok()?
                .GetDisplayName(SIGDN_FILESYSPATH)
                .ok()?;
            let value = path.to_string().ok().map(PathBuf::from);
            CoTaskMemFree(Some(path.0.cast()));
            value
        })();
        CoUninitialize();
        chosen
    }
}

struct EditVm {
    hwnd: HWND,
    vm: Vm,
    /// The memory list's values: the choices plus the VM's own size.
    memory: Vec<u32>,
    iso: Option<PathBuf>,
    saved: bool,
}

thread_local! {
    static EDIT_VM: RefCell<Option<EditVm>> = const { RefCell::new(None) };
}

/// Runs the modal dialog on a stopped VM. Returns whether it saved changes.
pub fn run(owner: HWND, vm: Vm) -> bool {
    let mut memory = MEMORY_CHOICES.to_vec();
    if !memory.contains(&vm.memory) {
        memory.push(vm.memory);
        memory.sort_unstable();
    }
    EDIT_VM.with(|cell| {
        *cell.borrow_mut() = Some(EditVm {
            hwnd: HWND::default(),
            iso: vm.iso.clone(),
            vm,
            memory,
            saved: false,
        })
    });
    // SAFETY: a modal dialog from this module's resources.
    unsafe {
        DialogBoxParamW(
            Some(instance()),
            resource(IDD_EDIT_VM),
            Some(owner),
            Some(edit_proc),
            LPARAM(0),
        )
    };
    EDIT_VM
        .with(|cell| cell.borrow_mut().take())
        .is_some_and(|dialog| dialog.saved)
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, w: WPARAM, _l: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        set_icons(hwnd);
        return with(&EDIT_VM, |dialog| {
            dialog.hwnd = hwnd;
            dialog.init();
            true
        });
    }
    with(&EDIT_VM, |dialog| dialog.handle(msg, w))
}

impl EditVm {
    fn item(&self, id: i32) -> HWND {
        item(self.hwnd, id)
    }

    fn selection(&self, id: i32) -> usize {
        // SAFETY: combo box query.
        let index = unsafe { SendMessageW(self.item(id), CB_GETCURSEL, None, None) }.0;
        index.max(0) as usize
    }

    fn select(&self, id: i32, index: usize) {
        // SAFETY: combo box selection.
        unsafe { SendMessageW(self.item(id), CB_SETCURSEL, Some(WPARAM(index)), None) };
    }

    fn init(&mut self) {
        set_text(self.hwnd, &format!("Edit {}", self.vm.name));
        let os = self.item(ID_OS);
        for preset in PRESETS {
            send_text(os, CB_ADDSTRING, preset.name);
        }
        let preset = guest_os::by_name(&self.vm.os);
        self.select(
            ID_OS,
            PRESETS.iter().position(|p| p.id == preset.id).unwrap_or(0),
        );
        self.fill_memory(self.vm.memory);
        self.show_cd();
        let boot = self.item(ID_BOOT);
        send_text(boot, CB_ADDSTRING, "Hard disk first");
        send_text(boot, CB_ADDSTRING, "CD first");
        self.select(ID_BOOT, (self.vm.boot_order == "cdrom") as usize);
        let engine = self.item(ID_ENGINE);
        #[cfg(whp)]
        {
            for label in ["Auto", "WHP", "Interpreter"] {
                send_text(engine, CB_ADDSTRING, label);
            }
            self.select(ID_ENGINE, whp_selection(&self.vm.engine));
        }
        #[cfg(not(whp))]
        {
            if r86::machine::DEFAULT_JIT {
                send_text(engine, CB_ADDSTRING, "A64 JIT");
            }
            send_text(engine, CB_ADDSTRING, "Interpreter");
            self.select(
                ID_ENGINE,
                (r86::machine::DEFAULT_JIT && !self.vm.wants_jit()) as usize,
            );
            enable(engine, r86::machine::DEFAULT_JIT);
        }
        for (id, checked) in [
            (ID_NETWORK, self.vm.network),
            (ID_SHARE, self.vm.shared_folder),
        ] {
            let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
            // SAFETY: a check box of this dialog.
            unsafe {
                SendMessageW(
                    self.item(id),
                    BM_SETCHECK,
                    Some(WPARAM(state.0 as usize)),
                    None,
                )
            };
        }
        enable(self.item(ID_SHARE), self.vm.network);
        self.show_folders(0);
        set_text(
            self.item(ID_DISK),
            &format!("Hard disk: {}", self.vm.disk.display()),
        );
    }

    /// Lists the memory sizes, marking the OS type's, with `current` selected.
    fn fill_memory(&self, current: u32) {
        let list = self.item(ID_MEMORY);
        let recommended = PRESETS[self.selection(ID_OS).min(PRESETS.len() - 1)].memory_mib;
        // SAFETY: combo box message.
        unsafe { SendMessageW(list, CB_RESETCONTENT, None, None) };
        for &mib in &self.memory {
            let size = size_text(u64::from(mib));
            let text = if mib == recommended {
                format!("{size} (recommended)")
            } else {
                size
            };
            send_text(list, CB_ADDSTRING, &text);
        }
        let index = self.memory.iter().position(|&m| m == current).unwrap_or(0);
        self.select(ID_MEMORY, index);
    }

    fn show_cd(&self) {
        let text = self
            .iso
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or("empty".into(), |n| n.to_string_lossy().into_owned());
        set_text(self.item(ID_CD), &text);
    }

    fn show_folders(&self, index: usize) {
        let list = self.item(ID_FOLDERS);
        // SAFETY: reset and repopulate the folder combo box.
        unsafe { SendMessageW(list, CB_RESETCONTENT, None, None) };
        if self.vm.shared_folders.is_empty() {
            send_text(
                list,
                CB_ADDSTRING,
                "No folders. Z: contains only README.TXT.",
            );
        }
        for folder in &self.vm.shared_folders {
            send_text(list, CB_ADDSTRING, &folder.path.to_string_lossy());
        }
        self.select(
            ID_FOLDERS,
            index.min(self.vm.shared_folders.len().saturating_sub(1)),
        );
        self.show_folder();
    }

    fn show_folder(&self) {
        let selected = self.vm.shared_folders.get(self.selection(ID_FOLDERS));
        for id in [ID_FOLDERS, ID_ALIAS, ID_READ_ONLY, ID_CHANGE, ID_REMOVE] {
            enable(self.item(id), selected.is_some());
        }
        set_text(self.item(ID_ALIAS), selected.map_or("", |f| &f.name));
        let check = if selected.is_none_or(|f| f.read_only) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        // SAFETY: set the selected folder's check box.
        unsafe {
            SendMessageW(
                self.item(ID_READ_ONLY),
                BM_SETCHECK,
                Some(WPARAM(check.0 as usize)),
                None,
            )
        };
    }

    fn checked(&self, id: i32) -> bool {
        // SAFETY: a check box of this dialog.
        unsafe { SendMessageW(self.item(id), BM_GETCHECK, None, None).0 == BST_CHECKED.0 as isize }
    }

    fn handle(&mut self, msg: u32, w: WPARAM) -> bool {
        if msg != WM_COMMAND {
            return false;
        }
        let (id, code) = ((w.0 & 0xffff) as i32, (w.0 >> 16) as u32);
        match id {
            ID_OK => self.save(),
            // SAFETY: closes this modal dialog.
            ID_CANCEL => unsafe {
                let _ = EndDialog(self.hwnd, 0);
            },
            ID_OS if code == CBN_SELCHANGE => {
                let memory = self.memory[self.selection(ID_MEMORY).min(self.memory.len() - 1)];
                self.fill_memory(memory);
            }
            ID_NETWORK => enable(self.item(ID_SHARE), self.checked(ID_NETWORK)),
            ID_FOLDERS if code == CBN_SELCHANGE => self.show_folder(),
            ID_ADD | ID_CHANGE => {
                if let Some(path) = choose_folder(self.hwnd) {
                    let index = self.selection(ID_FOLDERS);
                    if id == ID_ADD {
                        self.vm
                            .shared_folders
                            .push(r86::network::SharedFolder::new(path));
                        self.show_folders(self.vm.shared_folders.len() - 1);
                    } else if let Some(folder) = self.vm.shared_folders.get_mut(index) {
                        folder.change_path(path);
                        self.show_folders(index);
                    }
                }
            }
            ID_REMOVE => {
                let index = self.selection(ID_FOLDERS);
                if index < self.vm.shared_folders.len() {
                    self.vm.shared_folders.remove(index);
                    self.show_folders(index);
                }
            }
            ID_ALIAS | ID_READ_ONLY => {
                let index = self.selection(ID_FOLDERS);
                let alias = text_of(self.item(ID_ALIAS));
                let read_only = self.checked(ID_READ_ONLY);
                if let Some(folder) = self.vm.shared_folders.get_mut(index) {
                    folder.name = alias;
                    folder.read_only = read_only;
                }
            }
            ID_CHOOSE => {
                let filter = [("CD images (*.iso)", "*.iso"), ("All files", "*.*")];
                if let Some(path) = open_file(self.hwnd, "Choose a CD image", &filter) {
                    self.iso = Some(path.into());
                    self.show_cd();
                }
            }
            ID_EJECT => {
                self.iso = None;
                self.show_cd();
            }
            _ => return false,
        }
        true
    }

    fn save(&mut self) {
        let os = PRESETS[self.selection(ID_OS).min(PRESETS.len() - 1)].name;
        let memory = self.memory[self.selection(ID_MEMORY).min(self.memory.len() - 1)];
        let boot = if self.selection(ID_BOOT) == 1 {
            "cdrom"
        } else {
            "disk"
        };
        let network = self.checked(ID_NETWORK);
        let shared_folder = self.checked(ID_SHARE);
        let selection = self.selection(ID_ENGINE);
        let vm = &mut self.vm;
        // Preserve auto and preferences copied from other hosts on unrelated edits.
        #[cfg(whp)]
        if selection != whp_selection(&vm.engine) {
            vm.engine = ["auto", "whp", "interpreter"][selection].into();
        }
        #[cfg(not(whp))]
        if r86::machine::DEFAULT_JIT && (selection == 0) != vm.wants_jit() {
            vm.engine = if selection == 0 { "jit" } else { "interpreter" }.into();
        }
        vm.os = os.into();
        vm.memory = memory;
        vm.iso = self.iso.clone();
        if vm.iso.is_some() {
            vm.cdrom = true;
        }
        vm.boot_order = boot.into();
        vm.network = network;
        vm.shared_folder = shared_folder;
        if shared_folder && let Err(err) = r86::network::Share::folders(&vm.shared_folders) {
            message_box(self.hwnd, &err, MB_ICONERROR);
            return;
        }
        match vm.save() {
            Ok(()) => {
                self.saved = true;
                // SAFETY: closes this modal dialog.
                let _ = unsafe { EndDialog(self.hwnd, 1) };
            }
            Err(err) => {
                let text = format!("Cannot save the settings.\n\n{err}");
                message_box(self.hwnd, &text, MB_OK | MB_ICONERROR);
            }
        }
    }
}
