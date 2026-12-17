//! One window per live machine. The library owns the sessions and callbacks borrow them weakly.
use super::runner::{Command, Running, State, lock};
use super::screen::{Scaling, Screen};
use super::{Library, Vm, confirm, editor, error, label, open_uri};
use gtk::prelude::*;
use gtk::{Orientation, ResponseType, glib};
use r86::audio_output::AudioQueue;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) struct Session {
    pub window: gtk::Window,
    pub screen: Screen,
    display: gtk::Stack,
    lib: Weak<Library>,
    directory: PathBuf,
    core: RefCell<Option<Running>>,
    state: Cell<State>,
    pause: gtk::MenuItem,
    header: gtk::HeaderBar,
    status: gtk::Label,
    remote: gtk::CheckMenuItem,
    console: gtk::MenuItem,
    url: RefCell<Option<String>>,
    notice: Cell<Option<Instant>>,
    fullscreen: Cell<bool>,
    audio: RefCell<Option<AudioQueue>>,
    samples: RefCell<Vec<i16>>,
    audio_failed: Cell<bool>,
}

fn menu_button(name: &str, menu: &gtk::Menu) -> gtk::MenuButton {
    let button = gtk::MenuButton::new();
    button.set_label(name);
    button.set_focus_on_click(false);
    menu.show_all();
    button.set_popup(Some(menu));
    button
}

fn item(menu: &gtk::Menu, name: &str, callback: impl Fn() + 'static) -> gtk::MenuItem {
    let row = gtk::MenuItem::with_label(name);
    row.connect_activate(move |_| callback());
    menu.append(&row);
    row
}

impl Session {
    pub fn open(lib: &Rc<Library>, directory: &Path) -> Result<Rc<Self>, String> {
        let vm = Vm::load(directory.to_path_buf())?;
        let core = Running::start(
            vm.clone(),
            lib.share.clone(),
            lib.logs.clone(),
            Some(r86::machine::RECOMMENDED_DESKTOP_MODE),
        )?;
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(&vm.name);
        window.set_default_size(800, 630);
        let header = gtk::HeaderBar::new();
        header.set_show_close_button(true);
        header.set_title(Some(&vm.name));
        window.set_titlebar(Some(&header));
        let body = gtk::Box::new(Orientation::Vertical, 0);
        window.add(&body);
        let screen = Screen::default();
        screen.area.set_size_request(320, 200);
        let display = gtk::Stack::new();
        display.add_named(&screen.area, "guest");
        let off = gtk::Label::new(Some(
            "Powered off\nMachine → Open Web Console to edit disk files",
        ));
        off.set_justify(gtk::Justification::Center);
        display.add_named(&off, "off");
        body.pack_start(&display, true, true, 0);
        let status = label("");
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.set_margin_start(12);
        status.set_margin_end(12);
        body.pack_end(&status, false, false, 6);
        let session = Rc::new(Self {
            window,
            screen,
            display,
            lib: Rc::downgrade(lib),
            directory: directory.into(),
            core: RefCell::new(Some(core)),
            state: Cell::new(State::Running),
            pause: gtk::MenuItem::with_label("Pause"),
            header,
            status,
            remote: gtk::CheckMenuItem::with_label("Remote Management"),
            console: gtk::MenuItem::with_label("Open Web Console"),
            url: RefCell::default(),
            notice: Cell::new(None),
            fullscreen: Cell::new(false),
            audio: RefCell::default(),
            samples: RefCell::default(),
            audio_failed: Cell::new(false),
        });
        session
            .screen
            .default_scale
            .set(Scaling::from_name(&vm.scale));
        session.screen.configure(&lib.preferences);
        session
            .header
            .pack_start(&menu_button("Power", &session.power_menu()));
        let machine = session.machine_menu(vm.volume, lib.share.join("r86_tools.iso"));
        session.header.pack_end(&menu_button("Machine", &machine));
        session.connect_screen();
        session.window.connect_delete_event(
            glib::clone!(@weak session => @default-return glib::Propagation::Proceed, move |_, _| {
                if session.core.borrow().is_none() { return glib::Propagation::Proceed; }
                session.power();
                glib::Propagation::Stop
            }),
        );
        session.window.show_all();
        session.screen.area.grab_focus();
        glib::timeout_add_local(
            Duration::from_millis(16),
            glib::clone!(@weak session => @default-return glib::ControlFlow::Break, move || session.poll()),
        );
        Ok(session)
    }

    fn power_menu(self: &Rc<Self>) -> gtk::Menu {
        let power = gtk::Menu::new();
        self.pause
            .connect_activate(glib::clone!(@weak self as s => move |_| s.toggle_run()));
        power.append(&self.pause);
        let restart = item(
            &power,
            "Restart…",
            glib::clone!(@weak self as s => move || {
                if confirm(&s.window, "Restart this machine?", "Unsaved work in the guest will be lost.", "Restart") {
                    s.send(Command::Reset);
                }
            }),
        );
        power.append(&gtk::SeparatorMenuItem::new());
        let shutdown = item(
            &power,
            "Shut Down…",
            glib::clone!(@weak self as s => move || s.power()),
        );
        let turn_off = item(
            &power,
            "Turn Off Now…",
            glib::clone!(@weak self as s => move || {
                if confirm(&s.window, "Turn off this machine now?", "Unsaved work in the guest will be lost.", "Turn Off Now") {
                    s.finish();
                }
            }),
        );
        power.connect_map(glib::clone!(@weak self as s => move |_| {
            for command in [&restart, &shutdown, &turn_off] {
                command.set_sensitive(s.state() != State::ManagedOff);
            }
        }));
        power
    }

    fn machine_menu(self: &Rc<Self>, volume: u8, tools: PathBuf) -> gtk::Menu {
        let machine = gtk::Menu::new();
        let ctrl_alt_del = item(
            &machine,
            "Send Ctrl+Alt+Del",
            glib::clone!(@weak self as s => move || s.send(Command::CtrlAltDel)),
        );
        machine.connect_map(glib::clone!(@weak self as s => move |_| {
            ctrl_alt_del.set_sensitive(s.state() == State::Running);
        }));

        machine.append(&gtk::SeparatorMenuItem::new());
        item(
            &machine,
            "Insert CD Image…",
            glib::clone!(@weak self as s => move || {
                if let Some(path) = editor::choose(&s.window, false) {
                    s.send(Command::Cd(Some(path)));
                }
            }),
        );
        item(
            &machine,
            "Eject CD",
            glib::clone!(@weak self as s => move || s.send(Command::Cd(None))),
        );
        let available = tools.is_file();
        item(
            &machine,
            "Install r86 Tools…",
            glib::clone!(@weak self as s => move || s.send(Command::Cd(Some(tools.clone())))),
        )
        .set_sensitive(available);

        machine.append(&gtk::SeparatorMenuItem::new());
        let sound = gtk::MenuItem::with_label("Sound");
        sound.set_submenu(Some(&self.sound_menu(volume)));
        machine.append(&sound);
        item(
            &machine,
            "Full Screen   Ctrl+F11",
            glib::clone!(@weak self as s => move || s.fullscreen()),
        );
        item(
            &machine,
            "Display and Input Settings…",
            glib::clone!(@weak self as s => move || {
                if let Some(lib) = s.lib.upgrade() { lib.settings(&s.window); }
            }),
        );

        machine.append(&gtk::SeparatorMenuItem::new());
        self.remote
            .connect_toggled(glib::clone!(@weak self as s => move |item| {
                if item.is_active() != s.url.borrow().is_some() {
                    s.send(Command::Remote(item.is_active()));
                }
            }));
        self.console.set_sensitive(false);
        self.console
            .connect_activate(glib::clone!(@weak self as s => move |_| {
                let url = s.url.borrow().clone();
                if let Some(uri) = url { open_uri(&s.window, &uri); }
            }));
        machine.append(&self.remote);
        machine.append(&self.console);
        machine
    }

    fn sound_menu(self: &Rc<Self>, volume: u8) -> gtk::Menu {
        let sound = gtk::Menu::new();
        let mute = gtk::RadioMenuItem::with_label("Mute");
        let mut levels = vec![100, 75, 50, 25, 0];
        if !levels.contains(&volume) {
            levels.push(volume);
            levels.sort_unstable_by(|a, b| b.cmp(a));
        }
        for level in levels {
            let button = if level == 0 {
                mute.clone()
            } else {
                gtk::RadioMenuItem::with_label_from_widget(&mute, Some(&format!("{level}%")))
            };
            if level == volume {
                button.set_active(true);
            }
            button.connect_toggled(glib::clone!(@weak self as s => move |b| {
                if b.is_active() {
                    s.audio_failed.set(false);
                    s.send(Command::Volume(level));
                }
            }));
            sound.append(&button);
        }
        sound.show_all();
        sound
    }

    pub fn state(&self) -> State {
        self.state.get()
    }

    pub(super) fn send(&self, cmd: Command) {
        if let Some(core) = self.core.borrow().as_ref() {
            core.send(cmd);
        }
    }

    pub fn run_label(&self) -> &'static str {
        match self.state() {
            State::ManagedOff => "Power On",
            State::Paused => "Continue",
            _ => "Pause",
        }
    }

    pub fn toggle_run(&self) {
        if self.state() == State::ManagedOff {
            self.send(Command::PowerOn);
            return;
        }
        self.send(Command::Pause(self.state() != State::Paused));
        self.screen.area.grab_focus();
    }

    pub fn power(&self) {
        if self.state() == State::ManagedOff {
            self.send(Command::Remote(false));
            return;
        }
        if self
            .lib
            .upgrade()
            .and_then(|l| l.preferences.boolean("Desktop", "Confirm").ok())
            == Some(false)
        {
            self.send(Command::Pause(false));
            self.send(Command::PowerButton);
            return;
        }
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL,
            gtk::MessageType::Question,
            gtk::ButtonsType::Cancel,
            "Shut down this machine?",
        );
        dialog.set_secondary_text(Some("Shut Down asks the guest to power off. Turning it off immediately can lose unsaved work."));
        dialog
            .add_button("Turn Off Now", ResponseType::Reject)
            .style_context()
            .add_class("destructive-action");
        dialog.add_button("Shut Down", ResponseType::Accept);
        let response = dialog.run();
        dialog.close();
        match response {
            ResponseType::Accept => {
                self.send(Command::Pause(false));
                self.send(Command::PowerButton);
            }
            ResponseType::Reject => self.finish(),
            _ => {}
        }
    }

    pub(super) fn fullscreen(&self) {
        let fullscreen = !self.fullscreen.get();
        self.fullscreen.set(fullscreen);
        if fullscreen {
            self.window.fullscreen()
        } else {
            self.window.unfullscreen()
        }
        self.status.set_visible(!fullscreen);
        self.screen.area.grab_focus();
    }

    pub fn stop(&self) {
        self.release_input();
        if let Some(mut core) = self.core.take() {
            core.stop();
        }
        self.window.close();
    }

    fn finish(&self) {
        if self.core.borrow().is_none() {
            return;
        }
        self.stop();
        if let Some(lib) = self.lib.upgrade() {
            lib.sessions.borrow_mut().remove(&self.directory);
            lib.refresh(None);
        }
    }

    pub(super) fn message(&self, text: &str) {
        self.status.set_text(text);
        self.status.set_tooltip_text(Some(text));
        self.notice
            .set(Some(Instant::now() + Duration::from_secs(5)));
    }

    fn poll(&self) -> glib::ControlFlow {
        let shared = match self.core.borrow().as_ref() {
            Some(running) => running.shared.clone(),
            None => return glib::ControlFlow::Break,
        };
        let (state, ips, message, log) = {
            let mut status = lock(&shared.status);
            if *self.url.borrow() != status.remote {
                self.url.replace(status.remote.clone());
            }
            (
                status.state,
                status.ips,
                status.messages.pop_front(),
                status.log.clone(),
            )
        };
        if matches!(state, State::Off | State::Failed) {
            let mut why = message
                .filter(|_| log.is_some() || state == State::Failed)
                .unwrap_or_default();
            if let Some(log) = log {
                why.push_str(&format!("\n\nReport saved to {}", log.display()));
            }
            self.finish();
            if !why.is_empty()
                && let Some(lib) = self.lib.upgrade()
            {
                error(&lib.window, &why);
            }
            return glib::ControlFlow::Break;
        }
        let previous_state = self.state.replace(state);
        if state != previous_state {
            self.pause.set_label(self.run_label());
            if state != State::Running {
                self.release_input();
            }
            if state == State::ManagedOff {
                self.audio.take();
                self.display.set_visible_child_name("off");
                self.header.set_subtitle(Some("Powered off"));
            } else if previous_state == State::ManagedOff {
                self.display.set_visible_child_name("guest");
                self.screen.area.grab_focus();
            }
            self.notice.set(None);
            if let Some(lib) = self.lib.upgrade() {
                lib.refresh(None);
            }
        }
        if let Some(ref message) = message {
            self.message(message);
            if let Some(lib) = self.lib.upgrade() {
                lib.refresh(None);
            }
        }
        let active = self.url.borrow().is_some();
        if self.console.is_sensitive() != active || message.is_some() {
            self.console.set_sensitive(active);
            self.remote.set_active(active);
        }

        let absolute = shared.pointer.load(Ordering::Relaxed);
        if self.screen.absolute.replace(absolute) != absolute {
            self.release_input();
        }
        self.screen.ips.set(ips);
        let before = self.screen.size.get();
        let update = self.screen.update(&lock(&shared.frame));
        if let Err(e) = update {
            self.message(&e);
        }
        let size = self.screen.size.get();
        if state != State::ManagedOff && (size != before || previous_state == State::ManagedOff) {
            self.header
                .set_subtitle(Some(&format!("{} × {}", size.0, size.1)));
        }
        if self.notice.get().is_none_or(|t| Instant::now() >= t) {
            let help = if state == State::ManagedOff {
                "Remote Management"
            } else if state == State::Paused {
                "Paused"
            } else if absolute {
                "Mouse integration active"
            } else if self.screen.captured.get() {
                "Press Ctrl+Alt to release the mouse"
            } else {
                "Click the screen to capture the mouse"
            };
            let text = if let Some(url) = self.url.borrow().as_ref() {
                format!("{help}    ·    {url}")
            } else {
                help.into()
            };
            if self.status.text().as_str() != text {
                self.status.set_text(&text);
                self.status.set_tooltip_text(Some(&text));
            }
        }
        let mut samples = self.samples.borrow_mut();
        samples.clear();
        {
            let mut audio = lock(&shared.audio);
            if self.audio_failed.get() {
                audio.clear();
            } else {
                samples.extend(audio.drain(..));
            }
        }
        if !samples.is_empty()
            && let Err(e) = self.play(&samples)
        {
            self.audio_failed.set(true);
            self.audio.take();
            self.message(&format!("Audio unavailable. {e}"));
        }
        glib::ControlFlow::Continue
    }

    fn play(&self, samples: &[i16]) -> Result<(), String> {
        let mut audio = self.audio.borrow_mut();
        if audio.is_none() {
            *audio = Some(AudioQueue::new()?);
        }
        audio.as_mut().unwrap().write(samples)
    }
}
