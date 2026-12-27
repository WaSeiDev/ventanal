//! Sugerencias de carpetas al escribir una ruta.

use crate::entry::visible_name;
use crate::search::fold;
use gtk::{gio, glib, pango, prelude::*};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const MAX: usize = 8;

/// Parte lo escrito en la carpeta donde mirar (con su «/») y el principio del nombre.
pub fn split(text: &str) -> (&str, &str) {
    text.split_at(text.rfind('/').map_or(0, |i| i + 1))
}

/// Carpetas de `dir` que empiezan por `prefix`, sin mayúsculas ni tildes. Las ocultas solo salen si
/// se piden o si el principio es un punto.
pub fn folders(dir: &Path, prefix: &str, hidden: bool) -> Vec<String> {
    let Ok(children) = std::fs::read_dir(dir) else { return Vec::new() };
    let wanted = fold(prefix);
    let hidden = hidden || prefix.starts_with('.');
    let mut found: Vec<String> = children
        .flatten()
        .filter_map(|child| {
            let name = child.file_name().into_string().ok()?;
            let matches = (hidden || !name.starts_with('.')) && fold(&name).starts_with(&wanted);
            (matches && child.path().is_dir()).then_some(name)
        })
        .collect();
    found.sort_by_cached_key(|name| glib::FilenameCollationKey::from(name.to_lowercase()));
    found.truncate(MAX);
    found
}

/// La lista que cuelga del campo de la ruta.
pub struct Suggestions {
    entry: gtk::Entry,
    popover: gtk::Popover,
    list: gtk::ListBox,
    /// Lo que habría escrito con cada sugerencia.
    rows: RefCell<Vec<String>>,
    generation: Cell<u64>,
    /// Mientras se rellena el campo desde el programa no se sugiere nada.
    quiet: Cell<bool>,
}

type Resolve = Box<dyn Fn(&str) -> PathBuf>;

impl Suggestions {
    /// `resolve` convierte la parte de carpeta en una ruta; `open` recibe la sugerencia pulsada.
    pub fn attach(
        entry: &gtk::Entry,
        resolve: impl Fn(&str) -> PathBuf + 'static,
        hidden: impl Fn() -> bool + 'static,
        open: impl Fn(&str) + 'static,
    ) -> Rc<Self> {
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).build();
        let popover = gtk::Popover::builder()
            .child(&list)
            .autohide(false)
            .has_arrow(false)
            .can_focus(false)
            .halign(gtk::Align::Start)
            .position(gtk::PositionType::Bottom)
            .build();
        popover.add_css_class("w11-menu");
        popover.set_parent(entry);
        let orphan = popover.clone();
        entry.connect_destroy(move |_| orphan.unparent());
        let this = Rc::new(Self {
            entry: entry.clone(),
            popover,
            list,
            rows: RefCell::default(),
            generation: Cell::new(0),
            quiet: Cell::new(false),
        });

        let weak = Rc::downgrade(&this);
        let resolve: Rc<Resolve> = Rc::new(Box::new(resolve));
        entry.connect_changed(move |entry| {
            let Some(this) = weak.upgrade() else { return };
            let generation = this.generation.get() + 1;
            this.generation.set(generation);
            if this.quiet.get() {
                return this.hide();
            }
            let text = entry.text().to_string();
            let (typed_dir, prefix) = split(&text);
            let (typed_dir, prefix) = (typed_dir.to_owned(), prefix.to_owned());
            let (dir, hidden) = (resolve(&typed_dir), hidden());
            let weak = Rc::downgrade(&this);
            glib::spawn_future_local(async move {
                let found = gio::spawn_blocking(move || folders(&dir, &prefix, hidden)).await;
                let Some(this) = weak.upgrade().filter(|t| t.generation.get() == generation) else { return };
                this.show(&typed_dir, found.unwrap_or_default());
            });
        });

        let weak = Rc::downgrade(&this);
        let open = Rc::new(open);
        let clicked = open.clone();
        this.list.connect_row_activated(move |_, row| {
            let Some(this) = weak.upgrade() else { return };
            let text = this.rows.borrow().get(row.index() as usize).cloned();
            if let Some(text) = text {
                this.hide();
                clicked(&text);
            }
        });

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&this);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(this) = weak.upgrade().filter(|t| t.popover.is_visible()) else {
                return glib::Propagation::Proceed;
            };
            let count = this.rows.borrow().len() as i32;
            let selected = this.list.selected_row().map(|r| r.index());
            let choose = |index: Option<i32>| index.and_then(|i| this.rows.borrow().get(i as usize).cloned());
            use gtk::gdk::Key;
            match key {
                Key::Down => this.select(selected.map_or(0, |i| (i + 1) % count)),
                Key::Up => this.select(selected.map_or(count - 1, |i| (i + count - 1) % count)),
                // Completa y sigue escribiendo dentro de esa carpeta.
                Key::Tab => {
                    let Some(text) = choose(selected.or(Some(0))) else { return glib::Propagation::Proceed };
                    this.entry.set_text(&format!("{text}/"));
                    this.entry.set_position(-1);
                }
                // Sin nada marcado, Intro abre lo escrito, como siempre.
                Key::Return | Key::KP_Enter => {
                    let Some(text) = choose(selected) else { return glib::Propagation::Proceed };
                    this.hide();
                    open(&text);
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        entry.add_controller(keys);
        this
    }

    /// Pone un texto en el campo sin sugerir nada todavía.
    pub fn set_text(&self, text: &str) {
        self.quiet.set(true);
        self.entry.set_text(text);
        self.quiet.set(false);
    }

    pub fn hide(&self) {
        self.popover.popdown();
    }

    fn select(&self, index: i32) {
        self.list.select_row(self.list.row_at_index(index).as_ref());
    }

    fn show(&self, typed_dir: &str, names: Vec<String>) {
        self.list.remove_all();
        let mut rows = Vec::new();
        for name in names {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            line.append(&gtk::Image::from_gicon(&gio::ThemedIcon::from_names(&["folder-yellow", "folder"])));
            let label = gtk::Label::builder()
                .label(visible_name(&name))
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::Middle)
                .max_width_chars(48)
                .build();
            line.append(&label);
            self.list.append(&gtk::ListBoxRow::builder().child(&line).focusable(false).build());
            rows.push(format!("{typed_dir}{name}"));
        }
        let any = !rows.is_empty();
        self.rows.replace(rows);
        if any && self.entry.focus_child().is_some() {
            self.popover.popup();
        } else {
            self.popover.popdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_only_matching_folders() {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["Música", "Muestras 10", "Muestras 2", ".mudanza", "Otra"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        std::fs::write(tmp.path().join("muy.txt"), "").unwrap();
        assert_eq!(folders(tmp.path(), "mu", false), ["Muestras 2", "Muestras 10", "Música"]);
        assert_eq!(folders(tmp.path(), "musi", false), ["Música"]);
        assert_eq!(folders(tmp.path(), ".mu", false), [".mudanza"]);
        assert_eq!(split("~/Doc"), ("~/", "Doc"));
        assert_eq!(split("Doc"), ("", "Doc"));
        assert_eq!(split("/"), ("/", ""));
    }
}
