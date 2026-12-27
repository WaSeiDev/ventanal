//! Lectura de carpetas y el objeto que las listas de GTK muestran por cada archivo.

use gtk::{gio, glib, prelude::*, subclass::prelude::*};
use crate::tr;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub hidden: bool,
    pub size: u64,
    pub modified: i64,
    /// Última vez que se abrió; solo en los recientes de Inicio.
    pub used: Option<i64>,
    pub content_type: String,
    pub kind: String,
}

impl Entry {
    /// La fecha que se muestra y por la que se ordena.
    pub fn when(&self) -> i64 {
        self.used.unwrap_or(self.modified)
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FileItem {
        pub entry: OnceCell<Entry>,
        pub key: OnceCell<glib::FilenameCollationKey>,
        pub folded: OnceCell<String>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileItem {
        const NAME: &'static str = "VentanalFileItem";
        type Type = super::FileItem;
    }

    impl ObjectImpl for FileItem {}
}

glib::wrapper! {
    pub struct FileItem(ObjectSubclass<imp::FileItem>);
}

impl FileItem {
    pub fn new(entry: Entry) -> Self {
        let item: Self = glib::Object::new();
        // Orden natural: "foto2" antes que "foto10".
        let _ = item.imp().key.set(glib::FilenameCollationKey::from(entry.name.to_lowercase()));
        let _ = item.imp().folded.set(crate::search::fold(&entry.name));
        let _ = item.imp().entry.set(entry);
        item
    }

    pub fn entry(&self) -> &Entry {
        self.imp().entry.get().expect("FileItem sin inicializar")
    }

    pub fn sort_key(&self) -> &glib::FilenameCollationKey {
        self.imp().key.get().expect("FileItem sin inicializar")
    }

    pub fn folded_name(&self) -> &str {
        self.imp().folded.get().expect("FileItem sin inicializar")
    }
}

const ATTRS: &str = "standard::name,standard::display-name,standard::type,standard::is-hidden,\
standard::size,standard::fast-content-type,time::modified";

/// Lee una carpeta entera. Se llama desde un hilo de trabajo.
pub fn scan(dir: &Path) -> Result<Vec<Entry>, String> {
    let children = gio::File::for_path(dir)
        .enumerate_children(ATTRS, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        .map_err(|e| e.message().to_string())?;
    let mut kinds: HashMap<String, String> = HashMap::new();
    let mut entries = Vec::new();
    for info in children {
        let info = info.map_err(|e| e.message().to_string())?;
        entries.push(from_info(&info, dir.join(info.name()), &mut kinds));
    }
    Ok(entries)
}

/// Un elemento suelto, o `None` si ya no existe.
pub fn read(path: &Path) -> Option<Entry> {
    let file = gio::File::for_path(path);
    let info = file.query_info(ATTRS, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE).ok()?;
    Some(from_info(&info, path.to_owned(), &mut HashMap::new()))
}

fn from_info(info: &gio::FileInfo, path: PathBuf, kinds: &mut HashMap<String, String>) -> Entry {
    let is_dir = info.file_type() == gio::FileType::Directory;
    let content_type = info
        .attribute_string("standard::fast-content-type")
        .map_or_else(|| "application/octet-stream".into(), |s| s.to_string());
    let kind = if is_dir {
        tr!("Carpeta de archivos").into()
    } else {
        kinds
            .entry(content_type.clone())
            .or_insert_with(|| gio::content_type_get_description(&content_type).into())
            .clone()
    };
    Entry {
        path,
        name: info.display_name().into(),
        is_dir,
        hidden: info.is_hidden(),
        size: if is_dir { 0 } else { info.size().max(0) as u64 },
        modified: info.attribute_uint64("time::modified") as i64,
        used: None,
        content_type,
        kind,
    }
}

/// Descripción del tipo de un elemento suelto.
pub fn kind_of(path: &Path) -> String {
    if path.is_dir() {
        return tr!("Carpeta de archivos").into();
    }
    let (content_type, _) = gio::content_type_guess(path.file_name(), None::<&[u8]>);
    gio::content_type_get_description(&content_type).into()
}

/// Reúne todas las papeleras. Las que no se pueden leer (o aún no existen) cuentan como vacías.
pub fn scan_trash() -> Vec<Entry> {
    crate::ops::all_trash_dirs().iter().filter_map(|dir| scan(dir).ok()).flatten().collect()
}

/// Carpetas amarillas si el tema las tiene (Papirus); si no, las normales del tema.
pub fn folder_icon(path: &Path) -> gio::Icon {
    use glib::UserDirectory as U;
    let special = [
        (U::Desktop, "desktop"),
        (U::Downloads, "download"),
        (U::Documents, "documents"),
        (U::Pictures, "pictures"),
        (U::Music, "music"),
        (U::Videos, "videos"),
    ];
    let home = glib::home_dir();
    let suffix = special
        .iter()
        .find(|(dir, _)| path != home && glib::user_special_dir(*dir).as_deref() == Some(path))
        .map(|(_, suffix)| *suffix);
    match suffix {
        Some(s) => gio::ThemedIcon::from_names(&[
            &format!("folder-yellow-{s}"),
            &format!("folder-{s}"),
            "folder-yellow",
            "folder",
        ]),
        None => gio::ThemedIcon::from_names(&["folder-yellow", "folder"]),
    }
    .upcast()
}

pub fn icon(entry: &Entry) -> gio::Icon {
    if entry.is_dir { folder_icon(&entry.path) } else { gio::content_type_get_icon(&entry.content_type) }
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1023.95 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let text = if value < 10.0 { format!("{value:.1}") } else { format!("{value:.0}") };
    format!("{} {}", text.replace('.', tr!(",")), UNITS[unit])
}

pub fn date(seconds: i64) -> String {
    glib::DateTime::from_unix_local(seconds)
        .and_then(|d| d.format(tr!("%d/%m/%Y %H:%M")))
        .map(Into::into)
        .unwrap_or_default()
}

/// Nombre para enseñar. Los caracteres que cambian el sentido de la escritura hacen que
/// «foto\u{202e}gpj.exe» se lea «fotoexe.jpg»; se muestran como «�», igual que los de control.
pub fn visible_name(name: &str) -> String {
    let tricky = |c: char| {
        c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    name.chars().map(|c| if tricky(c) { '�' } else { c }).collect()
}

/// Nombre visible de una carpeta para pestañas y barra de ruta.
pub fn folder_title(path: &Path) -> String {
    if crate::home::is_page(path) {
        tr!("Inicio").into()
    } else if path == glib::home_dir() {
        tr!("Carpeta personal").into()
    } else if path == crate::ops::trash_files_dir() {
        tr!("Papelera").into()
    } else if let Some(name) = path.file_name() {
        visible_name(&name.to_string_lossy())
    } else {
        tr!("Disco local (/)").into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deceptive_names() {
        assert_eq!(visible_name("foto\u{202e}gpj.exe"), "foto�gpj.exe");
        assert_eq!(visible_name("a\nb\u{2066}"), "a�b�");
        // Los normales, también en árabe o con emojis compuestos, no cambian.
        for name in ["Año nuevo.txt", "صورة.jpg", "👩‍👧.png", "日本.pdf"] {
            assert_eq!(visible_name(name), name);
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1536), "1,5 KB");
        assert_eq!(human_size(1024 * 1024), "1,0 MB");
        assert_eq!(human_size(5 << 30), "5,0 GB");
    }

    #[test]
    fn scan_reads_hidden_and_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("d")).unwrap();
        std::fs::write(tmp.path().join(".h"), "abc").unwrap();
        let mut found = scan(tmp.path()).unwrap();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        assert!(found[0].hidden && found[0].size == 3 && found[1].is_dir);
        assert!(scan(&tmp.path().join("nada")).is_err());
    }
}
