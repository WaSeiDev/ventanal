//! Agrupar por fecha, tipo o tamaño, y qué carpetas están agrupadas
//! (~/.config/ventanal/groups: «criterio URI» por línea).

use crate::entry::Entry;
use crate::{i18n, mark};
use gtk::{gio, glib, prelude::*};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Date,
    Kind,
    Size,
}

impl Group {
    pub const ALL: [(Group, &'static str, &'static str); 3] = [
        (Group::Date, mark!("Agrupar por fecha"), "date"),
        (Group::Kind, mark!("Agrupar por tipo"), "kind"),
        (Group::Size, mark!("Agrupar por tamaño"), "size"),
    ];
}

const DATES: [&str; 9] = [
    mark!("Más adelante"),
    mark!("Hoy"),
    mark!("Ayer"),
    mark!("Esta semana"),
    mark!("La semana pasada"),
    mark!("Este mes"),
    mark!("El mes pasado"),
    mark!("Este año"),
    mark!("Hace mucho tiempo"),
];

const FOLDERS: &str = mark!("Carpetas");

/// Tamaño mínimo de cada grupo, de mayor a menor.
const SIZES: [(u64, &str); 7] = [
    (4 << 30, mark!("Gigantesco (más de 4 GB)")),
    (1 << 30, mark!("Enorme (1 - 4 GB)")),
    (128 << 20, mark!("Grande (128 MB - 1 GB)")),
    (1 << 20, mark!("Mediano (1 - 128 MB)")),
    (16 << 10, mark!("Pequeño (16 KB - 1 MB)")),
    (1, mark!("Diminuto (0 - 16 KB)")),
    (0, mark!("Vacío")),
];

/// Un criterio aplicado un día concreto: «hoy» deja de serlo a medianoche.
#[derive(Clone, PartialEq, Debug)]
pub struct Grouping {
    pub by: Group,
    /// Cuándo empieza cada grupo de `DATES` salvo el último.
    starts: Vec<i64>,
}

impl Grouping {
    pub fn now(by: Group) -> Self {
        let starts = glib::DateTime::now_local().ok().and_then(|now| starts(&now)).unwrap_or_default();
        Self { by, starts }
    }

    fn rank(&self, entry: &Entry) -> usize {
        match self.by {
            Group::Date => {
                self.starts.iter().position(|start| entry.when() >= *start).unwrap_or(DATES.len() - 1)
            }
            // Los tipos van por orden alfabético detrás de las carpetas.
            Group::Kind => usize::from(!entry.is_dir),
            Group::Size if entry.is_dir => 0,
            Group::Size => 1 + SIZES.iter().position(|(min, _)| entry.size >= *min).unwrap_or(SIZES.len() - 1),
        }
    }

    pub fn compare(&self, a: &Entry, b: &Entry) -> Ordering {
        self.rank(a).cmp(&self.rank(b)).then_with(|| match self.by {
            Group::Kind if !a.is_dir => a.kind.cmp(&b.kind),
            _ => Ordering::Equal,
        })
    }

    pub fn title(&self, entry: &Entry) -> String {
        match (self.by, self.rank(entry)) {
            (Group::Date, rank) => i18n::text(DATES[rank]).into(),
            (_, 0) => i18n::text(FOLDERS).into(),
            (Group::Kind, _) => entry.kind.clone(),
            (Group::Size, rank) => i18n::text(SIZES[rank - 1].1).into(),
        }
    }
}

/// Límites vistos desde `now`. Gana el primero que se cumpla, así que pueden solaparse: un lunes,
/// ayer es «Ayer» aunque sea de la semana pasada.
fn starts(now: &glib::DateTime) -> Option<Vec<i64>> {
    let (year, month, day) = now.ymd();
    let at = |y, m, d| glib::DateTime::new(&now.timezone(), y, m, d, 0, 0, 0.0).ok();
    let today = at(year, month, day)?;
    let monday = today.add_days(1 - now.day_of_week()).ok()?;
    let first = at(year, month, 1)?;
    let days = [
        today.add_days(1).ok()?,
        today.clone(),
        today.add_days(-1).ok()?,
        monday.clone(),
        monday.add_days(-7).ok()?,
        first.clone(),
        first.add_months(-1).ok()?,
        at(year, 1, 1)?,
    ];
    Some(days.iter().map(|d| d.to_unix()).collect())
}

// --- Qué carpetas están agrupadas ---

type Saved = Vec<(PathBuf, Group)>;

thread_local! {
    static SAVED: RefCell<Option<Saved>> = const { RefCell::new(None) };
}

fn file() -> PathBuf {
    glib::user_config_dir().join("ventanal/groups")
}

fn parse(text: &str) -> Saved {
    text.lines()
        .filter_map(|line| {
            let (id, uri) = line.split_once(' ')?;
            let group = Group::ALL.iter().find(|g| g.2 == id)?.0;
            Some((gio::File::for_uri(uri).path()?, group))
        })
        .collect()
}

fn format(saved: &Saved) -> String {
    let id = |group| Group::ALL.iter().find(|g| g.0 == group).map_or("", |g| g.2);
    saved.iter().map(|(path, group)| format!("{} {}\n", id(*group), gio::File::for_path(path).uri())).collect()
}

fn all() -> Saved {
    SAVED.with_borrow_mut(|saved| {
        saved.get_or_insert_with(|| parse(&std::fs::read_to_string(file()).unwrap_or_default())).clone()
    })
}

fn set(saved: Saved) {
    if saved != all() {
        if let Err(e) = crate::settings::write(&file(), &format(&saved)) {
            eprintln!("No se pudieron guardar los grupos: {e}");
        }
        SAVED.set(Some(saved));
    }
}

pub fn of(folder: &Path) -> Option<Group> {
    all().into_iter().find(|(path, _)| path == folder).map(|(_, group)| group)
}

pub fn remember(folder: &Path, group: Option<Group>) {
    let mut saved = all();
    saved.retain(|(path, _)| path != folder);
    saved.extend(group.map(|g| (folder.to_owned(), g)));
    set(saved);
}

pub fn moved(from: &Path, to: &Path) {
    set(all().into_iter().map(|(path, group)| (crate::pins::follow(path, from, to), group)).collect());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(is_dir: bool, size: u64, kind: &str) -> Entry {
        Entry {
            path: "/x".into(),
            name: "x".into(),
            is_dir,
            hidden: false,
            size,
            modified: 0,
            used: None,
            content_type: String::new(),
            kind: kind.into(),
        }
    }

    /// Grupo de una fecha vista desde otra.
    fn when(now: (i32, i32, i32), then: (i32, i32, i32, i32)) -> &'static str {
        let zone = glib::TimeZone::new(Some("Europe/Madrid"));
        let now = glib::DateTime::new(&zone, now.0, now.1, now.2, 12, 0, 0.0).unwrap();
        let then = glib::DateTime::new(&zone, then.0, then.1, then.2, then.3, 0, 0.0).unwrap().to_unix();
        let grouping = Grouping { by: Group::Date, starts: starts(&now).unwrap() };
        DATES[grouping.rank(&Entry { modified: then, ..entry(false, 1, "") })]
    }

    #[test]
    fn dates() {
        // Domingo 27 de diciembre de 2026.
        let sunday = (2026, 12, 27);
        assert_eq!(when(sunday, (2026, 12, 28, 0)), "Más adelante");
        assert_eq!(when(sunday, (2026, 12, 27, 0)), "Hoy");
        assert_eq!(when(sunday, (2026, 12, 26, 23)), "Ayer");
        assert_eq!(when(sunday, (2026, 12, 21, 0)), "Esta semana");
        assert_eq!(when(sunday, (2026, 12, 20, 23)), "La semana pasada");
        assert_eq!(when(sunday, (2026, 12, 13, 23)), "Este mes");
        assert_eq!(when(sunday, (2026, 11, 30, 23)), "El mes pasado");
        assert_eq!(when(sunday, (2026, 10, 31, 23)), "Este año");
        assert_eq!(when(sunday, (2025, 12, 31, 23)), "Hace mucho tiempo");
        // Lunes, y a principios de año.
        assert_eq!(when((2026, 12, 28), (2026, 12, 27, 9)), "Ayer");
        assert_eq!(when((2026, 12, 28), (2026, 12, 26, 9)), "La semana pasada");
        assert_eq!(when((2027, 1, 1), (2026, 12, 30, 9)), "Esta semana");
        assert_eq!(when((2027, 1, 12), (2026, 12, 30, 9)), "El mes pasado");
        // El día en que cambia la hora tiene 25 horas.
        assert_eq!(when((2026, 10, 25), (2026, 10, 25, 0)), "Hoy");
        assert_eq!(when((2026, 10, 26), (2026, 10, 25, 0)), "Ayer");
    }

    #[test]
    fn kinds_and_sizes() {
        let by = |by| Grouping { by, starts: Vec::new() };
        let (dir, small, big) = (entry(true, 0, "Carpeta"), entry(false, 10, "Texto"), entry(false, 5 << 30, "Disco"));
        assert_eq!(by(Group::Size).title(&dir), "Carpetas");
        assert_eq!(by(Group::Size).title(&small), "Diminuto (0 - 16 KB)");
        assert_eq!(by(Group::Size).title(&entry(false, 0, "")), "Vacío");
        assert_eq!(by(Group::Size).title(&entry(false, 1 << 20, "")), "Mediano (1 - 128 MB)");
        assert_eq!(by(Group::Size).compare(&big, &small), Ordering::Less);
        assert_eq!(by(Group::Kind).compare(&big, &small), Ordering::Less);
        assert_eq!(by(Group::Kind).compare(&dir, &big), Ordering::Less);
    }

    #[test]
    fn saved_folders() {
        let saved = vec![(PathBuf::from("/a b/ñ=1"), Group::Date), (PathBuf::from("/"), Group::Size)];
        assert_eq!(parse(&format(&saved)), saved);
        assert!(parse("basura\nraro file:///a\n").is_empty());
    }
}
