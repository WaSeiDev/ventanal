//! Preferencias que se recuerdan entre sesiones (~/.config/ventanal/settings.ini).

use crate::pane::ViewMode;
use gtk::glib;
use std::path::{Path, PathBuf};

pub struct Settings {
    pub view: ViewMode,
    pub show_hidden: bool,
    pub preview: bool,
    pub preview_width: i32,
}

fn file() -> PathBuf {
    glib::user_config_dir().join("ventanal/settings.ini")
}

/// Escribe un archivo de configuración entero o no lo toca.
pub fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::create_dir_all(path.parent().expect("tiene carpeta"))?;
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

impl Settings {
    pub fn load() -> Self {
        let keys = glib::KeyFile::new();
        let _ = keys.load_from_file(file(), glib::KeyFileFlags::NONE);
        let view = keys.string("view", "mode").unwrap_or_default();
        Self {
            view: ViewMode::ALL.iter().find(|(_, _, id)| *id == view).map_or(ViewMode::Details, |v| v.0),
            show_hidden: keys.boolean("view", "hidden").unwrap_or(false),
            preview: keys.boolean("preview", "visible").unwrap_or(false),
            preview_width: keys.integer("preview", "width").unwrap_or(320).max(crate::preview::MIN_WIDTH),
        }
    }

    pub fn save(&self) {
        let keys = glib::KeyFile::new();
        let id = ViewMode::ALL.iter().find(|v| v.0 == self.view).map_or("details", |v| v.2);
        keys.set_string("view", "mode", id);
        keys.set_boolean("view", "hidden", self.show_hidden);
        keys.set_boolean("preview", "visible", self.preview);
        keys.set_integer("preview", "width", self.preview_width);
        let path = file();
        let result = std::fs::create_dir_all(path.parent().expect("tiene carpeta"))
            .map_err(|e| e.to_string())
            .and_then(|()| keys.save_to_file(&path).map_err(|e| e.to_string()));
        if let Err(e) = result {
            eprintln!("No se pudieron guardar las preferencias: {e}");
        }
    }
}
