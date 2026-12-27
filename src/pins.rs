//! Carpetas ancladas a Acceso rápido, comunes a todas las ventanas
//! (~/.config/ventanal/pinned: una URI por línea).

use gtk::{gio, glib, prelude::*};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

type Listener = Box<dyn Fn() -> bool>;

thread_local! {
    static PINS: RefCell<Option<Vec<PathBuf>>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
}

fn file() -> PathBuf {
    glib::user_config_dir().join("ventanal/pinned")
}

/// La primera vez, las carpetas habituales del usuario.
fn defaults() -> Vec<PathBuf> {
    use glib::UserDirectory as U;
    let home = glib::home_dir();
    [U::Desktop, U::Downloads, U::Documents, U::Pictures, U::Music, U::Videos]
        .into_iter()
        .filter_map(glib::user_special_dir)
        // Un directorio XDG sin configurar apunta al propio $HOME.
        .filter(|path| path.components().ne(home.components()) && path.is_dir())
        .collect()
}

fn parse(text: &str) -> Vec<PathBuf> {
    text.lines().filter(|l| !l.is_empty()).filter_map(|uri| gio::File::for_uri(uri).path()).collect()
}

fn format(pins: &[PathBuf]) -> String {
    pins.iter().map(|p| format!("{}\n", gio::File::for_path(p).uri())).collect()
}

pub fn all() -> Vec<PathBuf> {
    PINS.with_borrow_mut(|pins| {
        pins.get_or_insert_with(|| std::fs::read_to_string(file()).map_or_else(|_| defaults(), |t| parse(&t)))
            .clone()
    })
}

pub fn contains(path: &Path) -> bool {
    all().iter().any(|p| p == path)
}

/// Llama a `listener` con cada cambio, hasta que devuelva `false`.
pub fn on_change(listener: impl Fn() -> bool + 'static) {
    LISTENERS.with_borrow_mut(|l| l.push(Box::new(listener)));
}

fn set(pins: Vec<PathBuf>) {
    if pins == all() {
        return;
    }
    if let Err(e) = crate::settings::write(&file(), &format(&pins)) {
        eprintln!("No se pudieron guardar las carpetas ancladas: {e}");
    }
    PINS.set(Some(pins));
    let mut listeners = LISTENERS.take();
    listeners.retain(|l| l());
    // Delante de los que se hayan apuntado mientras tanto.
    LISTENERS.with_borrow_mut(|new| new.splice(0..0, listeners).for_each(drop));
}

pub fn pin(path: &Path) {
    if !contains(path) {
        let mut pins = all();
        pins.push(path.to_owned());
        set(pins);
    }
}

pub fn unpin(path: &Path) {
    set(all().into_iter().filter(|p| p != path).collect());
}

/// Una carpeta cambió de sitio: su ancla (y las de dentro) la siguen.
pub fn moved(from: &Path, to: &Path) {
    set(all().into_iter().map(|p| follow(p, from, to)).collect());
}

/// `pin` después de que `from` pasara a ser `to`.
pub fn follow(pin: PathBuf, from: &Path, to: &Path) -> PathBuf {
    match pin.strip_prefix(from) {
        Ok(rest) if rest.as_os_str().is_empty() => to.to_owned(),
        Ok(rest) => to.join(rest),
        Err(_) => pin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_names_survive_saving() {
        let pins = vec![PathBuf::from("/a b/ñ%20"), PathBuf::from("/con\nsalto"), PathBuf::from("/")];
        assert_eq!(parse(&format(&pins)), pins);
        assert!(parse("").is_empty());
    }

    #[test]
    fn pins_follow_moved_folders() {
        let go = |pin: &str| follow(pin.into(), Path::new("/a/b"), Path::new("/z"));
        assert_eq!(go("/a/b"), Path::new("/z"));
        assert_eq!(go("/a/b/c"), Path::new("/z/c"));
        assert_eq!(go("/a/bc"), Path::new("/a/bc"));
    }
}
