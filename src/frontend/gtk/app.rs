//! GTK owns windows and input. Each machine runs on the same runner as macOS and Windows.
#[path = "../disk_files.rs"]
mod disk_files;
#[path = "../evdev.rs"]
mod evdev;
#[path = "../guest_os.rs"]
#[allow(dead_code)]
mod guest_os;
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
#[cfg(feature = "apple")]
#[path = "../web_host.rs"]
mod web_host;
#[path = "../ws.rs"]
#[allow(dead_code)]
mod ws;
#[path = "../ws_frontend.rs"]
#[allow(dead_code)]
mod ws_frontend;

#[path = "editor.rs"]
mod editor;
#[path = "screen.rs"]
mod screen;
#[path = "session.rs"]
mod session;
#[path = "settings.rs"]
mod settings;

use gtk::prelude::*;
use gtk::{Align, Orientation::*, ResponseType, gdk, gio, glib};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use self::runner::State;
use self::session::Session;
use self::vm_store::Vm;

pub fn run() -> Result<(), String> {
    let mut home = None;
    let mut share = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--data") => home = Some(PathBuf::from(args.next().ok_or("Missing --data path")?)),
            Some("--share") => {
                share = Some(PathBuf::from(args.next().ok_or("Missing --share path")?))
            }
            Some("--no-jit") => {} // Applied by Running::start.
            Some("--version") => {
                println!("r86 {}", env!("R86_VERSION"));
                return Ok(());
            }
            Some("--help" | "-h") => {
                println!("r86-gtk [--data DIR] [--share DIR] [--no-jit] [--version]");
                return Ok(());
            }
            _ => return Err(format!("Unknown option {}", arg.to_string_lossy())),
        }
    }
    glib::set_application_name("r86");
    gtk::init().map_err(|_| "Cannot open a GTK display. Start r86 in a graphical session.")?;
    let home = home.unwrap_or_else(|| glib::home_dir().join("r86"));
    let home = std::path::absolute(home).map_err(|e| e.to_string())?;
    let share = match share {
        Some(dir) => std::path::absolute(dir).map_err(|e| e.to_string())?,
        None => vm_store::firmware_dir()?,
    };
    let _ = gtk::Window::set_default_icon_from_file(share.join("r86.png"));
    let root = home.join("VMs");
    std::fs::create_dir_all(&root).map_err(|e| format!("Cannot create {}: {e}", root.display()))?;
    let library = Library::new(root, share, home.join("logs"));
    library.window.show_all();
    library.refresh(None);
    gtk::main();
    Ok(())
}

fn label(s: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(s));
    l.set_xalign(0.0);
    l
}

fn muted(s: &str) -> gtk::Label {
    let l = label(s);
    l.style_context().add_class("dim-label");
    l
}

fn title(s: &str) -> gtk::Label {
    let l = label("");
    l.set_markup(&format!(
        "<span size=\"x-large\" weight=\"bold\">{}</span>",
        glib::markup_escape_text(s)
    ));
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l
}

fn action(text: &str, callback: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.connect_clicked(move |_| callback());
    b
}

fn error(parent: &impl IsA<gtk::Window>, message: &str) {
    let d = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL,
        gtk::MessageType::Error,
        gtk::ButtonsType::Close,
        message,
    );
    d.run();
    d.close();
}

fn confirm(parent: &gtk::Window, question: &str, detail: &str, action: &str) -> bool {
    let d = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL,
        gtk::MessageType::Warning,
        gtk::ButtonsType::Cancel,
        question,
    );
    d.set_secondary_text(Some(detail));
    d.add_button(action, ResponseType::Accept)
        .style_context()
        .add_class("destructive-action");
    let ok = d.run() == ResponseType::Accept;
    d.close();
    ok
}

fn open_uri(parent: &gtk::Window, uri: &str) {
    if let Err(e) = gio::AppInfo::launch_default_for_uri(uri, gio::AppLaunchContext::NONE) {
        error(parent, &e.to_string());
    }
}

fn scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.add(child);
    scroller
}

struct Library {
    window: gtk::Window,
    root: PathBuf,
    share: PathBuf,
    logs: PathBuf,
    sidebar: gtk::ScrolledWindow,
    preferences: glib::KeyFile,
    list: gtk::ListBox,
    detail: gtk::Box,
    machines: RefCell<Vec<Vm>>,
    sessions: RefCell<HashMap<PathBuf, Rc<Session>>>,
}

impl Library {
    fn new(root: PathBuf, share: PathBuf, logs: PathBuf) -> Rc<Self> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("r86");
        window.set_default_size(820, 520);
        window.set_position(gtk::WindowPosition::Center);
        let header = gtk::HeaderBar::new();
        header.set_title(Some("r86"));
        header.set_show_close_button(true);
        window.set_titlebar(Some(&header));
        let list = gtk::ListBox::new();
        list.set_activate_on_single_click(false);
        list.set_selection_mode(gtk::SelectionMode::Browse);
        list.style_context().add_class("sidebar");
        let detail = gtk::Box::new(Vertical, 16);
        detail.set_border_width(30);
        let split = gtk::Paned::new(Horizontal);
        let sidebar = scroll(&list);
        split.pack1(&sidebar, false, false);
        split.pack2(&scroll(&detail), true, false);
        split.set_position(240);
        window.add(&split);
        let lib = Rc::new(Self {
            window,
            sidebar,
            preferences: settings::load(&root),
            root,
            share,
            logs,
            list,
            detail,
            machines: RefCell::default(),
            sessions: RefCell::default(),
        });
        let new = action(
            "New Machine",
            glib::clone!(@weak lib => move || editor::show(&lib, None)),
        );
        new.set_image(Some(&gtk::Image::from_icon_name(
            Some("list-add-symbolic"),
            gtk::IconSize::Button,
        )));
        new.set_always_show_image(true);
        new.set_tooltip_text(Some("Create a virtual machine (Ctrl+N)"));
        header.pack_start(&new);
        let about = gtk::Button::from_icon_name(Some("help-about-symbolic"), gtk::IconSize::Button);
        about.set_tooltip_text(Some("About r86"));
        about.connect_clicked(glib::clone!(@weak lib => move |_| {
            let dialog = gtk::AboutDialog::new();
            dialog.set_transient_for(Some(&lib.window));
            dialog.set_program_name("r86");
            dialog.set_version(Some(env!("R86_VERSION")));
            dialog.set_comments(Some("x86 PC emulator"));
            dialog.set_website(Some("https://github.com/tcchen2026/r86"));
            dialog.set_license_type(gtk::License::Apache20);
            dialog.run();
            dialog.close();
        }));
        header.pack_end(&about);
        let settings =
            gtk::Button::from_icon_name(Some("preferences-system-symbolic"), gtk::IconSize::Button);
        settings.set_tooltip_text(Some("Settings"));
        settings.connect_clicked(glib::clone!(@weak lib => move |_| lib.settings(&lib.window)));
        header.pack_end(&settings);
        lib.list
            .connect_row_selected(glib::clone!(@weak lib => move |_, _| lib.details()));
        lib.list
            .connect_row_activated(glib::clone!(@weak lib => move |_, row| {
                if let Some(vm) = lib.machine(row.index()) { lib.start(vm); }
            }));
        lib.window.connect_key_press_event(glib::clone!(@weak lib => @default-return glib::Propagation::Proceed, move |_, event| {
            if event.state().contains(gdk::ModifierType::CONTROL_MASK) {
                match event.keyval() {
                    gdk::keys::constants::n => editor::show(&lib, None),
                    gdk::keys::constants::r => if let Some(vm) = lib.selection() { lib.start(vm); },
                    gdk::keys::constants::i => if let Some(vm) = lib.selection() {
                        if !lib.sessions.borrow().contains_key(&vm.directory) { editor::show(&lib, Some(vm)); }
                    },
                    _ => return glib::Propagation::Proceed,
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        lib.window.connect_delete_event(glib::clone!(@weak lib => @default-return glib::Propagation::Proceed, move |_, _| {
            if !lib.sessions.borrow().is_empty() && !confirm(&lib.window, "Turn off all running machines?",
                "Unsaved work in each guest will be lost.", "Turn Off and Quit") {
                return glib::Propagation::Stop;
            }
            let sessions = lib.sessions.take();
            for (_, session) in sessions { session.stop(); }
            gtk::main_quit();
            glib::Propagation::Proceed
        }));
        lib
    }

    fn machine(&self, index: i32) -> Option<Vm> {
        self.machines.borrow().get(index as usize).cloned()
    }

    fn selection(&self) -> Option<Vm> {
        self.machine(self.list.selected_row()?.index())
    }

    fn live(&self, vm: &Vm) -> Option<Rc<Session>> {
        self.sessions.borrow().get(&vm.directory).cloned()
    }

    fn refresh(self: &Rc<Self>, select: Option<&Path>) {
        let previous = self.selection();
        let selected = select.or_else(|| previous.as_ref().map(|v| v.directory.as_path()));
        for row in self.list.children() {
            self.list.remove(&row);
        }
        let mut machines = Vec::new();
        let mut problems = Vec::new();
        for result in vm_store::list(&self.root) {
            match result {
                Ok(vm) => machines.push(vm),
                Err(e) => problems.push(e),
            }
        }
        let index = machines
            .iter()
            .position(|v| Some(v.directory.as_path()) == selected)
            .unwrap_or(0);
        for vm in &machines {
            let row = gtk::Box::new(Horizontal, 12);
            row.set_border_width(14);
            let state = self.live(vm).map(|s| s.state());
            let (icon, subtitle) = match state {
                Some(State::ManagedOff) => ("network-server-symbolic", "Off · Remote Management"),
                Some(State::Paused) => ("media-playback-pause-symbolic", "Paused"),
                Some(_) => ("media-playback-start-symbolic", "Running"),
                None => ("computer-symbolic", vm.os.as_str()),
            };
            row.pack_start(
                &gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Dnd),
                false,
                false,
                0,
            );
            let info = gtk::Box::new(Vertical, 3);
            let name = label(&vm.name);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            info.add(&name);
            info.add(&muted(subtitle));
            row.pack_start(&info, true, true, 0);
            self.list.add(&row);
        }
        self.sidebar
            .set_visible(!machines.is_empty() || !problems.is_empty());
        for problem in problems {
            let row = gtk::ListBoxRow::new();
            row.set_selectable(false);
            row.set_activatable(false);
            let issue = muted(&problem);
            issue.set_line_wrap(true);
            issue.set_max_width_chars(23);
            issue.set_margin_start(12);
            row.add(&issue);
            self.list.add(&row);
        }
        let empty = machines.is_empty();
        self.machines.replace(machines);
        self.list.show_all();
        if empty {
            self.details();
        } else {
            self.list
                .select_row(self.list.row_at_index(index as i32).as_ref());
        }
    }

    fn details(self: &Rc<Self>) {
        let area = &self.detail;
        for widget in area.children() {
            area.remove(&widget);
        }
        let Some(vm) = self.selection() else {
            area.set_valign(Align::Center);
            let body = gtk::Box::new(Vertical, 14);
            body.set_halign(Align::Center);
            body.add(&gtk::Image::from_file(self.share.join("r86.png")));
            body.add(&title("Create your first machine"));
            body.add(&muted("Try FreeDOS, choose a CD, or use an existing disk."));
            let new = action(
                "New Machine…",
                glib::clone!(@weak self as lib => move || editor::show(&lib, None)),
            );
            new.style_context().add_class("suggested-action");
            new.set_halign(Align::Center);
            body.add(&new);
            area.add(&body);
            area.show_all();
            return;
        };
        area.set_valign(Align::Start);
        let live = self.live(&vm);
        area.add(&title(&vm.name));
        let actions = gtk::Box::new(Horizontal, 8);
        let start = action(
            if live.is_some() {
                "Show Window"
            } else {
                "Start"
            },
            glib::clone!(@weak self as lib => move || if let Some(vm) = lib.selection() { lib.start(vm); }),
        );
        start.style_context().add_class("suggested-action");
        actions.add(&start);
        if let Some(session) = live.as_ref() {
            actions.add(&action(
                session.run_label(),
                glib::clone!(@weak session => move || session.toggle_run()),
            ));
            actions.add(&action(
                if session.state() == State::ManagedOff {
                    "Stop Remote Management"
                } else {
                    "Shut Down…"
                },
                glib::clone!(@weak session => move || session.power()),
            ));
        } else {
            actions.add(&action(
                "Edit…",
                glib::clone!(@weak self as lib => move || editor::show(&lib, lib.selection())),
            ));
            actions.add(&action(
                "Delete…",
                glib::clone!(@weak self as lib => move || lib.delete()),
            ));
        }
        area.add(&actions);
        let grid = gtk::Grid::builder()
            .column_spacing(22)
            .row_spacing(12)
            .build();
        let disk = vm.disk.display().to_string();
        let cd = vm
            .iso
            .as_ref()
            .map_or("Empty".into(), |path| path.display().to_string());
        let rows = [
            ("System", vm.os.clone()),
            ("CPU engine", engine_name(&vm.engine).to_owned()),
            ("Memory", format!("{} MiB", vm.memory)),
            ("Disk size", format!("{} MiB", vm.disk_mib)),
            ("Disk", disk),
            ("CD image", cd),
            (
                "Boot first",
                if vm.boot_order == "cdrom" {
                    "CD"
                } else {
                    "Hard disk"
                }
                .into(),
            ),
            (
                "Network",
                if !vm.network {
                    "Off"
                } else if vm.shared_folder {
                    "NAT · Z: enabled"
                } else {
                    "NAT"
                }
                .into(),
            ),
            ("Sound", format!("{}%", vm.volume)),
            ("Notes", vm.notes.clone()),
        ];
        for (i, (key, value)) in rows.iter().enumerate() {
            if value.is_empty() {
                continue;
            }
            let text = label(value);
            text.set_selectable(true);
            text.set_line_wrap(true);
            text.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
            text.set_max_width_chars(45);
            grid.attach(&muted(key), 0, i as i32, 1, 1);
            grid.attach(&text, 1, i as i32, 1, 1);
        }
        area.add(&grid);
        let uri = gio::File::for_path(&vm.directory).uri();
        let open = action(
            "Open Folder",
            glib::clone!(@weak self as lib => move || open_uri(&lib.window, &uri)),
        );
        open.set_halign(Align::Start);
        area.add(&open);
        area.show_all();
    }

    fn start(self: &Rc<Self>, vm: Vm) {
        if let Some(session) = self.live(&vm) {
            session.window.present();
            return;
        }
        match Session::open(self, &vm.directory) {
            Ok(session) => {
                self.sessions
                    .borrow_mut()
                    .insert(vm.directory.clone(), session);
                self.refresh(Some(&vm.directory));
            }
            Err(e) => error(&self.window, &e),
        }
    }

    fn delete(self: &Rc<Self>) {
        let Some(vm) = self.selection() else { return };
        let detail = if vm.disk.starts_with(&vm.directory) {
            "This permanently removes its folder, including the virtual disk."
        } else {
            "This permanently removes its folder. The external disk image will be kept."
        };
        if confirm(
            &self.window,
            &format!("Delete “{}”?", vm.name),
            detail,
            "Delete",
        ) {
            if let Err(e) = vm.delete() {
                error(&self.window, &e);
            }
            self.refresh(None);
        }
    }
}

fn engine_name(engine: &str) -> &'static str {
    match engine {
        "jit" => "JIT",
        "interpreter" => "Interpreter",
        _ => "Auto",
    }
}
