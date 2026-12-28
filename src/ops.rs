//! Operaciones de archivos. No depende de la interfaz: todo se ejecuta en hilos de trabajo.

use crate::conflict::Conflict;
use crate::tr;
use gtk::{gio, glib, prelude::*};
use rustix::fs::{CWD, OFlags, RenameFlags};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Copy,
    Move,
}

#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub total: AtomicU64,
    pub done: AtomicU64,
    /// `total` y `done` son bytes copiados, así que se puede hablar de velocidad. Al comprimir
    /// son un porcentaje.
    pub bytes: AtomicBool,
    /// Nombre del archivo que se está copiando.
    current: Mutex<OsString>,
}

impl Progress {
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr!("Operación cancelada")));
        }
        Ok(())
    }

    fn enter(&self, file: &Path) {
        if let (Ok(mut current), Some(name)) = (self.current.lock(), file.file_name()) {
            name.clone_into(&mut current);
        }
    }

    pub fn current(&self) -> String {
        self.current.lock().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

#[derive(Default, Debug)]
pub struct Outcome {
    /// Rutas finales, para seleccionarlas al terminar.
    pub created: Vec<PathBuf>,
    /// Movimientos simples (sin reemplazar nada), que por tanto se pueden deshacer.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// Accesos directos creados: (enlace, destino).
    pub linked: Vec<(PathBuf, PathBuf)>,
    /// Cambios de nombre en lote: (antes, después). `moved` lleva además los pasos intermedios.
    pub renamed: Vec<(PathBuf, PathBuf)>,
    pub errors: Vec<String>,
    /// Archivos comprimidos que piden una contraseña.
    pub locked: Vec<PathBuf>,
    /// Los que ocupan muchísimo más al extraerse: hay que confirmarlos.
    pub bombs: Vec<PathBuf>,
}

pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// Separa "foto.tar.gz" en ("foto", ".tar.gz"). Las carpetas no tienen extensión.
fn split_name(name: &OsStr, is_dir: bool) -> (OsString, OsString) {
    let path = Path::new(name);
    let (Some(stem), Some(ext), false) = (path.file_stem(), path.extension(), is_dir) else {
        return (name.to_owned(), OsString::new());
    };
    let mut suffix = OsString::from(".");
    suffix.push(ext);
    let inner = Path::new(stem);
    if inner.extension() == Some(OsStr::new("tar")) {
        let mut full = OsString::from(".tar");
        full.push(&suffix);
        return (inner.file_stem().unwrap_or(stem).to_owned(), full);
    }
    (stem.to_owned(), suffix)
}

/// Longitud en caracteres del nombre sin extensión, para preseleccionarlo al renombrar.
pub fn stem_chars(name: &str, is_dir: bool) -> i32 {
    split_name(OsStr::new(name), is_dir).0.to_string_lossy().chars().count() as i32
}

/// Primera ruta libre: "a (2).txt", o "a - copia.txt" si `copy_suffix`.
pub fn unique_path(wanted: &Path, is_dir: bool, copy_suffix: bool) -> PathBuf {
    if !exists(wanted) {
        return wanted.to_owned();
    }
    numbered(wanted, is_dir, if copy_suffix { tr!(" - copia") } else { "" })
}

/// Primera ruta libre con `suffix` detrás del nombre: "a - copia.txt", "a - copia (2).txt"…
fn numbered(wanted: &Path, is_dir: bool, suffix: &str) -> PathBuf {
    let dir = wanted.parent().unwrap_or(Path::new("/"));
    let (stem, ext) = split_name(wanted.file_name().unwrap_or_default(), is_dir);
    let mut n = 1;
    loop {
        let mut name = stem.clone();
        name.push(suffix);
        if n > 1 {
            name.push(format!(" ({n})"));
        }
        name.push(&ext);
        let candidate = dir.join(name);
        if !exists(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Renombra sin pisar nunca un destino existente.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::io::Errno;
    match rustix::fs::renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        // Algunos sistemas de archivos (FUSE, red) no admiten NOREPLACE.
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
            if exists(to) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(from, to)
        }
        Err(e) => Err(e.into()),
    }
}

fn publish(tmp: &Path, target: &Path, overwrite: bool) -> io::Result<()> {
    let result = if overwrite { fs::rename(tmp, target) } else { rename_noreplace(tmp, target) };
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn temp_sibling(target: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Relaxed);
    target.with_file_name(format!(".ventanal-{}-{id}.part", std::process::id()))
}

/// Sin los bits especiales: la copia es de quien copia, y un programa «setuid» ajeno pasaría a
/// ejecutarse en su nombre.
fn plain_permissions(meta: &fs::Metadata) -> fs::Permissions {
    fs::Permissions::from_mode(meta.mode() & 0o777)
}

/// Carpeta abierta. Se trabaja con ella a través de `/proc/self/fd`, no por su nombre: si alguien
/// la cambia por un enlace a mitad de la operación, se sigue en la carpeta de verdad.
struct Dir(File);

impl Dir {
    fn open(path: &Path) -> io::Result<Self> {
        let flags = (OFlags::DIRECTORY | OFlags::NOFOLLOW).bits() as i32;
        Ok(Self(OpenOptions::new().read(true).custom_flags(flags).open(path)?))
    }

    fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }
}

pub fn copy_file(src: &Path, target: &Path, overwrite: bool, progress: &Progress) -> io::Result<()> {
    // Si acaban de cambiarlo por un enlace no se sigue; si es por una tubería, no se queda esperando.
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32;
    let mut input = OpenOptions::new().read(true).custom_flags(flags).open(src)?;
    let meta = input.metadata()?;
    if !meta.is_file() {
        return Err(invalid(tr!("es un archivo especial y no se puede copiar")));
    }
    progress.enter(src);
    let tmp = temp_sibling(target);
    // Hasta tener los permisos del original, nadie más puede leer la copia.
    let mut output = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;

    let mut write = || -> io::Result<()> {
        if rustix::fs::ioctl_ficlone(&output, &input).is_ok() {
            progress.done.fetch_add(meta.len(), Relaxed);
        } else {
            let mut buf = vec![0u8; 1 << 20];
            loop {
                progress.check()?;
                let n = match input.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                output.write_all(&buf[..n])?;
                progress.done.fetch_add(n as u64, Relaxed);
            }
        }
        // FAT/exFAT y algunas redes no guardan permisos ni fechas: no es motivo para fallar.
        let _ = output.set_permissions(plain_permissions(&meta));
        if let Ok(modified) = meta.modified() {
            let _ = output.set_times(FileTimes::new().set_modified(modified));
        }
        Ok(())
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    drop(output);
    publish(&tmp, target, overwrite)
}

fn copy_tree(src: &Path, target: &Path, overwrite: bool, progress: &Progress) -> io::Result<()> {
    progress.check()?;
    let meta = fs::symlink_metadata(src)?;
    let kind = meta.file_type();
    if exists(target) && kind.is_dir() != is_real_dir(target) {
        return Err(invalid(tr!("el destino tiene ese nombre, pero uno es carpeta y el otro archivo")));
    }
    if kind.is_dir() {
        let merging = overwrite && is_real_dir(target);
        if !merging {
            fs::DirBuilder::new().mode(0o700).create(target)?;
        }
        let (from, to) = (Dir::open(src)?, Dir::open(target)?);
        for child in fs::read_dir(from.path())? {
            let name = child?.file_name();
            copy_tree(&from.path().join(&name), &to.path().join(&name), overwrite, progress)?;
        }
        if !merging {
            let _ = to.0.set_permissions(plain_permissions(&meta));
        }
        Ok(())
    } else if kind.is_symlink() {
        let tmp = temp_sibling(target);
        std::os::unix::fs::symlink(fs::read_link(src)?, &tmp)?;
        publish(&tmp, target, overwrite)
    } else if kind.is_file() {
        copy_file(src, target, overwrite, progress)
    } else {
        Err(invalid(tr!("es un archivo especial y no se puede copiar")))
    }
}

pub fn remove(path: &Path) -> io::Result<()> {
    if is_real_dir(path) { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

fn move_tree(src: &Path, target: &Path, overwrite: bool, progress: &Progress) -> io::Result<()> {
    progress.check()?;
    let result = if overwrite && exists(target) {
        match (is_real_dir(src), is_real_dir(target)) {
            (true, true) => {
                let (from, to) = (Dir::open(src)?, Dir::open(target)?);
                for child in fs::read_dir(from.path())? {
                    let name = child?.file_name();
                    move_tree(&from.path().join(&name), &to.path().join(&name), true, progress)?;
                }
                return fs::remove_dir(src);
            }
            (false, false) => fs::rename(src, target),
            _ => return Err(invalid(tr!("el destino tiene ese nombre, pero uno es carpeta y el otro archivo"))),
        }
    } else {
        rename_noreplace(src, target)
    };
    match result {
        // Otro disco: copiar, y borrar el origen solo si la copia terminó entera.
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy_tree(src, target, overwrite, progress)?;
            remove(src)
        }
        other => other,
    }
}

/// Crea al lado de cada elemento un enlace a él. Los enlaces, con su destino, quedan en `linked`.
pub fn link(targets: &[PathBuf]) -> Outcome {
    let mut out = Outcome::default();
    for target in targets {
        match link_one(target) {
            Ok(link) => {
                out.created.push(link.clone());
                out.linked.push((link, target.clone()));
            }
            Err(e) => out.errors.push(describe(target, &e)),
        }
    }
    out
}

fn link_one(target: &Path) -> io::Result<PathBuf> {
    use rustix::io::Errno;
    fs::symlink_metadata(target)?;
    loop {
        let link = numbered(target, is_real_dir(target), tr!(" - acceso directo"));
        // Con la ruta completa, el enlace sigue sirviendo si después se lleva a otra carpeta.
        match std::os::unix::fs::symlink(target, &link) {
            Ok(()) => return Ok(link),
            // Alguien ha creado ese nombre justo ahora: se prueba con el siguiente.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            // Con EPERM contesta FAT; no es lo mismo que EACCES, la falta de permiso.
            Err(e) if matches!(Errno::from_io_error(&e), Some(Errno::PERM | Errno::OPNOTSUPP | Errno::NOSYS)) => {
                return Err(invalid(tr!("este disco no admite accesos directos")));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Quita un enlace creado por `link`, si sigue siendo el mismo.
pub fn unlink(link: &Path, target: &Path) -> io::Result<()> {
    match fs::read_link(link) {
        Ok(current) if current == target => fs::remove_file(link),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(e),
        _ => Err(invalid(tr!("ya no es el mismo acceso directo"))),
    }
}

/// Deshace un movimiento sin pisar nada que haya aparecido en el sitio original.
pub fn move_back(from: &Path, to: &Path) -> io::Result<()> {
    if exists(to) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    move_tree(from, to, false, &Progress::default())
}

/// Bytes totales de un árbol, sin seguir enlaces.
pub fn tree_size(path: &Path, cancel: &AtomicBool) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return meta.len();
    }
    let Ok(dir) = fs::read_dir(path) else { return 0 };
    dir.flatten()
        .take_while(|_| !cancel.load(Relaxed))
        .map(|child| tree_size(&child.path(), cancel))
        .sum()
}

pub fn same_device(a: &Path, b: &Path) -> bool {
    match (fs::symlink_metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

/// ¿Está `src` directamente dentro de `dest`?
pub fn already_in(src: &Path, dest: &Path) -> bool {
    match (src.parent().and_then(|p| p.canonicalize().ok()), dest.canonicalize()) {
        (Some(parent), Ok(dest)) => parent == dest,
        _ => false,
    }
}

/// Pares (origen, destino) cuyo nombre ya está ocupado.
pub fn conflicts(sources: &[PathBuf], dest: &Path) -> Vec<(PathBuf, PathBuf)> {
    sources
        .iter()
        .filter(|src| !already_in(src, dest))
        .filter_map(|src| Some((src.clone(), dest.join(src.file_name()?))))
        .filter(|(_, target)| exists(target))
        .collect()
}

fn transfer_one(
    kind: Kind,
    src: &Path,
    dest: &Path,
    policy: Conflict,
    progress: &Progress,
    out: &mut Outcome,
) -> io::Result<()> {
    let name = src.file_name().ok_or_else(|| invalid(tr!("ruta no válida")))?;
    let is_dir = fs::symlink_metadata(src)?.is_dir();
    if is_dir && dest.canonicalize()?.starts_with(src.canonicalize()?) {
        return Err(invalid(tr!("no se puede poner una carpeta dentro de sí misma")));
    }
    let mut target = dest.join(name);
    let mut overwrite = false;
    if already_in(src, dest) {
        if kind == Kind::Move {
            return Ok(());
        }
        target = unique_path(&target, is_dir, true);
    } else if exists(&target) {
        match policy {
            Conflict::Skip => return Ok(()),
            Conflict::KeepBoth => target = unique_path(&target, is_dir, false),
            Conflict::Replace => overwrite = true,
        }
    }
    match kind {
        Kind::Copy => copy_tree(src, &target, overwrite, progress)?,
        Kind::Move => {
            move_tree(src, &target, overwrite, progress)?;
            if !overwrite {
                out.moved.push((src.to_owned(), target.clone()));
            }
        }
    }
    out.created.push(target);
    Ok(())
}

pub fn transfer(kind: Kind, sources: &[PathBuf], dest: &Path, policy: Conflict, progress: &Progress) -> Outcome {
    let mut out = Outcome::default();
    let bytes = sources
        .iter()
        .filter(|src| kind == Kind::Copy || !same_device(src, dest))
        // Lo que se va a omitir no cuenta, o el tiempo restante saldría de más.
        .filter(|src| policy != Conflict::Skip || conflicts(std::slice::from_ref(src), dest).is_empty())
        .map(|src| tree_size(src, &progress.cancel))
        .sum();
    progress.total.store(bytes, Relaxed);
    progress.bytes.store(bytes > 0, Relaxed);
    for src in sources {
        if progress.cancel.load(Relaxed) {
            break;
        }
        // Dos resultados de búsqueda pueden llamarse igual: que el segundo no pise al primero.
        let repeated = src.file_name().is_some_and(|name| out.created.contains(&dest.join(name)));
        let policy = if repeated { Conflict::KeepBoth } else { policy };
        if let Err(e) = transfer_one(kind, src, dest, policy, progress, &mut out)
            && !progress.cancel.load(Relaxed)
        {
            out.errors.push(describe(src, &e));
        }
    }
    out
}

pub fn describe(path: &Path, e: &io::Error) -> String {
    let reason = match e.kind() {
        io::ErrorKind::PermissionDenied => tr!("no tienes permiso").into(),
        io::ErrorKind::NotFound => tr!("ya no existe").into(),
        io::ErrorKind::AlreadyExists => tr!("ya existe un elemento con ese nombre").into(),
        io::ErrorKind::StorageFull => tr!("no queda espacio en el disco").into(),
        io::ErrorKind::ReadOnlyFilesystem => tr!("el disco es de solo lectura").into(),
        _ => e.to_string(),
    };
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    tr!("«{name}»: {reason}", name = name, reason = reason)
}

// --- Papelera (especificación freedesktop.org) ---

pub fn trash_files_dir() -> PathBuf {
    glib::user_data_dir().join("Trash/files")
}

/// Tipos de montaje sin archivos del usuario; tocar un `autofs` además lo montaría.
const VIRTUAL_FS: &[&str] = &[
    "autofs", "binfmt_misc", "bpf", "cgroup", "cgroup2", "configfs", "debugfs", "devpts", "devtmpfs", "efivarfs",
    "fuse.gvfsd-fuse", "fuse.portal", "fusectl", "hugetlbfs", "mqueue", "nsfs", "proc", "pstore", "ramfs",
    "securityfs", "squashfs", "sysfs", "tracefs",
];

/// Puntos de montaje de `/proc/self/mountinfo`, donde los espacios vienen como `\\040`.
fn mount_points(mountinfo: &str) -> Vec<PathBuf> {
    split_mounts(mountinfo).0
}

/// Dónde están `/proc`, `/sys` y similares: sus archivos no son archivos de verdad.
pub fn virtual_mounts() -> Vec<PathBuf> {
    split_mounts(&fs::read_to_string("/proc/self/mountinfo").unwrap_or_default()).1
}

/// Montajes con archivos de verdad y montajes virtuales.
fn split_mounts(mountinfo: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut real, mut fake) = (Vec::new(), Vec::new());
    for line in mountinfo.lines() {
        let Some((mount, source)) = line.split_once(" - ") else { continue };
        let (Some(fs), Some(point)) = (source.split(' ').next(), mount.split(' ').nth(4)) else { continue };
        if VIRTUAL_FS.contains(&fs) { &mut fake } else { &mut real }.push(octal_decode(point));
    }
    (real, fake)
}

/// Quita lo que ya va dentro de otro elemento de la lista: en una búsqueda se pueden elegir a la
/// vez una carpeta y un archivo suyo.
pub fn outermost(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let all: std::collections::HashSet<PathBuf> = paths.iter().cloned().collect();
    paths.into_iter().filter(|p| !p.ancestors().skip(1).any(|a| all.contains(a))).collect()
}

fn octal_decode(text: &str) -> PathBuf {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let code = tail.get(..3).and_then(|d| std::str::from_utf8(d).ok());
        match code.and_then(|d| u8::from_str_radix(d, 8).ok()) {
            Some(value) if byte == b'\\' => {
                out.push(value);
                rest = &tail[3..];
            }
            _ => {
                out.push(byte);
                rest = tail;
            }
        }
    }
    PathBuf::from(OsString::from_vec(out))
}

/// Carpetas `files` de todas las papeleras: la personal y la de cada disco, USB o red montados.
/// Puede esperar a un servidor de red, así que se llama desde un hilo de trabajo.
pub fn all_trash_dirs() -> Vec<PathBuf> {
    let uid = rustix::process::getuid().as_raw();
    let mut found = vec![trash_files_dir()];
    let mut seen: Vec<_> = fs::metadata(&found[0]).map(|m| (m.dev(), m.ino())).into_iter().collect();
    for top in mount_points(&fs::read_to_string("/proc/self/mountinfo").unwrap_or_default()) {
        for dir in [top.join(format!(".Trash-{uid}/files")), top.join(format!(".Trash/{uid}/files"))] {
            if trustworthy(&dir)
                && let Ok(meta) = fs::metadata(&dir)
                && !seen.contains(&(meta.dev(), meta.ino()))
            {
                seen.push((meta.dev(), meta.ino()));
                found.push(dir);
            }
        }
    }
    found
}

/// Un disco ajeno puede traer una papelera preparada: las carpetas tienen que ser de verdad, no
/// enlaces, y nuestras. No se mira si otros pueden escribir, porque en FAT siempre lo parece.
fn trustworthy(files: &Path) -> bool {
    let own = |dir: &Path| {
        fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == rustix::process::getuid().as_raw())
    };
    let Some(trash) = files.parent() else { return false };
    let info = trash.join("info");
    // `.Trash` es común a todos: sin el bit «sticky», cualquiera podría cambiar la nuestra.
    let shared = trash.parent().filter(|p| p.file_name().is_some_and(|n| n == ".Trash"));
    let shared_ok = shared.is_none_or(|dir| {
        fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.mode() & 0o1000 != 0)
    });
    shared_ok && own(trash) && own(files) && (own(&info) || !exists(&info))
}

/// Raíz del disco al que pertenece una papelera `files` que no es la personal.
fn trash_top(files: &Path) -> Option<&Path> {
    let uid = rustix::process::getuid().as_raw().to_string();
    if files.file_name()? != "files" {
        return None;
    }
    let trash = files.parent()?;
    let name = trash.file_name()?.to_str()?;
    if name.strip_prefix(".Trash-") == Some(&uid) {
        trash.parent()
    } else if name == uid && trash.parent()?.file_name()? == ".Trash" {
        trash.parent()?.parent()
    } else {
        None
    }
}

fn is_trash_dir(dir: &Path) -> bool {
    dir == trash_files_dir() || trash_top(dir).is_some()
}

/// ¿Está ya en alguna papelera, a cualquier profundidad?
pub fn is_trashed(path: &Path) -> bool {
    path.ancestors().skip(1).any(is_trash_dir)
}

/// ¿Es una papelera o una carpeta de dentro? Ahí no se copia ni se mueve sin más.
pub fn inside_trash(dir: &Path) -> bool {
    dir.ancestors().any(is_trash_dir)
}

fn info_path(trashed: &Path) -> Option<PathBuf> {
    let mut name = trashed.file_name()?.to_owned();
    name.push(".trashinfo");
    Some(trashed.parent()?.parent()?.join("info").join(name))
}

fn percent_decode(text: &str) -> PathBuf {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    PathBuf::from(OsString::from_vec(out))
}

/// Ubicación original según el `.trashinfo`. En los discos es relativa a la raíz del disco.
fn original_path(files: &Path, info: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(info).ok()?;
    let path = percent_decode(text.lines().find_map(|l| l.strip_prefix("Path="))?);
    if path.components().any(|c| c == std::path::Component::ParentDir) {
        return None;
    }
    match trash_top(files) {
        // Lo que dice un disco solo vale dentro de ese disco.
        Some(top) => Some(top.join(path)).filter(|p| p.starts_with(top)),
        None => path.is_absolute().then_some(path),
    }
}

/// ¿Queda `path` dentro de `top` una vez seguidos los enlaces de las carpetas que ya existen?
fn stays_inside(path: &Path, top: &Path) -> bool {
    let real = path.ancestors().skip(1).find(|a| exists(a)).and_then(|a| a.canonicalize().ok());
    matches!((real, top.canonicalize()), (Some(real), Ok(top)) if real.starts_with(&top))
}

/// Resuelve los enlaces de la carpeta, pero no el propio elemento, que puede no existir.
fn canonical_parent(path: &Path) -> Option<PathBuf> {
    Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
}

pub fn trash(paths: &[PathBuf]) -> Outcome {
    let mut out = Outcome::default();
    for path in paths {
        match gio::File::for_path(path).trash(gio::Cancellable::NONE) {
            Ok(()) => out.created.push(path.clone()),
            Err(e) => out.errors.push(tr!(
                "«{name}»: {reason}",
                name = path.file_name().unwrap_or_default().to_string_lossy(),
                reason = e.message()
            )),
        }
    }
    out
}

/// Devuelve un elemento de la papelera a su sitio, sin pisar lo que haya ahora.
pub fn restore(trashed: &Path) -> io::Result<PathBuf> {
    let info = info_path(trashed).ok_or_else(|| invalid(tr!("ruta no válida")))?;
    let files = trashed.parent().unwrap_or(trashed);
    let original = original_path(files, &info).ok_or_else(|| invalid(tr!("no se conoce su ubicación original")))?;
    if trash_top(files).is_some_and(|top| !stays_inside(&original, top)) {
        return Err(invalid(tr!("su ubicación original está fuera de su disco")));
    }
    if let Some(parent) = original.parent() {
        fs::create_dir_all(parent)?;
    }
    let target = unique_path(&original, is_real_dir(trashed), false);
    move_tree(trashed, &target, false, &Progress::default())?;
    let _ = fs::remove_file(info);
    Ok(target)
}

/// Localiza el elemento borrado más recientemente desde `original` en estas papeleras.
pub fn find_trashed(trashes: &[PathBuf], original: &Path) -> Option<PathBuf> {
    let wanted = canonical_parent(original);
    let mut best = None;
    for files in trashes {
        let Some(infos) = files.parent().and_then(|t| fs::read_dir(t.join("info")).ok()) else { continue };
        for info in infos.flatten() {
            let name = info.file_name();
            let Some(stem) = name.as_bytes().strip_suffix(b".trashinfo") else { continue };
            let Some(from) = original_path(files, &info.path()) else { continue };
            if from != original && (wanted.is_none() || canonical_parent(&from) != wanted) {
                continue;
            }
            let when = info.metadata().and_then(|m| m.modified()).ok();
            if best.as_ref().is_none_or(|(latest, _)| when > *latest) {
                best = Some((when, files.join(OsStr::from_bytes(stem))));
            }
        }
    }
    best.map(|(_, path)| path)
}

pub fn delete_forever(paths: &[PathBuf]) -> Outcome {
    let mut out = Outcome::default();
    for path in paths {
        match remove(path) {
            Ok(()) if path.parent().is_some_and(is_trash_dir) => {
                if let Some(info) = info_path(path) {
                    let _ = fs::remove_file(info);
                }
            }
            Ok(()) => {}
            Err(e) => out.errors.push(describe(path, &e)),
        }
    }
    out
}

/// Valida un nombre escrito por el usuario.
pub fn check_name(name: &str) -> Result<(), &'static str> {
    match name {
        "" => Err(tr!("Escribe un nombre.")),
        "." | ".." => Err(tr!("Ese nombre está reservado.")),
        n if n.contains('/') => Err(tr!("El nombre no puede contener «/».")),
        n if n.len() > 255 => Err(tr!("El nombre es demasiado largo.")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        _tmp: tempfile::TempDir,
        a: PathBuf,
        b: PathBuf,
    }

    fn env() -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        Env { _tmp: tmp, a, b }
    }

    fn put(path: &Path, text: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        path.to_owned()
    }

    fn run(kind: Kind, src: &Path, dest: &Path, policy: Conflict) -> Outcome {
        transfer(kind, &[src.to_owned()], dest, policy, &Progress::default())
    }

    fn text(path: PathBuf) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn copy_keeps_source_and_leaves_no_temporaries() {
        let e = env();
        put(&e.a.join("d/x.txt"), "hola");
        std::os::unix::fs::symlink("x.txt", e.a.join("d/link")).unwrap();
        let out = run(Kind::Copy, &e.a.join("d"), &e.b, Conflict::Skip);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(text(e.b.join("d/x.txt")), "hola");
        assert_eq!(fs::read_link(e.b.join("d/link")).unwrap(), Path::new("x.txt"));
        assert!(e.a.join("d/x.txt").exists());
        assert_eq!(fs::read_dir(e.b.join("d")).unwrap().count(), 2);
    }

    #[test]
    fn policies() {
        for kind in [Kind::Copy, Kind::Move] {
            let e = env();
            let src = put(&e.a.join("f.txt"), "nuevo");
            put(&e.b.join("f.txt"), "viejo");
            run(kind, &src, &e.b, Conflict::Skip);
            assert_eq!(text(e.b.join("f.txt")), "viejo");
            assert!(src.exists());
            run(kind, &src, &e.b, Conflict::KeepBoth);
            assert_eq!(text(e.b.join("f.txt")), "viejo");
            assert_eq!(text(e.b.join("f (2).txt")), "nuevo");
            let src = put(&src, "nuevo");
            let out = run(kind, &src, &e.b, Conflict::Replace);
            assert_eq!(text(e.b.join("f.txt")), "nuevo");
            assert!(out.moved.is_empty());
            assert_eq!(src.exists(), kind == Kind::Copy);
        }
    }

    #[test]
    fn replacing_folders_merges() {
        for kind in [Kind::Copy, Kind::Move] {
            let e = env();
            put(&e.a.join("d/new"), "1");
            put(&e.b.join("d/old"), "2");
            let out = run(kind, &e.a.join("d"), &e.b, Conflict::Replace);
            assert!(out.errors.is_empty(), "{:?}", out.errors);
            assert!(e.b.join("d/new").exists() && e.b.join("d/old").exists());
            assert_eq!(e.a.join("d").exists(), kind == Kind::Copy);
        }
    }

    #[test]
    fn progress_counts_what_is_copied() {
        let e = env();
        let sources = [put(&e.a.join("f"), "12345"), put(&e.a.join("d/g"), "123").parent().unwrap().to_owned()];
        put(&e.b.join("f"), "viejo");
        let progress = Progress::default();
        transfer(Kind::Copy, &sources, &e.b, Conflict::Skip, &progress);
        // «f» se omite: ni se copia ni se espera por él.
        assert_eq!((progress.total.load(Relaxed), progress.done.load(Relaxed)), (3, 3));
        assert!(progress.bytes.load(Relaxed));
        assert_eq!(progress.current(), "g");
    }

    #[test]
    fn file_never_replaces_folder() {
        for kind in [Kind::Copy, Kind::Move] {
            let e = env();
            let src = put(&e.a.join("x"), "archivo");
            put(&e.b.join("x/dentro"), "importante");
            assert_eq!(run(kind, &src, &e.b, Conflict::Replace).errors.len(), 1);
            assert!(src.exists() && e.b.join("x/dentro").exists());
        }
    }

    #[test]
    fn folder_into_itself_is_rejected() {
        let e = env();
        fs::create_dir(e.a.join("sub")).unwrap();
        for kind in [Kind::Copy, Kind::Move] {
            assert_eq!(run(kind, &e.a, &e.a.join("sub"), Conflict::Replace).errors.len(), 1);
        }
    }

    #[test]
    fn same_folder() {
        let e = env();
        let src = put(&e.a.join("f.tar.gz"), "x");
        run(Kind::Copy, &src, &e.a, Conflict::Replace);
        run(Kind::Copy, &src, &e.a, Conflict::Replace);
        assert!(e.a.join("f - copia.tar.gz").exists() && e.a.join("f - copia (2).tar.gz").exists());
        run(Kind::Move, &src, &e.a, Conflict::Replace);
        assert!(src.exists());
    }

    #[test]
    fn cancelled_copy_leaves_target_untouched() {
        let e = env();
        let src = put(&e.a.join("f"), "nuevo");
        put(&e.b.join("f"), "viejo");
        let progress = Progress::default();
        progress.cancel.store(true, Relaxed);
        assert!(copy_file(&src, &e.b.join("f"), true, &progress).is_err() || text(e.b.join("f")) == "nuevo");
        assert_eq!(fs::read_dir(&e.b).unwrap().count(), 1);
    }

    #[test]
    fn links_never_overwrite_and_can_be_undone() {
        let e = env();
        let file = put(&e.a.join("f.txt"), "x");
        put(&e.a.join("f - acceso directo.txt"), "importante");
        let out = link(&[file.clone(), e.b.clone(), e.a.join("no")]);
        let (first, second) = (e.a.join("f - acceso directo (2).txt"), e.b.with_file_name("b - acceso directo"));
        assert_eq!(out.created, [first.clone(), second.clone()]);
        assert_eq!(out.errors.len(), 1);
        assert_eq!(text(first.clone()), "x");
        assert_eq!(text(e.a.join("f - acceso directo.txt")), "importante");
        // Solo se quita lo que sigue siendo el enlace que se creó.
        fs::remove_file(&second).unwrap();
        put(&second, "otra cosa");
        let undone: Vec<_> = out.linked.iter().map(|(link, target)| unlink(link, target).is_ok()).collect();
        assert_eq!(undone, [true, false]);
        assert!(!exists(&first) && file.exists() && second.exists());
    }

    #[test]
    fn restore_from_trash() {
        let e = env();
        let trashed = put(&e.b.join("files/ñ.txt"), "x");
        let original = e.a.join("borrada/ñ.txt");
        let encoded = original.to_str().unwrap().replace('ñ', "%C3%B1");
        let info = put(&e.b.join("info/ñ.txt.trashinfo"), &format!("[Trash Info]\nPath={encoded}\n"));
        assert_eq!(restore(&trashed).unwrap(), original);
        assert!(original.exists() && !info.exists() && !trashed.exists());
    }

    #[test]
    fn trash_on_another_disk() {
        let e = env();
        let uid = rustix::process::getuid().as_raw();
        let trash = e.a.join(format!(".Trash-{uid}"));
        let files = trash.join("files");
        let trashed = put(&files.join("tema.mp3"), "x");
        let info = put(&trash.join("info/tema.mp3.trashinfo"), "[Trash Info]\nPath=discos/mi%20tema.mp3\n");
        let original = e.a.join("discos/mi tema.mp3");
        fs::create_dir(e.a.join("discos")).unwrap();
        assert!(is_trashed(&trashed) && !is_trashed(&original) && !is_trashed(&files));
        assert!(inside_trash(&files) && inside_trash(&files.join("x")) && !inside_trash(&original));

        // También si se llegó a la carpeta por un enlace.
        let link = e.b.join("enlace");
        std::os::unix::fs::symlink(&e.a, &link).unwrap();
        for from in [original.clone(), link.join("discos/mi tema.mp3")] {
            assert_eq!(find_trashed(std::slice::from_ref(&files), &from), Some(trashed.clone()));
        }
        assert_eq!(restore(&trashed).unwrap(), original);
        assert!(original.exists() && !info.exists());

        let bad = put(&files.join("malo"), "x");
        put(&trash.join("info/malo.trashinfo"), "Path=../fuera\n");
        assert!(restore(&bad).is_err() && bad.exists());
        assert!(delete_forever(&[bad]).errors.is_empty() && !trash.join("info/malo.trashinfo").exists());
    }

    #[test]
    fn a_disk_cannot_restore_outside_itself() {
        let e = env();
        let trash = e.a.join(format!(".Trash-{}", rustix::process::getuid().as_raw()));
        let bad = put(&trash.join("files/malo"), "x");
        std::os::unix::fs::symlink(&e.b, e.a.join("enlace")).unwrap();
        for path in [e.b.join("malo").to_str().unwrap(), "enlace/malo", "enlace/nueva/malo", "a/../../b/malo"] {
            put(&trash.join("info/malo.trashinfo"), &format!("Path={path}\n"));
            assert!(restore(&bad).is_err() && bad.exists(), "{path}");
        }
        assert_eq!(fs::read_dir(&e.b).unwrap().count(), 0);
        // Una ruta absoluta de su propio disco sí vale.
        let good = e.a.join("nueva/bueno");
        put(&trash.join("info/malo.trashinfo"), &format!("Path={}\n", good.display()));
        assert_eq!(restore(&bad).unwrap(), good);
    }

    #[test]
    fn planted_trash_folders() {
        let e = env();
        let uid = rustix::process::getuid().as_raw().to_string();
        let files = e.a.join(format!(".Trash-{uid}/files"));
        fs::create_dir_all(&files).unwrap();
        assert!(trustworthy(&files));
        std::os::unix::fs::symlink(&e.b, files.with_file_name("info")).unwrap();
        assert!(!trustworthy(&files));
        fs::remove_file(files.with_file_name("info")).unwrap();
        fs::remove_dir(&files).unwrap();
        std::os::unix::fs::symlink(&e.b, &files).unwrap();
        assert!(!trustworthy(&files));

        let shared = e.a.join(".Trash");
        let files = shared.join(uid).join("files");
        fs::create_dir_all(&files).unwrap();
        assert!(!trustworthy(&files));
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(trustworthy(&files));
    }

    /// Alguien cambia sin parar una carpeta por un enlace mientras se copia y se borra.
    #[test]
    fn swapped_folders() {
        let e = env();
        let secret = e.b.join("secreto");
        put(&secret.join("clave"), "privado");
        let (tree, spare) = (e.a.join("d/dentro"), e.a.join("guardada"));
        put(&tree.join("clave"), "publico");
        let link = e.a.join("enlace");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(Relaxed) {
                    let _ = fs::rename(&tree, &spare);
                    let _ = fs::rename(&link, &tree);
                    let _ = fs::rename(&tree, &link);
                    let _ = fs::rename(&spare, &tree);
                }
            });
            // Las comprobaciones, al final: un fallo aquí dejaría al otro hilo girando para siempre.
            let mut leaks = 0;
            for n in 0..1500 {
                let out = e.b.join(format!("copia{n}"));
                let _ = copy_tree(&e.a.join("d"), &out, false, &Progress::default());
                let copied = out.join("dentro");
                if is_real_dir(&copied) && fs::read_to_string(copied.join("clave")).is_ok_and(|t| t != "publico") {
                    leaks += 1;
                }
                // Al borrar tampoco se sale: `dentro` puede ser un enlace al secreto.
                let _ = remove(&out);
            }
            stop.store(true, Relaxed);
            assert_eq!(leaks, 0);
        });
        assert_eq!(text(secret.join("clave")), "privado");
    }

    #[test]
    fn special_files_do_not_block() {
        let e = env();
        let pipe = e.a.join("tuberia");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        assert!(copy_file(&pipe, &e.b.join("x"), false, &Progress::default()).is_err());
        assert!(copy_tree(Path::new("/dev/null"), &e.b.join("x"), false, &Progress::default()).is_err());
        let link = e.a.join("enlace");
        std::os::unix::fs::symlink("/etc/hostname", &link).unwrap();
        assert!(copy_file(&link, &e.b.join("x"), false, &Progress::default()).is_err());
        assert_eq!(fs::read_dir(&e.b).unwrap().count(), 0);
    }

    #[test]
    fn hostile_names() {
        let e = env();
        for name in ["-rf", "--", "a\nb", "$(touch x)", "`id`;", "%s%n", "* ?", " ", "...", "\u{202e}gpj.exe"] {
            put(&e.a.join("d").join(name), name);
        }
        fs::write(e.a.join("d").join(OsStr::from_bytes(b"\xff\xfe")), "x").unwrap();
        run(Kind::Copy, &e.a.join("d"), &e.b, Conflict::Skip);
        assert_eq!(fs::read_dir(e.b.join("d")).unwrap().count(), 11);
        assert_eq!(text(e.b.join("d/-rf")), "-rf");
        run(Kind::Move, &e.b.join("d/-rf"), &e.b, Conflict::Skip);
        assert_eq!(text(e.b.join("-rf")), "-rf");
        let all = fs::read_dir(e.b.join("d")).unwrap().map(|f| f.unwrap().path()).collect::<Vec<_>>();
        assert!(delete_forever(&all).errors.is_empty());
        assert_eq!(fs::read_dir(e.a.join("d")).unwrap().count(), 11);
    }

    #[test]
    fn copies_drop_special_bits() {
        let e = env();
        let program = put(&e.a.join("d/prog"), "x");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o6755)).unwrap();
        fs::set_permissions(e.a.join("d"), fs::Permissions::from_mode(0o2750)).unwrap();
        run(Kind::Copy, &e.a.join("d"), &e.b, Conflict::Skip);
        let mode = |p: &str| fs::metadata(e.b.join(p)).unwrap().mode() & 0o7777;
        assert_eq!((mode("d"), mode("d/prog")), (0o750, 0o755));
    }

    /// Ida y vuelta en un disco real: `VENTANAL_TEST_DIR=/ruta cargo test -- --ignored`.
    #[test]
    #[ignore = "necesita un disco aparte"]
    fn trash_round_trip_on_real_disk() {
        let dir = PathBuf::from(std::env::var_os("VENTANAL_TEST_DIR").expect("define VENTANAL_TEST_DIR"));
        let file = put(&dir.join(format!("ventanal-prueba-{}.txt", std::process::id())), "x");
        let out = trash(std::slice::from_ref(&file));
        assert!(out.errors.is_empty() && !exists(&file), "{out:?}");
        let trashed = find_trashed(&all_trash_dirs(), &file).expect("no aparece en ninguna papelera");
        assert_eq!(restore(&trashed).unwrap(), file);
        assert!(file.exists() && !trashed.exists());
        remove(&file).unwrap();
    }

    #[test]
    fn same_name_twice_in_a_batch_never_overwrites() {
        for (kind, policy) in [(Kind::Move, Conflict::Replace), (Kind::Copy, Conflict::Skip)] {
            let tmp = tempfile::tempdir().unwrap();
            let dest = tmp.path().join("dest");
            fs::create_dir(&dest).unwrap();
            let sources = ["a", "b"].map(|d| {
                fs::create_dir(tmp.path().join(d)).unwrap();
                let file = tmp.path().join(d).join("nota.txt");
                fs::write(&file, d).unwrap();
                file
            });
            let out = transfer(kind, &sources, &dest, policy, &Progress::default());
            assert!(out.errors.is_empty());
            let mut texts: Vec<_> =
                fs::read_dir(&dest).unwrap().map(|f| fs::read_to_string(f.unwrap().path()).unwrap()).collect();
            texts.sort();
            assert_eq!(texts, ["a", "b"]);
        }
    }

    #[test]
    fn nested_selection() {
        let list = ["/a", "/a/b/c", "/ab", "/x/y"].map(PathBuf::from).to_vec();
        assert_eq!(outermost(list), ["/a", "/ab", "/x/y"].map(PathBuf::from));
    }

    #[test]
    fn mounts() {
        let info = "36 25 0:31 / /home/yo/Mi\\040M\u{fa}sica rw - cifs //s/m rw\n1 2 0:3 / /proc rw - proc proc rw\n";
        assert_eq!(mount_points(info), [Path::new("/home/yo/Mi Música")]);
        assert_eq!(octal_decode("/a\\303\\272\\"), Path::new("/aú\\"));
    }

    #[test]
    fn names() {
        assert_eq!(stem_chars("año.txt", false), 3);
        assert_eq!(stem_chars(".bashrc", false), 7);
        assert_eq!(stem_chars("v1.2", true), 4);
        assert_eq!(percent_decode("/a%20b%"), Path::new("/a b%"));
        assert!(check_name("a/b").is_err() && check_name("..").is_err() && check_name("a b").is_ok());
    }
}
