//! Búsqueda por nombre en subcarpetas, en su propio hilo.

use crate::entry::{self, Entry};
use crate::filters::Filters;
use crate::ops;
use gtk::glib;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Más resultados no ayudan a nadie, y ordenarlos sí cuesta.
pub const MAX_RESULTS: usize = 10_000;

/// Sin mayúsculas ni tildes: «musica» encuentra «Música».
pub fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    glib::normalize(text, glib::NormalizeMode::Default)
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .flat_map(char::to_lowercase)
        .collect()
}

pub fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(fold).collect()
}

/// El nombre, ya pasado por `fold`, contiene todas las palabras en cualquier orden.
pub fn matches(folded: &str, words: &[String]) -> bool {
    words.iter().all(|w| folded.contains(w.as_str()))
}

#[derive(Default)]
struct Shared {
    found: Mutex<Vec<Entry>>,
    done: AtomicBool,
    truncated: AtomicBool,
    cancel: AtomicBool,
}

/// Una búsqueda en marcha. Al soltarla, se cancela.
pub struct Search(Arc<Shared>);

impl Drop for Search {
    fn drop(&mut self) {
        self.0.cancel.store(true, Relaxed);
    }
}

impl Search {
    /// Con `top` incluye también lo que está directamente en `root`.
    pub fn start(root: PathBuf, words: Vec<String>, filters: Filters, hidden: bool, top: bool) -> Self {
        let shared = Arc::<Shared>::default();
        let worker = shared.clone();
        // Hilo propio: una carpeta de red atascada no debe ocupar los que usa el resto del programa.
        std::thread::spawn(move || {
            walk(&root, &words, &filters, hidden, top, &worker);
            worker.done.store(true, std::sync::atomic::Ordering::Release);
        });
        Self(shared)
    }

    /// Lo encontrado desde la última llamada y si ya ha terminado.
    pub fn take(&self) -> (Vec<Entry>, bool) {
        // Primero `done`: así no se pierde lo que se añada entre una lectura y otra.
        let done = self.0.done.load(std::sync::atomic::Ordering::Acquire);
        (std::mem::take(&mut *self.0.found.lock().expect("resultados")), done)
    }

    pub fn truncated(&self) -> bool {
        self.0.truncated.load(Relaxed)
    }
}

/// Recorre por niveles, para que lo más cercano salga antes. Hay tres colas: carpetas normales,
/// las que cuelgan de un enlace y las de otros discos, que pueden ser lentas.
fn walk(root: &Path, words: &[String], filters: &Filters, hidden: bool, top: bool, shared: &Shared) {
    let Ok(meta) = fs::metadata(root) else { return };
    let real_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let virtual_mounts = ops::virtual_mounts();
    // Cada carpeta se visita una vez, aunque se llegue por varios enlaces o en círculo.
    let mut seen = HashSet::from([(meta.dev(), meta.ino())]);
    let mut queues: [VecDeque<PathBuf>; 3] = Default::default();
    queues[0].push_back(root.to_owned());
    let mut total = 0;
    while let Some(rank) = queues.iter().position(|q| !q.is_empty()) {
        let dir = queues[rank].pop_front().expect("cola no vacía");
        let Ok(children) = fs::read_dir(&dir) else { continue };
        for child in children.flatten() {
            if shared.cancel.load(Relaxed) {
                return;
            }
            let name = child.file_name();
            let name = name.to_string_lossy();
            if !hidden && name.starts_with('.') {
                continue;
            }
            // Lo que está directamente en la carpeta abierta ya lo muestra ella.
            if (top || dir != root)
                && matches(&fold(&name), words)
                && let Some(entry) = entry::read(&child.path()).filter(|e| filters.matches(e))
            {
                shared.found.lock().expect("resultados").push(entry);
                total += 1;
                if total == MAX_RESULTS {
                    return shared.truncated.store(true, Relaxed);
                }
            }
            let Ok(kind) = child.file_type() else { continue };
            if !kind.is_dir() && !kind.is_symlink() {
                continue;
            }
            let path = child.path();
            let Ok(target) = fs::metadata(&path) else { continue };
            // Un enlace a «/» o a una carpeta superior haría buscar en todo el disco.
            let climbs = || fs::canonicalize(&path).is_ok_and(|real| real_root.starts_with(real));
            if !target.is_dir()
                || virtual_mounts.contains(&path)
                || (kind.is_symlink() && climbs())
                || !seen.insert((target.dev(), target.ino()))
            {
                continue;
            }
            let own = if target.dev() != meta.dev() { 2 } else { usize::from(kind.is_symlink()) };
            queues[rank.max(own)].push_back(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn find(root: &Path, query: &str, hidden: bool) -> Vec<String> {
        let shared = Shared::default();
        walk(root, &words(query), &Filters::default(), hidden, false, &shared);
        let found = shared.found.into_inner().unwrap();
        found.iter().map(|e| e.path.strip_prefix(root).unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn top_level_only_when_asked() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("nota.txt"), "").unwrap();
        for top in [true, false] {
            let shared = Shared::default();
            walk(tmp.path(), &words("nota"), &Filters::default(), false, top, &shared);
            assert_eq!(shared.found.into_inner().unwrap().len(), usize::from(top));
        }
    }

    #[test]
    fn folding_and_words() {
        assert!(matches(&fold("Canción de Otoño (1).MP3"), &words("otono CANCION")));
        // La misma «ó» escrita con dos caracteres, como hace macOS.
        assert!(matches(&fold("Cancio\u{301}n"), &words("canción")));
        assert!(!matches(&fold("foto.png"), &words("foto jpg")));
    }

    #[test]
    fn walks_nearest_first_and_respects_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::create_dir_all(root.join(".oculta")).unwrap();
        for f in ["nota.txt", "a/b/c/nota.txt", "a/Nota.txt", ".oculta/nota.txt", "a/otra.txt"] {
            fs::write(root.join(f), "").unwrap();
        }
        assert_eq!(find(root, "nota", false), ["a/Nota.txt", "a/b/c/nota.txt"]);
        assert_eq!(find(root, "nota", true).len(), 3);
    }

    #[test]
    fn follows_links_once_and_never_upwards() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("raiz");
        fs::create_dir_all(root.join(".nube/Docs/sub")).unwrap();
        fs::write(root.join(".nube/Docs/nota"), "").unwrap();
        fs::write(tmp.path().join("nota-de-fuera"), "").unwrap();
        fs::create_dir(root.join("x")).unwrap();
        symlink(root.join(".nube/Docs"), root.join("Documentos")).unwrap();
        symlink(root.join(".nube/Docs"), root.join("x/Otra vez")).unwrap();
        symlink("..", root.join(".nube/Docs/sub/bucle")).unwrap();
        symlink("/", root.join("x/z:")).unwrap();
        symlink(tmp.path(), root.join("x/arriba")).unwrap();
        assert_eq!(find(&root, "nota", false), ["Documentos/nota"]);
    }

    /// `VENTANAL_SEARCH="carpeta|consulta" cargo test --release -- --ignored real_tree --nocapture`
    #[test]
    #[ignore = "recorre una carpeta real"]
    fn real_tree() {
        let spec = std::env::var("VENTANAL_SEARCH").expect("VENTANAL_SEARCH");
        let (root, query) = spec.split_once('|').expect("carpeta|consulta");
        let start = std::time::Instant::now();
        let search = Search::start(root.into(), words(query), Filters::default(), false, false);
        let (mut total, mut first) = (0, None);
        loop {
            let (found, done) = search.take();
            total += found.len();
            if total > 0 {
                first.get_or_insert(start.elapsed());
            }
            if done || start.elapsed().as_secs() > 45 {
                println!("{total} resultados, primero {first:?}, fin {:?}, completo {done}", start.elapsed());
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
