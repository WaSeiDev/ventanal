//! La página de Inicio: carpetas ancladas y archivos recientes.
//!
//! Los recientes salen de la lista común del escritorio (`recently-used.xbel`), donde los apuntan
//! casi todos los programas.

use crate::entry::{self, Entry};
use crate::ops;
use gtk::{gio, prelude::*};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_RECENT: usize = 50;

/// Dirección de la página. `/dev/null` no es una carpeta, así que nunca puede existir nada ahí:
/// una operación que la use por error falla sin tocar el disco.
pub fn page() -> PathBuf {
    "/dev/null/inicio".into()
}

pub fn is_page(path: &Path) -> bool {
    path == page()
}

fn enabled() -> bool {
    gtk::Settings::default().is_none_or(|s| s.is_gtk_recent_files_enabled())
}

/// Lo apuntado en la lista, de más a menos reciente. Aún sin mirar si existe.
pub fn candidates() -> Vec<(PathBuf, i64)> {
    if !enabled() {
        return Vec::new();
    }
    let mut found: Vec<(PathBuf, i64)> = gtk::RecentManager::default()
        .items()
        .iter()
        .filter(|info| !info.is_private_hint())
        .filter_map(|info| {
            let path = gio::File::for_uri(&info.uri()).path()?;
            Some((path, info.visited().to_unix().max(info.modified().to_unix())))
        })
        .collect();
    found.sort_by_key(|(_, used)| std::cmp::Reverse(*used));
    found
}

/// Los que siguen existiendo. Se llama desde un hilo de trabajo.
pub fn existing(candidates: Vec<(PathBuf, i64)>) -> Vec<Entry> {
    // El mismo archivo puede estar apuntado por dos caminos si hay enlaces por medio.
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|(path, _)| !ops::is_trashed(path))
        .filter_map(|(path, used)| {
            let mut entry = entry::read(&path).filter(|e| !e.is_dir)?;
            entry.used = Some(used);
            seen.insert(path.canonicalize().ok()?).then_some(entry)
        })
        .take(MAX_RECENT)
        .collect()
}

/// Apunta un archivo que se acaba de abrir; no todos los programas lo hacen por su cuenta.
pub fn opened(path: &Path) {
    if enabled() && !ops::is_trashed(path) {
        gtk::RecentManager::default().add_item(&gio::File::for_path(path).uri());
    }
}

/// Quita archivos de la lista. Los archivos no se tocan.
pub fn forget(paths: &[PathBuf]) {
    let manager = gtk::RecentManager::default();
    let targets: HashSet<PathBuf> = paths.iter().filter_map(|p| p.canonicalize().ok()).collect();
    for info in manager.items() {
        // Se compara la ruta: cada programa escribe las URI a su manera.
        let path = gio::File::for_uri(&info.uri()).path();
        if path.is_some_and(|p| paths.contains(&p) || p.canonicalize().is_ok_and(|p| targets.contains(&p))) {
            let _ = manager.remove_item(&info.uri());
        }
    }
}

/// Un archivo o una carpeta cambió de sitio: lo apuntado de ahí dentro sigue siendo reciente.
pub fn moved(from: &Path, to: &Path) {
    let manager = gtk::RecentManager::default();
    for info in manager.items() {
        let Some(path) = gio::File::for_uri(&info.uri()).path() else { continue };
        let new = crate::pins::follow(path.clone(), from, to);
        if new != path {
            let _ = manager.move_item(&info.uri(), Some(&gio::File::for_path(new).uri()));
        }
    }
}

/// Rótulo de una sección.
pub fn heading(icon: &str, text: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("home-heading");
    row.append(&gtk::Image::from_icon_name(icon));
    row.append(&gtk::Label::new(Some(text)));
    row
}

/// Una carpeta anclada: icono, nombre y dónde está.
pub fn tile(path: &Path) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let image = gtk::Image::from_gicon(&entry::folder_icon(path));
    image.set_pixel_size(40);
    content.append(&image);
    let text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
    let label = |text: &str| {
        gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .width_chars(16)
            .max_width_chars(16)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build()
    };
    text.append(&label(&entry::folder_title(path)));
    let place = label(&path.parent().map(entry::folder_title).unwrap_or_default());
    place.add_css_class("secondary");
    text.append(&place);
    content.append(&text);
    let button = gtk::Button::builder().child(&content).tooltip_text(path.to_string_lossy()).build();
    button.add_css_class("flat");
    button.add_css_class("tile");
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_can_be_created_on_the_page() {
        assert!(std::fs::create_dir_all(page()).is_err());
        assert!(std::fs::write(page().join("a"), "").is_err());
    }

    #[test]
    fn recent_files_skip_missing_folders_and_repeated() {
        let tmp = tempfile::tempdir().unwrap();
        let (real, link) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
        std::fs::write(&real, "x").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let list = vec![(tmp.path().join("no"), 9), (link.clone(), 8), (real, 7), (tmp.path().to_owned(), 6)];
        let found = existing(list);
        assert_eq!(found.len(), 1);
        assert_eq!((&found[0].path, found[0].used), (&link, Some(8)));
    }
}
