//! Filtros de la búsqueda por tipo, fecha de modificación y tamaño.

use crate::archive;
use crate::entry::Entry;
use crate::mark;
use gtk::glib;

pub const KINDS: [&str; 7] = [
    mark!("Cualquier tipo"),
    mark!("Carpetas"),
    mark!("Imágenes"),
    mark!("Documentos"),
    mark!("Vídeos"),
    mark!("Música"),
    mark!("Archivos comprimidos"),
];

pub const DATES: [&str; 7] = [
    mark!("Cualquier fecha"),
    mark!("Hoy"),
    mark!("Ayer"),
    mark!("Esta semana"),
    mark!("Este mes"),
    mark!("Este año"),
    mark!("Antes de este año"),
];

pub const SIZES: [&str; 6] = [
    mark!("Cualquier tamaño"),
    mark!("Vacío"),
    mark!("Pequeño (hasta 1 MB)"),
    mark!("Mediano (1 - 128 MB)"),
    mark!("Grande (128 MB - 1 GB)"),
    mark!("Enorme (más de 1 GB)"),
];

/// Lo elegido en cada botón, como posición en su lista. La primera no filtra.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Choice {
    pub kind: u32,
    pub date: u32,
    pub size: u32,
}

/// Los filtros listos para aplicar, con las fechas ya calculadas.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Filters {
    pub choice: Choice,
    /// Modificado desde (incluido) y hasta (sin incluir).
    dates: Option<(i64, i64)>,
}

impl Filters {
    pub fn new(choice: Choice) -> Self {
        let dates = glib::DateTime::now_local().ok().and_then(|now| range(choice.date, &now));
        Self { choice, dates }
    }

    pub fn is_empty(&self) -> bool {
        self.choice == Choice::default()
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        self.kind_matches(entry)
            && self.dates.is_none_or(|(from, to)| (from..to).contains(&entry.modified))
            && self.size_matches(entry)
    }

    fn kind_matches(&self, entry: &Entry) -> bool {
        let kind = entry.content_type.as_str();
        let file = !entry.is_dir;
        match self.choice.kind {
            1 => entry.is_dir,
            2 => file && kind.starts_with("image/"),
            3 => file && is_document(kind),
            4 => file && kind.starts_with("video/"),
            5 => file && kind.starts_with("audio/"),
            6 => file && archive::is_archive(&entry.name),
            _ => true,
        }
    }

    /// Las carpetas no tienen tamaño: con este filtro no salen.
    fn size_matches(&self, entry: &Entry) -> bool {
        const MB: u64 = 1 << 20;
        let range = match self.choice.size {
            1 => 0..1,
            2 => 1..MB,
            3 => MB..128 * MB,
            4 => 128 * MB..1024 * MB,
            5 => 1024 * MB..u64::MAX,
            _ => return true,
        };
        !entry.is_dir && range.contains(&entry.size)
    }
}

fn is_document(kind: &str) -> bool {
    const DOCUMENTS: [&str; 6] = [
        "application/pdf",
        "application/rtf",
        "application/epub+zip",
        "application/msword",
        "application/vnd.ms-excel",
        "application/vnd.ms-powerpoint",
    ];
    kind.starts_with("text/")
        || DOCUMENTS.contains(&kind)
        || kind.starts_with("application/vnd.oasis.opendocument.")
        || kind.starts_with("application/vnd.openxmlformats-officedocument.")
}

/// El intervalo de cada opción de `DATES`, visto desde `now`.
fn range(choice: u32, now: &glib::DateTime) -> Option<(i64, i64)> {
    let (year, month, day) = now.ymd();
    let at = |y, m, d| glib::DateTime::new(&now.timezone(), y, m, d, 0, 0, 0.0).ok();
    let today = at(year, month, day)?;
    let since = |start: glib::DateTime| Some((start.to_unix(), i64::MAX));
    match choice {
        1 => since(today),
        2 => Some((today.add_days(-1).ok()?.to_unix(), today.to_unix())),
        3 => since(today.add_days(1 - now.day_of_week()).ok()?),
        4 => since(at(year, month, 1)?),
        5 => since(at(year, 1, 1)?),
        6 => Some((i64::MIN, at(year, 1, 1)?.to_unix())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, content_type: &str, size: u64, is_dir: bool) -> Entry {
        Entry {
            path: name.into(),
            name: name.into(),
            is_dir,
            hidden: false,
            size,
            modified: 0,
            used: None,
            content_type: content_type.into(),
            kind: String::new(),
        }
    }

    #[test]
    fn kinds_and_sizes_combine() {
        let photo = entry("f.jpg", "image/jpeg", 2 << 20, false);
        let folder = entry("d", "inode/directory", 0, true);
        let pick = |kind, size| Filters::new(Choice { kind, date: 0, size });
        assert!(pick(2, 3).matches(&photo) && !pick(2, 2).matches(&photo) && !pick(4, 3).matches(&photo));
        assert!(pick(1, 0).matches(&folder) && !pick(1, 1).matches(&folder));
        assert!(pick(3, 0).matches(&entry("a.odt", "application/vnd.oasis.opendocument.text", 1, false)));
        assert!(pick(6, 1).matches(&entry("a.zip", "application/zip", 0, false)));
        assert!(pick(0, 0).is_empty() && pick(0, 0).matches(&folder));
    }

    #[test]
    fn date_ranges() {
        let now = glib::DateTime::from_utc(2026, 3, 4, 12, 0, 0.0).unwrap();
        let day = |m, d| glib::DateTime::from_utc(2026, m, d, 0, 0, 0.0).unwrap().to_unix();
        assert_eq!(range(0, &now), None);
        assert_eq!(range(1, &now), Some((day(3, 4), i64::MAX)));
        assert_eq!(range(2, &now), Some((day(3, 3), day(3, 4))));
        // El 4 de marzo de 2026 fue miércoles.
        assert_eq!(range(3, &now), Some((day(3, 2), i64::MAX)));
        assert_eq!(range(4, &now), Some((day(3, 1), i64::MAX)));
        assert_eq!(range(6, &now), Some((i64::MIN, day(1, 1))));
    }
}
