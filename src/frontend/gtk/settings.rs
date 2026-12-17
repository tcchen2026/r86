//! Desktop preferences live beside the library, outside portable vm.toml files.
use super::{Library, action, error, label, muted, open_uri};
use gtk::prelude::*;
use gtk::{Orientation, ResponseType, gio, glib};
use std::path::Path;

impl Library {
    pub fn settings(&self, parent: &gtk::Window) {
        let dialog = gtk::Dialog::with_buttons(
            Some("r86 Settings"),
            Some(parent),
            gtk::DialogFlags::MODAL,
            &[
                ("Cancel", ResponseType::Cancel),
                ("Save", ResponseType::Accept),
            ],
        );
        dialog.set_default_response(ResponseType::Accept);
        let area = gtk::Box::new(Orientation::Vertical, 12);
        area.set_border_width(22);
        dialog.content_area().add(&area);
        let toggle = |key, title, default| {
            let check = gtk::CheckButton::with_label(title);
            check.set_active(self.preferences.boolean("Desktop", key).unwrap_or(default));
            area.add(&check);
            check
        };
        let scale = gtk::ComboBoxText::new();
        for (id, title) in [
            ("vm", "Machine default"),
            ("aspect", "Keep aspect"),
            ("stretch", "Stretch"),
            ("integer", "Integer scale"),
        ] {
            scale.append(Some(id), title);
        }
        scale.set_active(Some(0));
        if let Ok(value) = self.preferences.string("Desktop", "Scale") {
            scale.set_active_id(Some(&value));
        }
        let display = gtk::Box::new(Orientation::Horizontal, 12);
        display.add(&label("Display scaling"));
        display.pack_end(&scale, true, true, 0);
        area.add(&display);
        let smooth = toggle("Smooth", "Smooth scaling", false);
        let speed = toggle("Speed", "Show speed on the guest screen", false);
        let send_super = toggle("Super", "Send Super to the guest as the Windows key", false);
        let ask = toggle("Confirm", "Ask before shutting down", true);
        area.add(&muted(
            "Click to capture the mouse. Press Ctrl+Alt to release it.",
        ));
        let uri = gio::File::for_path(&self.root).uri();
        area.add(&action(
            "Open Machines Folder",
            glib::clone!(@weak dialog => move || {
                open_uri(dialog.upcast_ref(), &uri);
            }),
        ));
        dialog.show_all();
        if dialog.run() == ResponseType::Accept {
            self.preferences
                .set_string("Desktop", "Scale", &scale.active_id().unwrap());
            for (key, button) in [
                ("Smooth", smooth),
                ("Speed", speed),
                ("Super", send_super),
                ("Confirm", ask),
            ] {
                self.preferences
                    .set_boolean("Desktop", key, button.is_active());
            }
            if let Err(e) = self.preferences.save_to_file(file(&self.root)) {
                error(&dialog, &e.to_string());
            }
            for session in self.sessions.borrow().values() {
                session.screen.configure(&self.preferences);
            }
        }
        dialog.close();
    }
}

fn file(root: &Path) -> std::path::PathBuf {
    root.with_file_name("gtk.ini")
}

pub(super) fn load(root: &Path) -> glib::KeyFile {
    let settings = glib::KeyFile::new();
    let path = file(root);
    if path.exists()
        && let Err(e) = settings.load_from_file(path, glib::KeyFileFlags::NONE)
    {
        eprintln!("r86: cannot load desktop settings: {e}");
    }
    settings
}
