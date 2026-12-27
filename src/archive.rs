//! Comprimir y extraer. El trabajo lo hacen `7z` (ZIP, 7z, RAR, GZIP) y `bsdtar` (tar.*).
//!
//! Todo se escribe primero en una carpeta temporal junto al destino: si algo falla o se cancela,
//! no queda nada a medias y nunca se pisa un archivo existente. Esa carpeta es el único sitio en el
//! que pueden escribir los dos programas, que se ejecutan encerrados.

use crate::ops::{self, Outcome, Progress};
use crate::sandbox::{self, WRITABLE};
use crate::tr;
use rustix::fs::SeekFrom;
use std::cell::Cell;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Zip,
    SevenZip,
    TarGz,
    Gzip,
}

impl Format {
    pub const ALL: [(Format, &'static str); 4] = [
        (Format::Zip, "ZIP (.zip)"),
        (Format::SevenZip, "7-Zip (.7z)"),
        (Format::TarGz, "TAR + GZIP (.tar.gz)"),
        (Format::Gzip, "GZIP (.gz)"),
    ];

    pub fn extension(self) -> &'static str {
        match self {
            Format::Zip => ".zip",
            Format::SevenZip => ".7z",
            Format::TarGz => ".tar.gz",
            Format::Gzip => ".gz",
        }
    }

    pub fn has_password(self) -> bool {
        matches!(self, Format::Zip | Format::SevenZip)
    }

    pub fn check_password(self, password: &str) -> Result<(), &'static str> {
        if password.contains(['\n', '\r']) {
            Err(tr!("La contraseña no puede tener saltos de línea."))
        } else if self == Format::Zip && !password.is_ascii() {
            Err(tr!("En ZIP la contraseña no puede llevar tildes ni «ñ». En 7-Zip sí."))
        } else {
            Ok(())
        }
    }
}

const TARS: [&str; 11] = [
    ".tar.gz", ".tar.xz", ".tar.zst", ".tar.bz2", ".tar.lz4", ".tgz", ".txz", ".tzst", ".tbz2", ".tbz", ".tar",
];
const PACKED: [&str; 3] = [".zip", ".7z", ".rar"];
/// Comprimen un único archivo, sin guardar carpetas.
const SINGLE: [&str; 4] = [".gz", ".xz", ".bz2", ".zst"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Tar,
    SevenZip,
    Single,
}

/// Con qué se extrae y el nombre sin la extensión.
fn classify(name: &str) -> Option<(Tool, &str)> {
    let groups = [(Tool::Tar, &TARS[..]), (Tool::SevenZip, &PACKED[..]), (Tool::Single, &SINGLE[..])];
    let (tool, stem) = groups.into_iter().find_map(|(tool, list)| {
        let ext = list.iter().find(|e| {
            name.len() > e.len()
                && name.is_char_boundary(name.len() - e.len())
                && name[name.len() - e.len()..].eq_ignore_ascii_case(e)
        })?;
        Some((tool, &name[..name.len() - ext.len()]))
    })?;
    // «peli.part01.rar» → «peli»
    let short = stem.rsplit_once('.').filter(|(base, part)| !base.is_empty() && part_number(part).is_some());
    Some((tool, short.map_or(stem, |(base, _)| base)))
}

fn part_number(text: &str) -> Option<u32> {
    text.to_ascii_lowercase().strip_prefix("part")?.parse().ok()
}

pub fn is_archive(name: &str) -> bool {
    classify(name).is_some()
}

/// «peli.part2.rar» se abre a través de «peli.part1.rar».
fn is_later_part(name: &str) -> bool {
    let mut pieces = name.rsplit('.');
    pieces.next().is_some_and(|e| e.eq_ignore_ascii_case("rar"))
        && pieces.next().and_then(part_number).is_some_and(|n| n > 1)
}

fn is_rar(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".rar")
}

/// En Fedora y otras, 7-Zip viene sin RAR por su licencia. `bsdtar` lo lee con código libre, aunque
/// no admite contraseñas ni archivos divididos.
static SEVENZIP_READS_RAR: LazyLock<bool> = LazyLock::new(|| {
    let formats = Command::new("7z").arg("i").stdin(Stdio::null()).output();
    formats.is_ok_and(|o| lists_rar(&String::from_utf8_lossy(&o.stdout)))
});

fn lists_rar(formats: &str) -> bool {
    formats.lines().any(|l| l.split_whitespace().any(|word| word == "Rar5"))
}

enum Failure {
    Cancelled,
    /// Falta la contraseña o no es correcta.
    Locked,
    /// Se ha parado porque se expande demasiado.
    Bomb,
    Other(String),
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Failure::Other(e.to_string())
    }
}

fn describe(path: &Path, reason: &str) -> String {
    tr!("«{name}»: {reason}", name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy(), reason = reason)
}

/// Carpeta temporal en el mismo disco que el destino; desaparece pase lo que pase.
struct Workspace(PathBuf);

impl Workspace {
    fn new(dir: &Path) -> io::Result<Self> {
        let path = ops::temp_sibling(&dir.join("x"));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

/// A partir de aquí se mira si el tamaño es razonable. En los tests, menos, para no llenar el disco.
const SUSPICIOUS: u64 = if cfg!(test) { 8 << 20 } else { 1 << 30 };
/// Los textos más repetitivos rondan 20 a 1. Una bomba, 1000 a 1 o mucho más.
const MAX_RATIO: u64 = 100;

/// Vigila una extracción: un archivo de pocos KB puede contener cientos de GB.
struct Guard<'a> {
    dir: &'a Path,
    packed: u64,
    /// El usuario ya ha dicho que siga.
    trusted: bool,
    /// Espacio que se deja siempre libre: un disco lleno estropea otros programas.
    reserve: u64,
    next: Cell<Instant>,
}

impl<'a> Guard<'a> {
    fn new(dir: &'a Path, packed: u64, trusted: bool) -> Self {
        let reserve = free_space(dir).map_or(0, |free| (free / 10).min(1 << 30));
        Self { dir, packed, trusted, reserve, next: Cell::new(Instant::now()) }
    }

    fn check(&self) -> Result<(), Failure> {
        if free_space(self.dir).is_some_and(|free| free < self.reserve) {
            return Err(Failure::Other(tr!("no queda espacio en el disco").into()));
        }
        if self.trusted || Instant::now() < self.next.get() {
            return Ok(());
        }
        let start = Instant::now();
        // Si algo no se deja contar, ahí podría esconderse una bomba: se pregunta.
        let size = space_used(self.dir).map_err(|_| Failure::Bomb)?;
        // Con muchos archivos, contarlos cuesta: que no pase del 5 % del tiempo.
        self.next.set(Instant::now() + (start.elapsed() * 20).max(Duration::from_millis(100)));
        if size > SUSPICIOUS && size / MAX_RATIO > self.packed { Err(Failure::Bomb) } else { Ok(()) }
    }
}

fn free_space(dir: &Path) -> Option<u64> {
    rustix::fs::statvfs(dir).ok().map(|s| s.f_bavail * s.f_frsize)
}

/// Espacio en disco, contando también lo que cuesta cada archivo aunque esté vacío. Da error si
/// algo no se puede mirar: una carpeta sin permisos o una ruta demasiado larga.
fn space_used(path: &Path) -> io::Result<u64> {
    // El programa que extrae puede renombrar o quitar algo mientras se cuenta.
    let gone = |e: io::Error| if e.kind() == io::ErrorKind::NotFound { Ok(0) } else { Err(e) };
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) => return gone(e),
    };
    let mut total = 4096 + meta.blocks() * 512;
    if meta.is_dir() {
        let children = match fs::read_dir(path) {
            Ok(children) => children,
            Err(e) => return gone(e),
        };
        for child in children {
            total += space_used(&child?.path())?;
        }
    }
    Ok(total)
}

/// El archivo y, si está dividido, sus demás partes: «x.part2.rar», «x.r00» o «x.z01», según cómo
/// se llame el primero. Las partes tienen que ser archivos de verdad: un enlace podría enseñarle al
/// programa cualquier otro archivo.
fn volumes(path: &Path, name: &str, stem: &str) -> Vec<PathBuf> {
    let rest = |name: &str| Some(name.strip_prefix(stem)?.strip_prefix('.')?.to_ascii_lowercase());
    let rar_part = |end: &str| end.strip_suffix(".rar").and_then(part_number).is_some();
    let numbered = |end: &str, letters: &[char]| {
        end.len() >= 3 && end.starts_with(letters) && end[1..].bytes().all(|b| b.is_ascii_digit())
    };
    let first = rest(name).unwrap_or_default();
    let belongs = |end: String| match first.as_str() {
        "zip" => numbered(&end, &['z']),
        "rar" => numbered(&end, &['r', 's']),
        first => rar_part(first) && rar_part(&end),
    };
    let siblings = path.parent().and_then(|dir| fs::read_dir(dir).ok()).into_iter().flatten().flatten();
    let parts = siblings
        .filter(|c| rest(&c.file_name().to_string_lossy()).is_some_and(belongs))
        .filter(|c| c.file_type().is_ok_and(|t| t.is_file()))
        .map(|c| c.path())
        .filter(|p| p != path);
    std::iter::once(path.to_owned()).chain(parts).collect()
}

/// Lo que ocupa de verdad: un archivo con huecos puede aparentar cualquier tamaño.
fn packed_size(volume: &Path) -> u64 {
    let Ok(meta) = fs::metadata(volume) else { return 0 };
    match meta.blocks() * 512 {
        // O es todo huecos, o es uno de los discos de red que no lo dicen: se busca algún dato.
        0 => {
            let has_data = File::open(volume).is_ok_and(|f| rustix::fs::seek(&f, SeekFrom::Data(0)).is_ok());
            if has_data { meta.len() } else { 0 }
        }
        used => used.min(meta.len()),
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if fs::remove_dir_all(&self.0).is_err() && self.0.exists() {
            // Un archivo comprimido puede traer carpetas sin permiso de escritura.
            unlock(&self.0);
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn unlock(dir: &Path) {
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    for child in fs::read_dir(dir).into_iter().flatten().flatten() {
        if child.file_type().is_ok_and(|t| t.is_dir()) {
            unlock(&child.path());
        }
    }
}

// --- Extraer ---

/// Extrae cada archivo en `dest` o, con `own_folder`, en una carpeta con su nombre.
/// Los que necesitan otra contraseña vuelven en `Outcome::locked`, y los que se expanden demasiado,
/// en `Outcome::bombs`, salvo con `trusted`.
pub fn extract(
    archives: &[PathBuf],
    dest: Option<&Path>,
    own_folder: bool,
    password: &str,
    trusted: bool,
    progress: &Progress,
) -> Outcome {
    let mut out = Outcome::default();
    for path in archives {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if archives.len() > 1 && is_later_part(&name) {
            continue;
        }
        let Some(dest) = dest.or(path.parent()) else { continue };
        progress.done.store(0, Relaxed);
        match extract_one(path, &name, dest, own_folder, password, trusted, progress) {
            Ok(created) => out.created.extend(created),
            Err(Failure::Cancelled) => break,
            Err(Failure::Locked) => out.locked.push(path.clone()),
            Err(Failure::Bomb) => out.bombs.push(path.clone()),
            Err(Failure::Other(reason)) => out.errors.push(describe(path, &reason)),
        }
    }
    out
}

fn extract_one(
    path: &Path,
    name: &str,
    dest: &Path,
    own_folder: bool,
    password: &str,
    trusted: bool,
    progress: &Progress,
) -> Result<Vec<PathBuf>, Failure> {
    let (mut tool, stem) = classify(name).ok_or_else(|| Failure::Other(tr!("formato no reconocido").into()))?;
    if is_rar(name) && !*SEVENZIP_READS_RAR {
        tool = Tool::Tar;
    }
    let work = Workspace::new(dest)?;
    let inside = work.0.join("contenido");
    fs::create_dir(&inside)?;
    let volumes = volumes(path, name, stem);
    let packed = volumes.iter().map(|v| packed_size(v)).sum();
    let guard = Guard::new(&inside, packed, trusted);
    if tool == Tool::Tar {
        let mut command = confine("bsdtar", "libarchive", &[], &inside)?;
        command.args(["-x", "-f", "-", "-C", WRITABLE]);
        run_tar(command, Some((path, &guard)), progress)?;
    } else {
        // Las partes se buscan por el nombre, así que aquí sí se conserva.
        let seen = |v: &Path| Path::new("/entrada").join(v.file_name().unwrap_or_default());
        let read: Vec<_> = volumes.iter().map(|v| (v.clone(), seen(v))).collect();
        let mut command = confine("7z", "7zip", &read, &inside)?;
        // -aou: si dentro hay dos elementos con el mismo nombre, se conservan ambos.
        command.args(["x", "-y", "-aou", "-spd", "-bso0", "-bse2", "-bsp1"]);
        command.arg(format!("-o{WRITABLE}")).arg("--").arg(seen(path));
        run_7z(command, password, Some(&guard), progress)?;
    }
    // Una pequeña puede haber terminado entre dos comprobaciones.
    guard.next.set(Instant::now());
    guard.check()?;

    let mut items = fs::read_dir(&inside)?.map(|c| Ok(c?.path())).collect::<io::Result<Vec<_>>>()?;
    items.sort();
    if items.is_empty() {
        return Err(Failure::Other(tr!("está vacío").into()));
    }
    if tool == Tool::Single && items.len() == 1 {
        // Como `gunzip`: manda el nombre del archivo, no el que lleve guardado dentro.
        return Ok(vec![place(&items[0], &dest.join(stem))?]);
    }
    if own_folder {
        // Si ya viene todo en una carpeta con ese nombre, no se mete en otra igual.
        let nested = items.len() == 1 && items[0].file_name() == Some(OsStr::new(stem)) && items[0].is_dir();
        let from = if nested { &items[0] } else { &inside };
        return Ok(vec![place(from, &dest.join(stem))?]);
    }
    items
        .iter()
        .map(|item| Ok(place(item, &dest.join(item.file_name().unwrap_or_default()))?))
        .collect()
}

/// Mueve al destino definitivo; si el nombre está ocupado, usa «nombre (2)».
fn place(from: &Path, wanted: &Path) -> io::Result<PathBuf> {
    let is_dir = fs::symlink_metadata(from)?.is_dir();
    loop {
        let target = ops::unique_path(wanted, is_dir, false);
        match ops::rename_noreplace(from, &target) {
            Ok(()) => return Ok(target),
            // Alguien ha creado ese nombre justo ahora: se prueba con el siguiente.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

// --- Comprimir ---

/// Crea `dest/name` con `sources`. Con `password` vacía, sin cifrar.
pub fn compress(
    sources: &[PathBuf],
    dest: &Path,
    name: &str,
    format: Format,
    password: &str,
    progress: &Progress,
) -> Outcome {
    let mut out = Outcome::default();
    let target = dest.join(name);
    match compress_to(sources, &target, format, password, progress) {
        Ok((created, warning)) => {
            out.created.push(created);
            out.errors.extend(warning.map(|w| describe(&target, &w)));
        }
        Err(Failure::Cancelled) => {}
        Err(Failure::Locked) => out.errors.push(describe(&target, tr!("no se pudo cifrar"))),
        Err(Failure::Other(reason)) => out.errors.push(describe(&target, &reason)),
        Err(Failure::Bomb) => unreachable!("solo se vigila al extraer"),
    }
    out
}

fn compress_to(
    sources: &[PathBuf],
    target: &Path,
    format: Format,
    password: &str,
    progress: &Progress,
) -> Result<(PathBuf, Option<String>), Failure> {
    format.check_password(password).map_err(|e| Failure::Other(e.into()))?;
    if format == Format::Gzip && !matches!(sources, [one] if one.is_file()) {
        return Err(Failure::Other(tr!("GZIP solo admite un archivo; usa TAR + GZIP").into()));
    }
    let sources = sources.iter().map(|s| resolve(s)).collect::<Result<Vec<_>, _>>()?;
    let work = Workspace::new(target.parent().unwrap_or(Path::new("/")))?;
    let name = format!("nuevo{}", format.extension());
    let made = work.0.join(&name);
    let output = Path::new(WRITABLE).join(name);
    // Cada carpeta de origen se ve, solo para leer, como «/entrada/0», «/entrada/1»…
    let mut read: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut inputs = Vec::new();
    for source in &sources {
        let parent = source.parent().unwrap_or(Path::new("/"));
        let at = read.iter().position(|(from, _)| from == parent).unwrap_or_else(|| {
            read.push((parent.to_owned(), format!("/entrada/{}", read.len()).into()));
            read.len() - 1
        });
        inputs.push((read[at].1.clone(), source.file_name().unwrap_or_default()));
    }
    let warning = if format == Format::TarGz {
        let mut command = confine("bsdtar", "libarchive", &read, &work.0)?;
        command.args(["-c", "-z", "-f"]).arg(&output);
        for (dir, name) in &inputs {
            command.arg("-C").arg(dir);
            // «./» evita que un nombre que empiece por «-» o «@» se tome por una opción.
            command.arg(Path::new(".").join(name));
        }
        run_tar(command, None, progress)?
    } else {
        let mut command = confine("7z", "7zip", &read, &work.0)?;
        command.args(["a", "-y", "-snl", "-spd", "-bso0", "-bse2", "-bsp1"]);
        command.arg(match format {
            Format::Zip => "-tzip",
            Format::Gzip => "-tgzip",
            _ => "-t7z",
        });
        if !password.is_empty() {
            // La contraseña va por la entrada estándar: en la orden la vería cualquier usuario.
            command.args(["-p", if format == Format::Zip { "-mem=AES256" } else { "-mhe=on" }]);
        }
        command.arg("--").arg(&output).args(inputs.iter().map(|(dir, name)| dir.join(name)));
        run_7z(command, password, None, progress)?
    };
    Ok((place(&made, target)?, warning))
}

/// Un enlace elegido a mano se sustituye por aquello a lo que apunta; guardar solo el enlace
/// daría un archivo comprimido sin contenido.
fn resolve(source: &Path) -> Result<PathBuf, Failure> {
    if !source.is_symlink() {
        return Ok(source.to_owned());
    }
    let real = fs::canonicalize(source)?;
    if real.file_name() == source.file_name() {
        Ok(real)
    } else {
        Err(Failure::Other(tr!("un elemento es un enlace a «{path}»; comprime ese", path = real.display())))
    }
}

// --- Procesos ---

/// `program` encerrado: solo lee `read` y solo escribe en `write`. Si no se puede encerrar, no se
/// ejecuta.
fn confine(program: &str, package: &str, read: &[(PathBuf, PathBuf)], write: &Path) -> Result<Command, Failure> {
    for (program, package) in [(program, package), ("bwrap", "bubblewrap")] {
        if gtk::glib::find_program_in_path(program).is_none() {
            let reason = tr!("falta un programa: instala el paquete «{package}»", package = package);
            return Err(Failure::Other(reason));
        }
    }
    sandbox::confine(program, read, write)
        .ok_or_else(|| Failure::Other(tr!("el sistema no permite aislar el programa que lo hace (bwrap)").into()))
}

fn spawn(mut command: Command) -> Result<Child, Failure> {
    Ok(command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?)
}

/// `bwrap` sale con 1 si no llega a arrancar el programa, y para 7z ese código es solo un aviso.
fn check_started(log: &str) -> Result<(), Failure> {
    match log.lines().find(|l| l.starts_with("bwrap: ")) {
        Some(line) => Err(Failure::Other(line.to_owned())),
        None => Ok(()),
    }
}

/// Espera al proceso y lo mata si se cancela o si `guard` lo dice. Devuelve el código de salida.
fn wait(child: &mut Child, guard: Option<&Guard>, progress: &Progress) -> Result<i32, Failure> {
    loop {
        let stop = if progress.cancel.load(Relaxed) {
            Err(Failure::Cancelled)
        } else {
            guard.map_or(Ok(()), Guard::check)
        };
        if let Err(reason) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(reason);
        }
        match child.try_wait()? {
            Some(status) => return Ok(status.code().unwrap_or(-1)),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// `Ok(Some(aviso))` si terminó pero se dejó algo.
fn run_7z(
    command: Command,
    password: &str,
    guard: Option<&Guard>,
    progress: &Progress,
) -> Result<Option<String>, Failure> {
    let mut child = spawn(command)?;
    progress.total.store(100, Relaxed);
    let mut stdin = child.stdin.take().expect("entrada");
    // Al cifrar la pide dos veces. Una línea vacía hace que falle en vez de quedarse esperando.
    let _ = stdin.write_all(format!("{password}\n{password}\n").as_bytes());
    drop(stdin);
    let mut stdout = child.stdout.take().expect("salida");
    let mut stderr = child.stderr.take().expect("errores");
    let (code, log) = std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = stdout.read(&mut buf) {
                if let Some(percent) = last_percent(&buf[..n]) {
                    progress.done.store(percent, Relaxed);
                }
            }
        });
        let log = scope.spawn(move || read_log(&mut stderr));
        (wait(&mut child, guard, progress), log.join().unwrap_or_default())
    });
    let code = code?;
    check_started(&log)?;
    match code {
        0 => Ok(None),
        // Aviso: por ejemplo, archivos que no se pudieron leer.
        1 => Ok(Some(tr!("terminado, pero con avisos: {error}", error = explain(&log)))),
        _ if log.contains("Wrong password") => Err(Failure::Locked),
        _ => Err(Failure::Other(explain(&log))),
    }
}

/// Con `input`, se lo pasa por la entrada estándar y así se sabe cuánto lleva.
fn run_tar(
    command: Command,
    input: Option<(&Path, &Guard)>,
    progress: &Progress,
) -> Result<Option<String>, Failure> {
    let file = input.map(|(path, _)| File::open(path)).transpose()?;
    progress.total.store(file.as_ref().map_or(0, |f| f.metadata().map_or(0, |m| m.len())), Relaxed);
    let mut child = spawn(command)?;
    let mut stdin = child.stdin.take().expect("entrada");
    let mut stderr = child.stderr.take().expect("errores");
    drop(child.stdout.take());
    let (code, log) = std::thread::scope(|scope| {
        scope.spawn(move || {
            let Some(mut file) = file else { return };
            let mut buf = vec![0; 1 << 18];
            while let Ok(n @ 1..) = file.read(&mut buf) {
                if progress.cancel.load(Relaxed) || stdin.write_all(&buf[..n]).is_err() {
                    break;
                }
                progress.done.fetch_add(n as u64, Relaxed);
            }
        });
        let log = scope.spawn(move || read_log(&mut stderr));
        (wait(&mut child, input.map(|(_, guard)| guard), progress), log.join().unwrap_or_default())
    });
    let code = code?;
    check_started(&log)?;
    match code {
        0 => Ok(None),
        // Al crear, bsdtar sigue adelante si no puede leer algo; al extraer, falta contenido.
        _ if input.is_none() && log.contains("Permission denied") => {
            Ok(Some(tr!("terminado, pero algunos archivos no se pudieron leer").into()))
        }
        _ => Err(Failure::Other(explain(&log))),
    }
}

/// Lee todo, para no bloquear al proceso, pero guarda solo el principio.
fn read_log(from: &mut impl Read) -> String {
    let (mut log, mut buf) = (Vec::new(), [0; 4096]);
    while let Ok(n @ 1..) = from.read(&mut buf) {
        if log.len() < 1 << 16 {
            log.extend_from_slice(&buf[..n]);
        }
    }
    String::from_utf8_lossy(&log).into_owned()
}

/// Último «NN%» de la salida de 7z.
fn last_percent(output: &[u8]) -> Option<u64> {
    let end = output.iter().rposition(|b| *b == b'%')?;
    let start = output[..end].iter().rposition(|b| !b.is_ascii_digit()).map_or(0, |i| i + 1);
    std::str::from_utf8(&output[start..end]).ok()?.parse().ok().filter(|p| *p <= 100)
}

fn explain(log: &str) -> String {
    let known = [
        ("No space left", tr!("no queda espacio en el disco")),
        ("ermission denied", tr!("no tienes permiso para algún archivo")),
        ("Duplicate filename", tr!("hay dos elementos con el mismo nombre")),
        ("Cannot open the file as", tr!("está dañado o no es de ese formato")),
        ("Unrecognized archive format", tr!("está dañado o no es de ese formato")),
        ("Unsupported Method", tr!("usa un método de compresión que 7-Zip no admite")),
        ("Missing volume", tr!("falta alguna de sus partes")),
        ("Data Error", tr!("está dañado")),
        ("CRC Failed", tr!("está dañado")),
        ("Unexpected end", tr!("está incompleto")),
        ("runcated", tr!("está incompleto")),
    ];
    if let Some((_, text)) = known.iter().find(|(key, _)| log.contains(key)) {
        return (*text).into();
    }
    let line = log.lines().map(str::trim).find(|l| !l.is_empty());
    line.unwrap_or(tr!("no se pudo completar")).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        out: PathBuf,
    }

    /// `docs/` con un nombre difícil, un ejecutable y un enlace; `out/` vacía.
    fn env() -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        fs::create_dir_all(root.join("docs/sub")).unwrap();
        fs::write(root.join("docs/-año * [1].txt"), "hola").unwrap();
        fs::write(root.join("docs/sub/prog"), "bin").unwrap();
        fs::set_permissions(root.join("docs/sub/prog"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("sub/prog", root.join("docs/enlace")).unwrap();
        fs::create_dir(root.join("out")).unwrap();
        Env { out: root.join("out"), root, _tmp: tmp }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<_> =
            fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().to_string_lossy().into_owned()).collect();
        all.sort();
        all
    }

    fn pack(sources: &[PathBuf], dest: &Path, name: &str, format: Format, password: &str) -> Outcome {
        compress(sources, dest, name, format, password, &Progress::default())
    }

    fn unpack(archive: &Path, own_folder: bool, password: &str) -> Outcome {
        extract(&[archive.to_owned()], None, own_folder, password, false, &Progress::default())
    }

    #[test]
    fn recognises_names() {
        assert_eq!(classify("a.tar.gz"), Some((Tool::Tar, "a")));
        assert_eq!(classify("Fotos.ZIP"), Some((Tool::SevenZip, "Fotos")));
        assert_eq!(classify("log.txt.gz"), Some((Tool::Single, "log.txt")));
        assert_eq!(classify("peli.part01.rar"), Some((Tool::SevenZip, "peli")));
        assert!(!is_archive(".zip") && !is_archive("ñ") && !is_archive("zip"));
        assert!(is_later_part("a.part2.rar") && !is_later_part("a.part1.rar"));
        assert_eq!(last_percent(b"\x08\x08 7%\x08\x08 42% 3 + a"), Some(42));
    }

    #[test]
    fn round_trips() {
        for format in [Format::Zip, Format::SevenZip, Format::TarGz] {
            let e = env();
            let name = format!("pack{}", format.extension());
            let made = pack(&[e.root.join("docs")], &e.out, &name, format, "");
            assert!(made.errors.is_empty(), "{format:?} {:?}", made.errors);
            assert_eq!(names(&e.out), [name]);
            let got = unpack(&made.created[0], true, "");
            assert!(got.errors.is_empty(), "{format:?} {:?}", got.errors);
            let docs = e.out.join("pack/docs");
            assert_eq!(fs::read_to_string(docs.join("-año * [1].txt")).unwrap(), "hola");
            assert_eq!(fs::read_link(docs.join("enlace")).unwrap(), Path::new("sub/prog"));
            assert_eq!(fs::metadata(docs.join("sub/prog")).unwrap().permissions().mode() & 0o777, 0o755);
            assert_eq!(names(&e.out).len(), 2, "no quedan temporales");
        }
    }

    #[test]
    fn never_overwrites_nor_nests() {
        let e = env();
        let made = pack(&[e.root.join("docs")], &e.out, "docs.zip", Format::Zip, "").created;
        pack(&[e.root.join("docs")], &e.out, "docs.zip", Format::Zip, "");
        fs::create_dir(e.out.join("docs")).unwrap();
        fs::write(e.out.join("docs/mio"), "importante").unwrap();
        // La carpeta interior ya se llama como el archivo: no se repite.
        assert_eq!(unpack(&made[0], true, "").created, [e.out.join("docs (2)")]);
        assert_eq!(unpack(&made[0], false, "").created, [e.out.join("docs (3)")]);
        assert_eq!(names(&e.out), ["docs", "docs (2)", "docs (2).zip", "docs (3)", "docs.zip"]);
        assert!(e.out.join("docs (2)/sub/prog").exists());
        assert_eq!(names(&e.out.join("docs")), ["mio"]);
    }

    #[test]
    fn single_file_gzip() {
        let e = env();
        let file = e.root.join("docs/-año * [1].txt");
        let made = pack(std::slice::from_ref(&file), &e.out, "nota.txt.gz", Format::Gzip, "");
        assert_eq!(unpack(&made.created[0], true, "").created, [e.out.join("nota.txt")]);
        assert_eq!(fs::read_to_string(e.out.join("nota.txt")).unwrap(), "hola");
        assert_eq!(pack(&[e.root.join("docs")], &e.out, "x.gz", Format::Gzip, "").errors.len(), 1);
    }

    #[test]
    fn passwords() {
        for (format, good) in [(Format::Zip, "clave 1"), (Format::SevenZip, "contraseña ñ")] {
            let e = env();
            let name = format!("s{}", format.extension());
            let made = pack(&[e.root.join("docs")], &e.out, &name, format, good).created;
            for bad in ["", "mala"] {
                let got = unpack(&made[0], true, bad);
                assert_eq!((got.locked.len(), got.errors.len()), (1, 0), "{format:?} «{bad}»");
            }
            assert_eq!(names(&e.out).len(), 1);
            assert_eq!(unpack(&made[0], true, good).created.len(), 1);
        }
        assert!(Format::Zip.check_password("ñ").is_err());
    }

    #[test]
    fn damaged_and_cancelled_leave_nothing() {
        let e = env();
        fs::write(e.out.join("roto.zip"), "PK\x03\x04basura").unwrap();
        fs::write(e.out.join("roto.tar.gz"), "basura").unwrap();
        for name in ["roto.zip", "roto.tar.gz"] {
            assert_eq!(unpack(&e.out.join(name), true, "").errors.len(), 1);
        }
        let stopped = Progress::default();
        stopped.cancel.store(true, Relaxed);
        let out = compress(&[e.root.join("docs")], &e.out, "c.zip", Format::Zip, "", &stopped);
        assert!(out.created.is_empty() && out.errors.is_empty());
        assert_eq!(names(&e.out), ["roto.tar.gz", "roto.zip"]);
    }

    /// Un archivo malicioso no puede escribir fuera de su carpeta.
    #[test]
    fn hostile_paths_stay_inside() {
        let e = env();
        fs::write(e.root.join("evil"), "x").unwrap();
        let bad = e.out.join("malo.tar");
        let status = Command::new("bsdtar")
            .args(["-c", "-P", "-s", "#.*#../../fuera#", "-f"])
            .arg(&bad)
            .arg(e.root.join("evil"))
            .status()
            .unwrap();
        assert!(status.success());
        unpack(&bad, false, "");
        assert!(!e.root.join("fuera").exists() && !e.out.join("fuera").exists());
        assert_eq!(names(&e.out), ["malo.tar"]);
    }

    #[test]
    fn bombs() {
        let e = env();
        let zeros = e.root.join("ceros");
        // Disperso: los ceros no ocupan nada hasta que se extraen.
        File::create(&zeros).unwrap().set_len(24 << 20).unwrap();
        for (format, name) in
            [(Format::Zip, "b.zip"), (Format::SevenZip, "b.7z"), (Format::Gzip, "b.gz")]
        {
            let made = pack(std::slice::from_ref(&zeros), &e.out, name, format, "").created;
            let got = unpack(&made[0], true, "");
            assert_eq!((got.bombs.len(), got.created.len(), got.errors.len()), (1, 0, 0), "{name}");
            assert_eq!(names(&e.out), [name], "no quedan restos");
            let sure = extract(&made, None, true, "", true, &Progress::default());
            assert_eq!(sure.created, [e.out.join("b")], "{name}");
            ops::remove(&e.out.join("b")).unwrap();
            fs::remove_file(&made[0]).unwrap();
        }
        // Miles de archivos vacíos también son una bomba.
        let many = e.root.join("muchos");
        fs::create_dir(&many).unwrap();
        (0..4000).for_each(|n| drop(File::create(many.join(n.to_string())).unwrap()));
        let made = pack(&[many], &e.out, "m.7z", Format::SevenZip, "").created;
        assert_eq!(unpack(&made[0], true, "").bombs, made);
    }

    /// Aunque lo que se ve sea poco: algo dentro de una carpeta que no se puede abrir, o más honda de lo que admite una ruta.
    #[test]
    fn hidden_bombs() {
        const SCRIPT: &str = r#"
import sys, tarfile
class Zeros:
    def read(self, n): return bytes(n)
for name, folder, mode in [("cerrada", "d", 0), ("honda", "/".join(["x" * 200] * 25), 0o755)]:
    with tarfile.open(f"{sys.argv[1]}/{name}.tar.gz", "w:gz", compresslevel=1) as t:
        i = tarfile.TarInfo(folder); i.type = tarfile.DIRTYPE; i.mode = mode; t.addfile(i)
        i = tarfile.TarInfo(folder + "/ceros"); i.size = 1 << 20; t.addfile(i, Zeros())
"#;
        let e = env();
        assert!(Command::new("python3").args(["-I", "-c", SCRIPT]).arg(&e.out).status().unwrap().success());
        for name in ["cerrada.tar.gz", "honda.tar.gz"] {
            let got = unpack(&e.out.join(name), true, "");
            assert!(got.created.is_empty(), "{name}");
            assert_eq!((got.bombs.len(), got.errors), (1, vec![]), "{name}");
        }
        assert_eq!(names(&e.out), ["cerrada.tar.gz", "honda.tar.gz"], "no quedan restos");
    }

    #[test]
    fn big_but_honest() {
        let e = env();
        // Datos sin repeticiones: 12 MB que apenas se comprimen.
        let mut seed = 1u64;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        };
        fs::write(e.root.join("ruido"), (0..12 << 20).map(|_| noise()).collect::<Vec<u8>>()).unwrap();
        let made = pack(&[e.root.join("ruido")], &e.out, "r.zip", Format::Zip, "").created;
        assert_eq!(unpack(&made[0], true, "").created.len(), 1);
    }

    #[test]
    fn split_archives() {
        let e = env();
        for name in ["p.part1.rar", "p.part2.rar", "p.r00", "p.z01", "p.rar", "p.txt", "p.zip", "otro.part2.rar", "p2.r00"] {
            fs::write(e.out.join(name), "x").unwrap();
        }
        let found = |name: &str, stem: &str| {
            let mut all: Vec<_> = volumes(&e.out.join(name), name, stem)
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            all.sort();
            all
        };
        assert_eq!(found("p.part1.rar", "p"), ["p.part1.rar", "p.part2.rar"]);
        assert_eq!(found("p.rar", "p"), ["p.r00", "p.rar"]);
        assert_eq!(found("p.zip", "p"), ["p.z01", "p.zip"]);
        // Ni enlaces, ni carpetas, ni tamaños de mentira.
        std::os::unix::fs::symlink("/etc/passwd", e.out.join("p.r01")).unwrap();
        fs::create_dir(e.out.join("p.r02")).unwrap();
        fs::write(e.out.join("p.r03"), "x").unwrap();
        File::options().write(true).open(e.out.join("p.r03")).unwrap().set_len(1 << 40).unwrap();
        assert_eq!(found("p.rar", "p"), ["p.r00", "p.r03", "p.rar"]);
        assert!(packed_size(&e.out.join("p.r03")) <= 1 << 20);
        File::create(e.out.join("p.r04")).unwrap().set_len(1 << 40).unwrap();
        assert_eq!(packed_size(&e.out.join("p.r04")), 0);
        assert_eq!(packed_size(&e.out.join("p.rar")), 1);
        assert_eq!(found("otro.part2.rar", "otro"), ["otro.part2.rar"]);
        assert_eq!(found("p.txt", "p"), ["p.txt"]);
    }

    /// Orígenes de varias carpetas, con nombres repetidos, y restos si se cancela a medias.
    #[test]
    fn sources_from_several_folders() {
        let e = env();
        fs::create_dir(e.root.join("-otra carpeta")).unwrap();
        fs::write(e.root.join("-otra carpeta/@x"), "dos").unwrap();
        for (format, name) in [(Format::Zip, "v.zip"), (Format::TarGz, "v.tar.gz")] {
            let sources = [e.root.join("docs/sub"), e.root.join("-otra carpeta/@x")];
            let made = pack(&sources, &e.out, name, format, "");
            assert!(made.errors.is_empty(), "{:?}", made.errors);
            let got = unpack(&made.created[0], true, "").created;
            assert_eq!(names(&got[0]), ["@x", "sub"]);
            ops::remove(&got[0]).unwrap();
        }
    }

    #[test]
    fn cancelling_halfway_leaves_nothing() {
        let e = env();
        File::create(e.root.join("ceros")).unwrap().set_len(40 << 30).unwrap();
        // bsdtar se salta los huecos: necesita datos de verdad.
        let data: Vec<u8> = (0..100u32 << 20).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        fs::write(e.root.join("datos"), data).unwrap();
        for (format, name, source) in [(Format::SevenZip, "c.7z", "ceros"), (Format::TarGz, "c.tar.gz", "datos")] {
            let progress = Progress::default();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(150));
                    progress.cancel.store(true, Relaxed);
                });
                let out = compress(&[e.root.join(source)], &e.out, name, format, "", &progress);
                assert!(out.created.is_empty() && out.errors.is_empty(), "{:?}", out.errors);
            });
            assert!(names(&e.out).is_empty());
        }
    }

    /// Un enlace dentro del archivo y, después, un archivo que pasa por él.
    #[test]
    fn hostile_links_and_absolute_paths() {
        const SCRIPT: &str = r#"
import sys, tarfile, zipfile, io, stat
out, target = sys.argv[1:]
def tar(name, items):
    with tarfile.open(f"{out}/{name}.tar", "w") as t:
        for path, link in items:
            i = tarfile.TarInfo(path)
            if link: i.type, i.linkname = link; t.addfile(i)
            else: i.size = 3; t.addfile(i, io.BytesIO(b"mal"))
def zip(name, items):
    with zipfile.ZipFile(f"{out}/{name}.zip", "w") as z:
        for path, link in items:
            i = zipfile.ZipInfo(path); i.create_system = 3
            i.external_attr = ((stat.S_IFLNK if link else stat.S_IFREG) | 0o755) << 16
            z.writestr(i, link[1] if link else "mal")
S, H = tarfile.SYMTYPE, tarfile.LNKTYPE
cases = {
    "enlace": [("d", (S, target)), ("d/fuera", None)],
    "relativo": [("d", (S, "../../victima")), ("d/fuera", None)],
    "doble": [("a", (S, "..")), ("a/b", (S, "../victima")), ("a/b/fuera", None)],
    "absoluta": [(target + "/fuera", None)],
    "sube": [("../../victima/fuera", None), ("x/../../../victima/fuera", None)],
    "barras": [("..\\..\\victima\\fuera", None)],
    "pisar": [("f", (S, target + "/importante")), ("f", None)],
}
for name, items in cases.items():
    tar(name, items); zip(name, items)
tar("duro", [("f", (H, target + "/importante")), ("f", None)])
"#;
        let e = env();
        let victim = e.root.join("victima");
        fs::create_dir(&victim).unwrap();
        fs::write(victim.join("importante"), "intacto").unwrap();
        let made = Command::new("python3").args(["-I", "-c", SCRIPT]).arg(&e.out).arg(&victim).status();
        assert!(made.unwrap().success());
        let archives = names(&e.out);
        assert_eq!(archives.len(), 15);
        for name in archives {
            for own_folder in [true, false] {
                unpack(&e.out.join(&name), own_folder, "");
                assert_eq!(names(&victim), ["importante"], "{name}");
                assert_eq!(fs::read_to_string(victim.join("importante")).unwrap(), "intacto", "{name}");
                assert_eq!(names(&e.root), ["docs", "out", "victima"], "{name}");
            }
        }
        assert!(!names(&e.out).iter().any(|n| n.starts_with(".ventanal")), "no quedan temporales");
    }

    /// RAR5 mínimo sin comprimir; no hay programa libre que los cree.
    #[test]
    fn reads_rar() {
        fn crc(data: &[u8]) -> [u8; 4] {
            let step = |c: u32, b: &u8| (0..8).fold(c ^ u32::from(*b), |c, _| (c >> 1) ^ (0xEDB8_8320 & (0u32.wrapping_sub(c & 1))));
            (!data.iter().fold(!0u32, step)).to_le_bytes()
        }
        fn block(body: &[u8]) -> Vec<u8> {
            let sized = [&[body.len() as u8], body].concat();
            [&crc(&sized)[..], &sized].concat()
        }
        let data = b"hola rar\n";
        let n = data.len() as u8;
        // tipo 2 (archivo), con datos; atributos, CRC, método 0 (guardar), sistema Unix, nombre.
        let mut file = vec![2, 2, n, 4, n];
        file.extend([0xa4, 0x83, 0x02]);
        file.extend(crc(data));
        file.extend([0, 1, 5]);
        file.extend(b"a.txt");
        let rar = [&b"Rar!\x1a\x07\x01\x00"[..], &block(&[1, 0, 0]), &block(&file), data, &block(&[5, 0, 0])].concat();
        let e = env();
        fs::write(e.out.join("x.rar"), rar).unwrap();
        let got = unpack(&e.out.join("x.rar"), true, "");
        assert!(got.errors.is_empty(), "{:?}", got.errors);
        assert_eq!(fs::read(e.out.join("x/a.txt")).unwrap(), data);
        // El camino de las distribuciones en las que 7-Zip no trae RAR.
        let direct = Command::new("bsdtar").args(["-x", "-O", "-f"]).arg(e.out.join("x.rar")).output().unwrap();
        assert_eq!(direct.stdout, data);
        assert!(lists_rar("   0  F     Rar5   rar r00") && !lists_rar("   0  C  zip  zip z01 zipx jar"));
    }
}
