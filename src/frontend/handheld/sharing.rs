//! Edit the stopped VM's drive and directory list together.
use super::*;
use r86::network::{Share, SharedFolder};

#[derive(Clone, Copy)]
enum Row {
    Drive,
    Add,
    Save,
    Name(usize),
    Path(usize),
    Access(usize),
    Remove(usize),
}

pub(super) struct Folders {
    network: bool,
    enabled: bool,
    folders: Vec<SharedFolder>,
    rows: Vec<Row>,
    menu: Menu,
}

impl Folders {
    pub(super) fn new(vm: &Vm) -> Self {
        let mut view = Self {
            network: vm.network,
            enabled: vm.shared_folder,
            folders: vm.shared_folders.clone(),
            rows: Vec::new(),
            menu: Menu::new(Vec::new()),
        };
        view.rebuild();
        view
    }

    fn rebuild(&mut self) {
        let mut items = Vec::new();
        self.rows.clear();
        let mut row = |key, item| {
            self.rows.push(key);
            items.push(item);
        };
        row(
            Row::Drive,
            Item::new("Map Z:").detail(if self.enabled { "on" } else { "off" }),
        );
        row(Row::Add, Item::new("Add folder..."));
        row(Row::Save, Item::new("Save changes").color(GOOD));
        for (i, f) in self.folders.iter().enumerate() {
            row(
                Row::Name(i),
                Item::new(format!("Z:\\{}", f.name)).color(ACCENT_TEXT),
            );
            row(
                Row::Path(i),
                Item::new("Change folder").detail(ui::clip(&file_name(&f.path), 18)),
            );
            row(
                Row::Access(i),
                Item::new("Read only").detail(if f.read_only { "yes" } else { "no" }),
            );
            row(Row::Remove(i), Item::new("Remove from Z:").color(BAD));
        }
        self.menu = Menu::new(items).select(self.menu.selected);
    }
}

impl View for Folders {
    fn draw(&mut self, c: &mut Canvas, _ctx: &Ctx) {
        let note = if !self.network {
            "Network off"
        } else if self.enabled && self.folders.is_empty() {
            "README.TXT"
        } else {
            ""
        };
        list_screen(c, "Shared folders", note, &mut self.menu, LIST_HINT);
    }

    fn key(&mut self, key: UiKey, ctx: &Ctx) -> Nav {
        let key = list_key(key);
        if self.menu.key(key) {
            return Nav::Stay;
        }
        if key == UiKey::Back {
            return Nav::Pop(None);
        }
        if key != UiKey::Enter {
            return Nav::Stay;
        }
        match self.rows[self.menu.selected] {
            Row::Drive => self.enabled = !self.enabled,
            Row::Add | Row::Path(_) => {
                let start = match self.rows[self.menu.selected] {
                    Row::Path(i) => self.folders[i].path.parent(),
                    _ => ctx.library.parent(),
                };
                return Nav::Push(Box::new(Browser::new(
                    "Choose a folder",
                    start.unwrap_or(&ctx.library),
                    &[],
                    None,
                )));
            }
            Row::Name(i) => {
                return Nav::Push(Box::new(TextInput::new(
                    "Windows folder name",
                    &self.folders[i].name,
                )));
            }
            Row::Access(i) if self.folders[i].read_only => {
                return Nav::Push(Box::new(Confirm::new(
                    "Allow writes?",
                    format!(
                        "Windows can change and delete files in {}.",
                        self.folders[i].path.display()
                    ),
                    "Allow writes",
                )));
            }
            Row::Access(i) => self.folders[i].read_only = true,
            Row::Remove(i) => {
                self.folders.remove(i);
            }
            Row::Save => {
                let checked = if self.enabled {
                    Share::folders(&self.folders).map(drop)
                } else {
                    SharedFolder::validate(&self.folders)
                };
                if let Err(error) = checked {
                    return message("Shared folders", error);
                }
                return Nav::Pop(Some(Reply::Folders(
                    self.enabled,
                    std::mem::take(&mut self.folders),
                )));
            }
        }
        self.rebuild();
        Nav::Stay
    }

    fn reply(&mut self, reply: Option<Reply>, _ctx: &Ctx) -> Nav {
        match (self.rows[self.menu.selected], reply) {
            (Row::Add, Some(Reply::Path(path))) => {
                self.menu.selected = self.rows.len();
                self.folders.push(SharedFolder::new(path));
            }
            (Row::Path(i), Some(Reply::Path(path))) => self.folders[i].change_path(path),
            (Row::Name(i), Some(Reply::Text(name))) => self.folders[i].name = name,
            (Row::Access(i), Some(Reply::Yes)) => self.folders[i].read_only = false,
            _ => return Nav::Stay,
        }
        self.rebuild();
        Nav::Stay
    }
}
