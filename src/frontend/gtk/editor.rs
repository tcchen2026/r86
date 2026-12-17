//! The new-machine and settings dialogs share the same presets and drive controls.
use super::{Library, Vm, action, engine_name, error, guest_os, label, muted, vm_store};
use gtk::prelude::*;
use gtk::{ComboBoxText, Orientation, ResponseType, gio, glib};
use r86::network::SharedFolder;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub(super) fn choose(parent: &impl IsA<gtk::Window>, disk: bool) -> Option<PathBuf> {
    let title = if disk {
        "Open Existing Disk"
    } else {
        "Choose CD Image"
    };
    let picker = gtk::FileChooserNative::new(
        Some(title),
        Some(parent),
        gtk::FileChooserAction::Open,
        Some("Open"),
        Some("Cancel"),
    );
    let images = gtk::FileFilter::new();
    images.set_name(Some(if disk {
        "Hard disk images"
    } else {
        "CD images"
    }));
    let extensions: &[&str] = if disk {
        &["vhd", "img", "raw", "hdd"]
    } else {
        &["iso"]
    };
    for ext in extensions {
        images.add_pattern(&format!("*.{ext}"));
        images.add_pattern(&format!("*.{}", ext.to_uppercase()));
    }
    picker.add_filter(images);
    let all = gtk::FileFilter::new();
    all.set_name(Some("All files"));
    all.add_pattern("*");
    picker.add_filter(all);
    (picker.run() == ResponseType::Accept)
        .then(|| picker.filename())
        .flatten()
}

fn row(grid: &gtk::Grid, index: i32, name: &str, field: &impl IsA<gtk::Widget>) {
    let key = label(name);
    key.set_xalign(1.);
    grid.attach(&key, 0, index, 1, 1);
    field.set_hexpand(true);
    grid.attach(field, 1, index, 1, 1);
}

fn page(notebook: &gtk::Notebook, name: &str) -> gtk::Grid {
    let grid = gtk::Grid::builder()
        .column_spacing(16)
        .row_spacing(12)
        .build();
    grid.set_border_width(20);
    notebook.append_page(&grid, Some(&label(name)));
    grid
}

fn combo(options: &[(&str, &str)], value: &str) -> ComboBoxText {
    let field = ComboBoxText::new();
    for (id, text) in options {
        field.append(Some(id), text);
    }
    field.set_active_id(Some(value));
    field
}

fn choose_folder(dialog: &gtk::Dialog) -> Option<PathBuf> {
    let picker = gtk::FileChooserNative::new(
        Some("Choose Shared Folder"),
        Some(dialog),
        gtk::FileChooserAction::SelectFolder,
        Some("Choose"),
        Some("Cancel"),
    );
    (picker.run() == ResponseType::Accept)
        .then(|| picker.filename())
        .flatten()
}

type Folders = Rc<RefCell<Vec<SharedFolder>>>;

fn list_folders(dialog: &gtk::Dialog, list: &gtk::Box, folders: &Folders) {
    for row in list.children() {
        list.remove(&row);
    }
    if folders.borrow().is_empty() {
        list.add(&muted(
            "Z: contains only README.TXT until you add a folder.",
        ));
    }
    for (i, folder) in folders.borrow().iter().enumerate() {
        let row = gtk::Box::new(Orientation::Vertical, 4);
        let fields = gtk::Box::new(Orientation::Horizontal, 6);
        let name = gtk::Entry::new();
        name.set_text(&folder.name);
        name.connect_changed(glib::clone!(@strong folders => move |entry| {
            folders.borrow_mut()[i].name = entry.text().into();
        }));
        let read_only = gtk::CheckButton::with_label("Read only");
        read_only.set_active(folder.read_only);
        read_only.connect_toggled(glib::clone!(@strong folders => move |b| {
            folders.borrow_mut()[i].read_only = b.is_active();
        }));
        fields.add(&label("Z:\\"));
        fields.pack_start(&name, true, true, 0);
        fields.add(&read_only);
        fields.add(&action(
            "Change…",
            glib::clone!(@weak dialog, @weak list, @strong folders => move || {
                if let Some(path) = choose_folder(&dialog) {
                    folders.borrow_mut()[i].change_path(path);
                    list_folders(&dialog, &list, &folders);
                }
            }),
        ));
        fields.add(&action(
            "Remove",
            glib::clone!(@weak dialog, @weak list, @strong folders => move || {
                folders.borrow_mut().remove(i);
                list_folders(&dialog, &list, &folders);
            }),
        ));
        row.add(&fields);
        let path = muted(&folder.path.to_string_lossy());
        path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        path.set_xalign(0.);
        path.set_tooltip_text(Some(&folder.path.to_string_lossy()));
        row.add(&path);
        list.add(&row);
    }
    list.show_all();
}

struct Form {
    source: ComboBoxText,
    media: RefCell<Option<PathBuf>>,
    name: gtk::Entry,
    suggestion: RefCell<String>,
    system: ComboBoxText,
    memory: ComboBoxText,
    capacity: gtk::SpinButton,
    engine: ComboBoxText,
    boot: ComboBoxText,
    volume: gtk::Scale,
    network: gtk::CheckButton,
    shared: gtk::CheckButton,
    folders: Folders,
    notes: gtk::TextBuffer,
    hint: gtk::Label,
}

impl Form {
    fn new(lib: &Library, dialog: &gtk::Dialog, vm: Option<&Vm>) -> Rc<Self> {
        let book = gtk::Notebook::new();
        book.set_border_width(12);
        dialog.content_area().add(&book);
        let basic = page(&book, "Machine");
        let devices = page(&book, "Devices");
        let source = combo(
            &[
                ("dos", "FreeDOS (included)"),
                ("cd", "Install from a CD image"),
                ("disk", "Use an existing disk image"),
                ("blank", "Create an empty disk"),
            ],
            if vm.is_some() { "cd" } else { "dos" },
        );
        if vm.is_none() {
            row(&basic, 0, "Source", &source);
        }
        let name = gtk::Entry::new();
        name.set_activates_default(true);
        if let Some(v) = vm {
            name.set_text(&v.name);
            name.set_editable(false);
        }
        row(&basic, 1, "Name", &name);
        let image = gtk::Box::new(Orientation::Horizontal, 6);
        let filename = muted("");
        filename.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        filename.set_max_width_chars(24);
        image.pack_start(&filename, true, true, 0);
        row(
            &basic,
            2,
            if vm.is_some() { "CD image" } else { "Image" },
            &image,
        );
        let system = ComboBoxText::new();
        for p in guest_os::PRESETS {
            system.append(Some(p.name), p.name);
        }
        system.set_active_id(Some(vm.map_or("DOS", |v| guest_os::by_name(&v.os).name)));
        row(&basic, 3, "System", &system);
        let memory = ComboBoxText::new();
        let ram = vm.map_or(32, |v| v.memory);
        let mut choices = guest_os::MEMORY_CHOICES.to_vec();
        if !choices.contains(&ram) {
            choices.push(ram);
            choices.sort_unstable();
        }
        for m in choices {
            memory.append(Some(&m.to_string()), &format!("{m} MiB"));
        }
        memory.set_active_id(Some(&ram.to_string()));
        row(&basic, 4, "Memory", &memory);
        let capacity = gtk::SpinButton::with_range(1., 131072., 1.);
        capacity.set_numeric(true);
        capacity.set_value(vm.map_or(512, |v| v.disk_mib) as f64);
        row(&basic, 5, "Disk (MiB)", &capacity);
        let engine = ComboBoxText::new();
        for id in ["auto", "jit", "interpreter"] {
            engine.append(Some(id), engine_name(id));
        }
        engine.set_active_id(Some(vm.map_or("auto", |v| v.engine.as_str())));
        row(&basic, 6, "CPU engine", &engine);
        let hint = muted("");
        hint.set_line_wrap(true);
        hint.set_max_width_chars(52);
        basic.attach(&hint, 0, 7, 2, 1);
        let boot = combo(
            &[("disk", "Hard disk"), ("cdrom", "CD")],
            vm.map_or("disk", |v| v.boot_order.as_str()),
        );
        row(&devices, 0, "Boot first", &boot);
        let network = gtk::CheckButton::with_label("User-mode network (NAT)");
        network.set_active(vm.is_none_or(|v| v.network));
        let sharing = page(&book, "Shared Folders");
        let shared = gtk::CheckButton::with_label("Map shared folders as Z:");
        shared.set_active(vm.is_none_or(|v| v.shared_folder));
        shared.set_sensitive(network.is_active());
        network.connect_toggled(
            glib::clone!(@weak shared => move |b| shared.set_sensitive(b.is_active())),
        );
        devices.attach(&network, 0, 1, 2, 1);
        sharing.attach(&shared, 0, 0, 1, 1);
        let folders = Rc::new(RefCell::new(
            vm.map(|v| v.shared_folders.clone()).unwrap_or_default(),
        ));
        let list = gtk::Box::new(Orientation::Vertical, 12);
        list.set_border_width(8);
        list_folders(dialog, &list, &folders);
        let add = action(
            "Add Folder…",
            glib::clone!(@weak dialog, @weak list, @strong folders => move || {
                if let Some(path) = choose_folder(&dialog) {
                    folders.borrow_mut().push(SharedFolder::new(path));
                    list_folders(&dialog, &list, &folders);
                }
            }),
        );
        sharing.attach(&add, 1, 0, 1, 1);
        let scroll = super::scroll(&list);
        scroll.set_vexpand(true);
        scroll.set_hexpand(true);
        scroll.set_min_content_height(155);
        scroll.set_shadow_type(gtk::ShadowType::In);
        sharing.attach(&scroll, 0, 1, 2, 1);
        let help = muted(
            "Enable networking and install r86 Tools in Windows to map \\\\10.0.2.4\\Share. Writable folders allow Windows to change and delete host files.",
        );
        help.set_line_wrap(true);
        help.set_max_width_chars(52);
        sharing.attach(&help, 0, 2, 2, 1);
        let volume = gtk::Scale::with_range(Orientation::Horizontal, 0., 100., 1.);
        volume.set_value(vm.map_or(100, |v| v.volume) as f64);
        volume.set_digits(0);
        row(&devices, 3, "Volume", &volume);
        let notes = gtk::TextView::new();
        notes.set_wrap_mode(gtk::WrapMode::WordChar);
        let buffer = notes.buffer().unwrap();
        if let Some(v) = vm {
            buffer.set_text(&v.notes);
        }
        let scroll = super::scroll(&notes);
        scroll.set_min_content_height(125);
        scroll.set_shadow_type(gtk::ShadowType::In);
        row(&devices, 4, "Notes", &scroll);
        let form = Rc::new(Self {
            source,
            media: RefCell::new(vm.and_then(|v| v.iso.clone())),
            name,
            suggestion: RefCell::default(),
            system,
            memory,
            capacity,
            engine,
            boot,
            volume,
            network,
            shared,
            folders,
            notes: buffer,
            hint,
        });
        let browse = action(
            "Choose…",
            glib::clone!(@weak form, @weak dialog, @weak filename => move || {
                let disk = form.source_id() == "disk";
                if let Some(path) = choose(&dialog, disk) {
                    if form.name.is_editable() {
                        let preset = if disk { guest_os::detect_disk(&path).ok().flatten() }
                            else { guest_os::detect_iso(&path).ok().flatten() };
                        form.system.set_active_id(Some(preset.map_or("Other", |p| p.name)));
                    }
                    form.media.replace(Some(path));
                    form.media_label(&filename);
                }
            }),
        );
        image.add(&browse);
        if vm.is_some() {
            image.add(&action(
                "Eject",
                glib::clone!(@weak form, @weak filename => move || {
                    form.media.replace(None);
                    form.media_label(&filename);
                }),
            ));
            form.capacity.set_sensitive(false);
            form.hint.set_text("Disk capacity is fixed after creation.");
            form.media_label(&filename);
        } else {
            let root = lib.root.clone();
            form.system
                .connect_changed(glib::clone!(@weak form => move |_| form.defaults(&root)));
            let root = lib.root.clone();
            form.source.connect_changed(
                glib::clone!(@weak form, @weak filename, @weak image => move |_| {
                    form.media.replace(None);
                    form.media_label(&filename);
                    let source = form.source_id();
                    image.set_sensitive(matches!(source.as_str(), "cd" | "disk"));
                    form.system.set_sensitive(source != "dos");
                    form.capacity.set_sensitive(source != "disk");
                    form.system.set_active_id(Some(if source == "dos" { "DOS" } else { "Other" }));
                    form.defaults(&root);
                }),
            );
            form.source.emit_by_name::<()>("changed", &[]);
        }
        form
    }

    fn source_id(&self) -> glib::GString {
        self.source.active_id().unwrap()
    }

    fn media_label(&self, field: &gtk::Label) {
        let path = self.media.borrow();
        let text = path
            .as_deref()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy();
        field.set_text(if text.is_empty() { "Empty" } else { &text });
        field.set_tooltip_text(path.as_deref().and_then(Path::to_str));
    }

    fn defaults(&self, root: &Path) {
        let preset = guest_os::by_name(&self.system.active_id().unwrap());
        let source = self.source_id();
        let suggested = vm_store::suggested_name(
            root,
            if source == "dos" {
                "FreeDOS"
            } else {
                preset.name
            },
        );
        if self.name.text().is_empty() || self.name.text().as_str() == *self.suggestion.borrow() {
            self.name.set_text(&suggested);
        }
        self.suggestion.replace(suggested);
        let memory = if source == "dos" {
            32
        } else {
            preset.memory_mib
        };
        self.memory.set_active_id(Some(&memory.to_string()));
        self.capacity.set_value(preset.disk_mib as f64);
        self.hint.set_text(match source.as_str() {
            "dos" => "FreeDOS will be installed on a new virtual disk.",
            "disk" => "The guest will write directly to the selected image. The image stays in its current location.",
            "cd" if guest_os::dos_setup(preset).is_some() =>
                "r86 installs FreeDOS on the new disk and runs Windows Setup from the CD.",
            "cd" => "The blank disk grows as needed. The first boot starts from the CD.",
            _ => "The blank disk grows as needed. You can attach a CD later.",
        });
    }

    fn read(&self, lib: &Library, original: Option<&Vm>) -> Result<Vm, String> {
        let source = self.source_id();
        let name = self.name.text().trim().to_string();
        let preset = guest_os::by_name(&self.system.active_id().unwrap());
        let mut vm = original
            .cloned()
            .unwrap_or_else(|| Vm::new(&lib.root, name, preset));
        vm.os = preset.name.into();
        vm.memory = self.memory.active_id().unwrap().parse().unwrap();
        vm.engine = self.engine.active_id().unwrap().into();
        vm.boot_order = self.boot.active_id().unwrap().into();
        vm.volume = self.volume.value() as u8;
        vm.network = self.network.is_active();
        vm.shared_folder = self.shared.is_active();
        vm.shared_folders = self.folders.borrow().clone();
        if vm.shared_folder
            && original.is_none_or(|v| !v.shared_folder || v.shared_folders != vm.shared_folders)
        {
            r86::network::Share::folders(&vm.shared_folders)?;
        }
        vm.notes = self
            .notes
            .text(&self.notes.start_iter(), &self.notes.end_iter(), false)
            .unwrap_or_default()
            .into();
        if original.is_none() {
            self.capacity.update();
            vm.disk_mib = self.capacity.value_as_int() as u64;
            if matches!(source.as_str(), "disk" | "cd") && self.media.borrow().is_none() {
                return Err("Choose an image before creating the machine.".into());
            }
            if source == "disk" {
                vm.disk = self.media.borrow().clone().unwrap();
                vm.disk_mib = r86::disk::Disk::open(&vm.disk, false)
                    .map_err(|e| e.to_string())?
                    .sectors()
                    .div_ceil(2048);
            }
        }
        if source == "cd" {
            vm.iso = self.media.borrow().clone();
            if vm.iso.is_some() {
                vm.cdrom = true;
            }
        }
        vm.validate()?;
        Ok(vm)
    }
}

fn create(vm: &Vm, source: &str, share: &Path) -> Result<(), String> {
    let setup = match source {
        "disk" => return vm.create_existing(),
        "dos" => Some("freedos"),
        "cd" => guest_os::dos_setup(guest_os::by_name(&vm.os)),
        _ => None,
    };
    if let Some(setup) = setup {
        vm.create_with(|v| r86::dos_disk::create(&v.disk, v.disk_mib, setup, share, |_, _| {}))
    } else {
        vm.create_blank()
    }
}

pub(super) fn show(lib: &Rc<Library>, vm: Option<Vm>) {
    let lib = lib.clone();
    glib::MainContext::default().spawn_local(async move {
        let editing = vm.is_some();
        let d = gtk::Dialog::with_buttons(
            Some(if editing {
                "Edit Machine"
            } else {
                "New Machine"
            }),
            Some(&lib.window),
            gtk::DialogFlags::MODAL,
            &[("Cancel", ResponseType::Cancel)],
        );
        if !editing {
            d.add_button("Create", ResponseType::Apply);
        }
        let ok = d.add_button(
            if editing { "Save" } else { "Create and Start" },
            ResponseType::Accept,
        );
        ok.style_context().add_class("suggested-action");
        d.set_default_response(ResponseType::Accept);
        d.set_default_size(510, -1);
        let form = Form::new(&lib, &d, vm.as_ref());
        d.show_all();
        loop {
            let response = d.run_future().await;
            if !matches!(response, ResponseType::Apply | ResponseType::Accept) {
                break;
            }
            let machine = match form.read(&lib, vm.as_ref()) {
                Ok(m) => m,
                Err(e) => {
                    error(&d, &e);
                    continue;
                }
            };
            let result = if editing {
                machine.save()
            } else {
                let new = machine.clone();
                let source = form.source_id().to_string();
                let share = lib.share.clone();
                d.set_deletable(false);
                d.set_sensitive(false);
                form.hint.set_text("Preparing the virtual disk…");
                let result = gio::spawn_blocking(move || create(&new, &source, &share))
                    .await
                    .unwrap_or_else(|_| Err("The disk creation task stopped unexpectedly.".into()));
                d.set_sensitive(true);
                d.set_deletable(true);
                result
            };
            if let Err(e) = result {
                form.hint.set_text(&e);
                error(&d, &e);
                continue;
            }
            d.close();
            lib.refresh(Some(&machine.directory));
            if !editing && response == ResponseType::Accept {
                lib.start(machine);
            }
            return;
        }
        d.close();
    });
}
