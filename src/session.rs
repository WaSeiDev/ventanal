//! Las pestañas de la última vez (~/.config/ventanal/session): la primera línea dice cuál estaba
//! activa y las demás son una URI por pestaña. La opción de recuperarlas está activada mientras
//! exista el archivo.

use crate::{home, ops, settings};
use gtk::{gio, glib, prelude::*};
use std::path::{Path, PathBuf};

fn file() -> PathBuf {
    glib::user_config_dir().join("ventanal/session")
}

pub fn enabled() -> bool {
    file().exists()
}

/// Apunta las pestañas abiertas. Activa la opción si no lo estaba.
pub fn save(tabs: &[PathBuf], active: usize) {
    if let Err(e) = settings::write(&file(), &format(tabs, active)) {
        eprintln!("No se pudieron guardar las pestañas: {e}");
    }
}

pub fn disable() {
    if let Err(e) = std::fs::remove_file(file())
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("No se pudieron olvidar las pestañas: {e}");
    }
}

/// Las pestañas que aún se pueden abrir y la que estaba activa. `None` si la opción no está puesta
/// o no queda ninguna.
pub fn load() -> Option<(Vec<PathBuf>, usize)> {
    let openable = |path: &Path| home::is_page(path) || path == ops::trash_files_dir() || path.is_dir();
    parse(&std::fs::read_to_string(file()).ok()?, openable)
}

fn format(tabs: &[PathBuf], active: usize) -> String {
    let uris: String = tabs.iter().map(|p| format!("{}\n", gio::File::for_path(p).uri())).collect();
    format!("{active}\n{uris}")
}

/// Si la activa ya no se puede abrir, queda en su lugar la anterior.
fn parse(text: &str, openable: impl Fn(&Path) -> bool) -> Option<(Vec<PathBuf>, usize)> {
    let mut lines = text.lines();
    let wanted: usize = lines.next()?.parse().ok()?;
    let mut tabs = Vec::new();
    let mut active = 0;
    for (i, uri) in lines.enumerate() {
        if let Some(path) = gio::File::for_uri(uri).path().filter(|p| openable(p)) {
            if i <= wanted {
                active = tabs.len();
            }
            tabs.push(path);
        }
    }
    (!tabs.is_empty()).then_some((tabs, active))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_folders_are_skipped() {
        let tabs = ["/a b", "/falta", "/c\nd", "/dev/null/inicio"].map(PathBuf::from);
        let there = |p: &Path| p != Path::new("/falta");
        for (saved, expected) in [(0, 0), (1, 0), (2, 1), (3, 2), (9, 2)] {
            let (found, active) = parse(&format(&tabs, saved), there).unwrap();
            assert_eq!(found.len(), 3);
            assert_eq!(active, expected, "{saved}");
        }
        assert_eq!(parse(&format(&tabs, 0), |_| false), None);
        assert_eq!(parse("", there), None);
    }
}
