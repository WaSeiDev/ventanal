//! Miniaturas según el estándar de freedesktop.org, compartidas con Dolphin, Thunar, etc.
//!
//! El hilo principal pide y recibe; unos pocos hilos leen la caché o generan. GTK prepara cientos
//! de celdas fuera de la vista, así que cada vez que queda un hueco se elige una que se esté viendo.

use crate::entry::Entry;
use crate::sandbox;
use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk::{gdk, gio, glib, prelude::*};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::LazyLock;

const WORKERS: usize = 4;
const MEMORY_LIMIT: usize = 96 << 20;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    path: PathBuf,
    modified: i64,
    size: u64,
    pixels: i32,
}

#[derive(Clone)]
struct Job {
    key: Key,
    content_type: String,
}

/// Píxeles sin tipo de GDK, que no puede usarse fuera del hilo principal.
pub struct Pixels {
    width: i32,
    height: i32,
    stride: usize,
    alpha: bool,
    bytes: glib::Bytes,
}

impl Pixels {
    pub fn texture(&self) -> gdk::Texture {
        let format = if self.alpha { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
        gdk::MemoryTexture::new(self.width, self.height, format, &self.bytes, self.stride).upcast()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Interest {
    /// La celda ya muestra otro archivo o no existe.
    Gone,
    Hidden,
    Visible,
}

struct Waiter {
    interest: Box<dyn Fn() -> Interest>,
    ready: Box<dyn Fn(&gdk::Texture)>,
}

#[derive(Default)]
struct Service {
    pending: HashMap<Key, (Job, Vec<Waiter>)>,
    running: HashSet<Key>,
    pump_queued: bool,
    /// `None` recuerda que no se pudo generar, para no intentarlo en cada scroll.
    memory: HashMap<Key, Option<gdk::Texture>>,
    order: VecDeque<Key>,
    bytes: usize,
}

thread_local! {
    static SERVICE: RefCell<Service> = RefCell::default();
}

fn weight(texture: &Option<gdk::Texture>) -> usize {
    texture.as_ref().map_or(0, |t| t.width() as usize * t.height() as usize * 4)
}

impl Service {
    fn remember(&mut self, key: Key, texture: Option<gdk::Texture>) {
        self.bytes += weight(&texture);
        if let Some(old) = self.memory.insert(key.clone(), texture) {
            self.bytes -= weight(&old);
        } else {
            self.order.push_back(key);
        }
        while self.bytes > MEMORY_LIMIT || self.order.len() > 20_000 {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(old) = self.memory.remove(&oldest) {
                self.bytes -= weight(&old);
            }
        }
    }

    /// Saca el siguiente trabajo: primero lo visible. Olvida lo que ya nadie espera.
    fn next(&mut self) -> Option<Job> {
        self.pending.retain(|key, (_, waiters)| {
            waiters.retain(|w| (w.interest)() != Interest::Gone);
            !waiters.is_empty() || self.running.contains(key)
        });
        let (key, (job, _)) = self
            .pending
            .iter()
            .filter(|(key, _)| !self.running.contains(*key))
            .max_by_key(|(_, (_, waiters))| waiters.iter().map(|w| (w.interest)()).max())?;
        self.running.insert(key.clone());
        Some(job.clone())
    }
}

/// Pide la miniatura de `entry` con al menos `pixels` de lado. Si ya está en memoria llama a
/// `ready` en el acto; si no, cuando esté lista. Si no hay miniatura posible, nunca.
/// `interest` dice en cada momento si alguien la sigue esperando y si se está viendo.
pub fn request(
    entry: &Entry,
    pixels: i32,
    interest: impl Fn() -> Interest + 'static,
    ready: impl Fn(&gdk::Texture) + 'static,
) {
    if entry.is_dir || entry.size == 0 || !supported(&entry.content_type) {
        return;
    }
    let key = Key {
        path: entry.path.clone(),
        modified: entry.modified,
        size: entry.size,
        pixels: bucket(pixels).1,
    };
    match SERVICE.with_borrow(|s| s.memory.get(&key).cloned()) {
        Some(Some(texture)) => ready(&texture),
        Some(None) => {}
        None => {
            let waiter = Waiter { interest: Box::new(interest), ready: Box::new(ready) };
            SERVICE.with_borrow_mut(|s| {
                let job = Job { key: key.clone(), content_type: entry.content_type.clone() };
                s.pending.entry(key).or_insert_with(|| (job, Vec::new())).1.push(waiter);
            });
            queue_pump();
        }
    }
}

/// Reparte trabajo cuando GTK esté ocioso, es decir, con las celdas ya colocadas en su sitio.
fn queue_pump() {
    if !SERVICE.with_borrow_mut(|s| std::mem::replace(&mut s.pump_queued, true)) {
        glib::idle_add_local_once(pump);
    }
}

fn pump() {
    SERVICE.with_borrow_mut(|s| s.pump_queued = false);
    while let Some(job) = SERVICE.with_borrow_mut(|s| if s.running.len() < WORKERS { s.next() } else { None }) {
        glib::spawn_future_local(async move {
            let key = job.key.clone();
            // Si un archivo dañado provoca un pánico, solo se pierde su miniatura.
            let pixels = gio::spawn_blocking(move || produce(&job)).await.ok().flatten();
            deliver(key, pixels);
            queue_pump();
        });
    }
}

fn deliver(key: Key, pixels: Option<Pixels>) {
    let texture = pixels.map(|p| p.texture());
    let waiters = SERVICE.with_borrow_mut(|s| {
        s.running.remove(&key);
        s.remember(key.clone(), texture.clone());
        s.pending.remove(&key).map(|(_, waiters)| waiters)
    });
    if let Some(texture) = texture {
        for waiter in waiters.into_iter().flatten().filter(|w| (w.interest)() != Interest::Gone) {
            (waiter.ready)(&texture);
        }
    }
}

// --- A partir de aquí, todo se ejecuta en los hilos de trabajo ---

/// Carpeta del estándar y tamaño que contiene.
fn bucket(pixels: i32) -> (&'static str, i32) {
    match pixels {
        ..=128 => ("normal", 128),
        129..=256 => ("large", 256),
        _ => ("x-large", 512),
    }
}

fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("thumbnails")
}

static NEVER: AtomicBool = AtomicBool::new(false);

fn produce(job: &Job) -> Option<Pixels> {
    let Key { path, modified, pixels, .. } = &job.key;
    // Las propias miniaturas no llevan miniatura en la caché.
    if path.starts_with(cache_dir()) {
        return sandbox::picture(path, (*pixels, *pixels), &[], &NEVER).map(|p| to_pixels(p.pixbuf));
    }
    let uri = gio::File::for_path(path).uri();
    let name = glib::compute_checksum_for_string(glib::ChecksumType::Md5, &uri)?;
    let cached = cache_dir().join(bucket(*pixels).0).join(format!("{name}.png"));
    if let Some(pixbuf) = read_cached(&cached, *modified) {
        return Some(to_pixels(pixbuf));
    }
    let pixbuf = generate(path, &job.content_type, *pixels)?;
    if let Err(e) = store(&pixbuf, &cached, &uri, *modified) {
        eprintln!("No se pudo guardar la miniatura de {}: {e}", path.display());
    }
    Some(to_pixels(pixbuf))
}

fn to_pixels(pixbuf: Pixbuf) -> Pixels {
    Pixels {
        width: pixbuf.width(),
        height: pixbuf.height(),
        stride: pixbuf.rowstride() as usize,
        alpha: pixbuf.has_alpha(),
        bytes: pixbuf.read_pixel_bytes(),
    }
}

/// Solo vale si el archivo no ha cambiado desde que se generó.
fn read_cached(file: &Path, modified: i64) -> Option<Pixbuf> {
    if !file.exists() {
        return None;
    }
    let pixbuf = Pixbuf::from_file(file).ok()?;
    let stamp = pixbuf.option("tEXt::Thumb::MTime")?;
    (stamp.parse() == Ok(modified) && usable(&pixbuf)).then_some(pixbuf)
}

fn usable(pixbuf: &Pixbuf) -> bool {
    pixbuf.colorspace() == Colorspace::Rgb && pixbuf.bits_per_sample() == 8
}

fn store(pixbuf: &Pixbuf, file: &Path, uri: &str, modified: i64) -> Result<(), String> {
    let dir = file.parent().ok_or("ruta no válida")?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    // Otro programa puede estar leyendo la caché: se publica ya completa.
    let tmp = temp_path(dir);
    let stamp = modified.to_string();
    let options = [("tEXt::Thumb::URI", uri), ("tEXt::Thumb::MTime", &stamp), ("tEXt::Software", "Ventanal")];
    let result = pixbuf
        .savev(&tmp, "png", &options)
        .map_err(|e| e.to_string())
        .and_then(|()| fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string()))
        .and_then(|()| fs::rename(&tmp, file).map_err(|e| e.to_string()));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn temp_path(dir: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    dir.join(format!(".ventanal-{}-{}.png", std::process::id(), NEXT.fetch_add(1, Relaxed)))
}

fn generate(path: &Path, content_type: &str, pixels: i32) -> Option<Pixbuf> {
    let size = (pixels, pixels);
    if is_image(content_type)
        && let Some(made) = sandbox::picture(path, size, &[], &NEVER)
    {
        return Some(made.pixbuf);
    }
    if THUMBNAILERS.contains_key(content_type) {
        thumbnailer(path, content_type, pixels, &NEVER)
    } else if content_type == PDF {
        pdftoppm(path, 1, &["-scale-to", &pixels.to_string()], size, &NEVER)
    } else {
        None
    }
}

/// Usa el generador que el sistema tenga instalado para ese tipo.
fn thumbnailer(path: &Path, content_type: &str, pixels: i32, cancel: &AtomicBool) -> Option<Pixbuf> {
    let args = expand(THUMBNAILERS.get(content_type)?, &sandbox::input(path), pixels);
    sandbox::picture(path, (pixels, pixels), &args, cancel).map(|p| p.pixbuf)
}

fn pdftoppm(path: &Path, page: u32, scale: &[&str], size: (i32, i32), cancel: &AtomicBool) -> Option<Pixbuf> {
    if !*HAS_PDFTOPPM {
        return None;
    }
    let (page, input) = (page.to_string(), sandbox::input(path));
    let mut args = vec!["pdftoppm", "-png", "-singlefile", "-f", &page, "-l", &page];
    args.extend(scale);
    // Añade «.png» por su cuenta al nombre de salida.
    args.extend([&input, sandbox::OUTPUT.trim_end_matches(".png")]);
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    sandbox::picture(path, size, &args, cancel).map(|p| p.pixbuf)
}

// --- Para el panel de vista previa: a la medida y sin pasar por la caché ---

pub fn is_image(content_type: &str) -> bool {
    IMAGE_TYPES.iter().any(|t| t == content_type)
}

/// La imagen reducida y sus dimensiones reales, ya con la orientación aplicada.
pub fn picture(path: &Path, size: (i32, i32), cancel: &AtomicBool) -> Option<(Pixels, (i32, i32))> {
    let made = sandbox::picture(path, size, &[], cancel)?;
    Some((to_pixels(made.pixbuf), made.original))
}

pub fn pdf_page(path: &Path, page: u32, width: i32, cancel: &AtomicBool) -> Option<Pixels> {
    let scale = ["-scale-to-x", &width.to_string(), "-scale-to-y", "-1"];
    pdftoppm(path, page, &scale, (width, i32::MAX), cancel).map(to_pixels)
}

pub fn external(path: &Path, content_type: &str, pixels: i32, cancel: &AtomicBool) -> Option<Pixels> {
    thumbnailer(path, content_type, pixels, cancel).map(to_pixels)
}

// --- Qué se puede generar ---

pub const PDF: &str = "application/pdf";

static HAS_PDFTOPPM: LazyLock<bool> = LazyLock::new(|| glib::find_program_in_path("pdftoppm").is_some());

static IMAGE_TYPES: LazyLock<Vec<String>> = LazyLock::new(|| {
    let types = Pixbuf::formats().into_iter().flat_map(|f| f.mime_types());
    types.map(|t| t.to_string()).filter(|t| t.starts_with("image/")).collect()
});

/// Generadores instalados en el sistema: tipo de archivo → orden.
static THUMBNAILERS: LazyLock<HashMap<String, Vec<String>>> = LazyLock::new(|| {
    let mut found = HashMap::new();
    // Solo los del sistema: dentro del encierro no se ve la carpeta personal.
    let dirs = glib::system_data_dirs().into_iter().filter(|d| d.starts_with("/usr"));
    for file in dirs.filter_map(|d| fs::read_dir(d.join("thumbnailers")).ok()).flatten().flatten() {
        if let Some((types, exec)) = fs::read_to_string(file.path()).ok().and_then(|t| parse_thumbnailer(&t)) {
            for kind in types {
                found.entry(kind).or_insert_with(|| exec.clone());
            }
        }
    }
    found
});

fn parse_thumbnailer(text: &str) -> Option<(Vec<String>, Vec<String>)> {
    let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.trim_start().strip_prefix('='));
    if let Some(program) = field("TryExec") {
        glib::find_program_in_path(program.trim())?;
    }
    let exec = glib::shell_parse_argv(field("Exec")?.trim()).ok()?;
    let exec = exec.into_iter().map(|a| a.into_string().ok()).collect::<Option<Vec<_>>>()?;
    let types = field("MimeType")?.split(';').map(str::trim).filter(|t| !t.is_empty()).map(Into::into).collect();
    Some((types, exec))
}

/// Sustituye los códigos del estándar. Cada argumento va aparte: nada pasa nunca por una shell.
fn expand(exec: &[String], input: &str, pixels: i32) -> Vec<OsString> {
    exec.iter()
        .map(|arg| match arg.as_str() {
            "%i" => input.into(),
            "%u" => format!("file://{input}").into(),
            "%o" => sandbox::OUTPUT.into(),
            other => other.replace("%s", &pixels.to_string()).replace("%%", "%").into(),
        })
        .collect()
}

fn supported(content_type: &str) -> bool {
    let known = is_image(content_type)
        || THUMBNAILERS.contains_key(content_type)
        || (content_type == PDF && *HAS_PDFTOPPM);
    known && sandbox::available()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_is_private_and_expires_when_the_file_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, 64, 64).unwrap();
        pixbuf.fill(0x3366_99ff);
        let cached = tmp.path().join("thumbnails/normal/x.png");
        store(&pixbuf, &cached, "file:///a.png", 1000).unwrap();
        assert!(read_cached(&cached, 1000).is_some());
        assert!(read_cached(&cached, 1001).is_none());
        assert_eq!(fs::metadata(&cached).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(cached.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn thumbnailer_files() {
        let text = "[Thumbnailer Entry]\nTryExec=sh\nExec=sh -s %s -i %i -o %o\nMimeType=video/mp4;video/ogg;\n";
        let (types, exec) = parse_thumbnailer(text).unwrap();
        assert_eq!(types, ["video/mp4", "video/ogg"]);
        // El generador no recibe el nombre, que podría ser malicioso.
        let args = expand(&exec, &sandbox::input(Path::new("/a; rm %s.mp4")), 256);
        assert_eq!(args, ["sh", "-s", "256", "-i", "/entrada/archivo.mp4", "-o", "/tmp/salida.png"]);
        assert!(parse_thumbnailer(&text.replace("TryExec=sh", "TryExec=no-existe-xyz")).is_none());
    }

    /// `VENTANAL_THUMB_FILES=a.mp4:b.pdf cargo test -- --ignored thumbs`
    #[test]
    #[ignore = "necesita archivos de muestra y generadores instalados"]
    fn real_files() {
        for path in std::env::split_paths(&std::env::var_os("VENTANAL_THUMB_FILES").expect("VENTANAL_THUMB_FILES")) {
            let kind = gio::content_type_guess(Some(&path), None::<&[u8]>).0;
            let start = std::time::Instant::now();
            let made = generate(&path, &kind, 256);
            let size = made.map(|p| (p.width(), p.height()));
            println!("{:?} {kind} {size:?} {:?}", path.file_name().unwrap(), start.elapsed());
            assert!(size.is_some_and(|(w, h)| w.max(h) <= 256));
        }
    }
}
