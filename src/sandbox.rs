//! Lectura de archivos ajenos en un proceso encerrado con `bwrap`.
//!
//! Las miniaturas se generan solas al entrar en una carpeta, así que un archivo manipulado podría
//! atacar al programa que lo lee sin que nadie lo abra. Aquí ese programa no tiene red, no ve más
//! archivo que ese y no puede escribir en ningún sitio: solo devuelve píxeles por una tubería.

use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk::glib;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PIXELS: i64 = 250_000_000;
/// Lo máximo que se acepta de vuelta: una imagen de 8000 × 8000.
const MAX_OUTPUT: usize = 256 << 20;
/// Primer argumento con el que Ventanal se llama a sí mismo para decodificar.
const WORKER: &str = "--decodificar";
const MAGIC: &[u8; 8] = b"VENTANAL";
const HEADER: usize = MAGIC.len() + 5 * 4;

/// Dónde ve el generador el archivo de salida.
pub const OUTPUT: &str = "/tmp/salida.png";

/// Dónde ve el generador el archivo de entrada. No conoce ni su nombre ni su carpeta.
pub fn input(path: &Path) -> String {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    let plain = !ext.is_empty() && ext.len() <= 10 && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    if plain { format!("/entrada/archivo.{ext}") } else { "/entrada/archivo".into() }
}

/// `None` si no hay `bwrap` o el sistema no lo permite. Entonces no se lee nada: es preferible
/// quedarse sin miniaturas a generarlas sin protección.
static CAGE: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    let bwrap = glib::find_program_in_path("bwrap")?;
    let status = cage(&bwrap).args(["--", "true"]).stdin(Stdio::null()).stdout(Stdio::null()).status();
    if status.is_ok_and(|s| s.success()) {
        return Some(bwrap);
    }
    eprintln!("bwrap no funciona en este sistema: no habrá miniaturas ni vista previa de imágenes");
    None
});

fn cage(bwrap: &Path) -> Command {
    let mut command = Command::new(bwrap);
    command.args(["--unshare-all", "--die-with-parent", "--new-session", "--clearenv"]);
    command.args(["--setenv", "PATH", "/usr/bin", "--setenv", "HOME", "/tmp", "--setenv", "LC_ALL", "C.UTF-8"]);
    command.args(["--ro-bind", "/usr", "/usr", "--proc", "/proc", "--dev", "/dev"]);
    // Enlaces a /usr en casi todas las distribuciones; carpetas de verdad en alguna.
    for dir in ["/bin", "/lib", "/lib64"] {
        match std::fs::read_link(dir) {
            Ok(to) => command.arg("--symlink").arg(to).arg(dir),
            Err(_) => command.args(["--ro-bind-try", dir, dir]),
        };
    }
    // Lo justo para encontrar bibliotecas y tipos de letra.
    for path in ["/etc/ld.so.cache", "/etc/fonts", "/etc/alternatives", "/var/cache/fontconfig"] {
        command.args(["--ro-bind-try", path, path]);
    }
    // El límite evita que un archivo pequeño llene la memoria al escribir temporales.
    command.args(["--size", "268435456", "--tmpfs", "/tmp", "--chdir", "/tmp"]);
    command
}

pub fn available() -> bool {
    CAGE.is_some()
}

/// Lo que no es `/tmp` también está en memoria: si se pudiera escribir ahí, no habría límite.
const SEAL: [&str; 5] = ["--remount-ro", "/dev", "--remount-ro", "/", "--"];

/// Ejecuta `args` encerrado, con `path` a la vista en `input(path)`, y devuelve lo que escriba.
pub fn output(path: &Path, args: &[OsString], cancel: &AtomicBool) -> Option<Vec<u8>> {
    let mut command = cage(CAGE.as_deref()?);
    command.arg("--ro-bind").arg(path).arg(input(path)).args(SEAL).args(args);
    run(&mut command, cancel)
}

/// Dónde ve un programa la única carpeta en la que puede escribir.
pub const WRITABLE: &str = "/salida";

/// Orden para ejecutar `program` encerrado. Solo ve lo que hay en `read` (ruta de verdad y ruta
/// dentro del encierro) y solo puede escribir en `write`, que ve como `WRITABLE`.
pub fn confine(program: &str, read: &[(PathBuf, PathBuf)], write: &Path) -> Option<Command> {
    let mut command = cage(CAGE.as_deref()?);
    for (from, to) in read {
        command.arg("--ro-bind").arg(from).arg(to);
    }
    command.arg("--bind").arg(write).arg(WRITABLE).args(SEAL).arg(program);
    Some(command)
}

/// Imagen ya reducida, con filas sin relleno, y las dimensiones que tenía.
pub struct Picture {
    pub pixbuf: Pixbuf,
    pub original: (i32, i32),
}

/// Lee `path` como imagen o, si se indica, lo que `generator` deje en `OUTPUT`.
pub fn picture(path: &Path, size: (i32, i32), generator: &[OsString], cancel: &AtomicBool) -> Option<Picture> {
    let program = "/ventanal";
    let mut command = cage(CAGE.as_deref()?);
    command.arg("--ro-bind").arg(path).arg(input(path)).arg("--ro-bind").arg(own_program()?).arg(program);
    command.args(SEAL).arg(program);
    // En los tests el programa es el de los tests, y hace de decodificador uno de ellos.
    #[cfg(test)]
    command.args(["sandbox::tests::worker", "--exact", "--nocapture", "--"]);
    command.args([WORKER, &size.0.to_string(), &size.1.to_string(), &input(path)]).args(generator);
    parse(&run(&mut command, cancel)?, size)
}

/// Si se reinstala Ventanal estando abierto, el sistema da el nombre viejo con una coletilla.
fn own_program() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = exe.to_str().and_then(|e| e.strip_suffix(" (deleted)")).map(PathBuf::from);
    name.or(Some(exe))
}

/// La respuesta viene de un proceso que puede estar en manos de un atacante: se comprueba todo.
fn parse(reply: &[u8], (max_width, max_height): (i32, i32)) -> Option<Picture> {
    // En los tests hay texto delante.
    let start = if cfg!(test) { reply.windows(MAGIC.len()).position(|w| w == MAGIC)? } else { 0 };
    let reply = reply.get(start..)?;
    let header = reply.get(..HEADER)?.strip_prefix(MAGIC)?;
    let mut numbers = header.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b));
    let mut next = || numbers.next();
    let (width, height, channels, original) = (next()?, next()?, next()?, (next()?, next()?));
    let sane = (1..=max_width).contains(&width) && (1..=max_height).contains(&height) && matches!(channels, 3 | 4);
    if !sane || original.0 < 1 || original.1 < 1 {
        return None;
    }
    let stride = width.checked_mul(channels)?;
    let pixels = &reply[HEADER..];
    if pixels.len() != (stride as usize).checked_mul(height as usize)? {
        return None;
    }
    let bytes = glib::Bytes::from(pixels);
    let pixbuf = Pixbuf::from_bytes(&bytes, Colorspace::Rgb, channels == 4, 8, width, height, stride);
    Some(Picture { pixbuf, original })
}

/// Lee la salida del proceso; si se atasca, se pasa de tamaño o ya no hace falta, lo mata.
fn run(command: &mut Command, cancel: &AtomicBool) -> Option<Vec<u8>> {
    let mut child =
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let stdout = child.stdout.take()?;
    let start = Instant::now();
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut data = Vec::new();
            let read = stdout.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut data);
            (read.is_ok() && data.len() <= MAX_OUTPUT).then_some(data)
        });
        let ok = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if start.elapsed() < TIMEOUT && !cancel.load(Relaxed) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
            }
        };
        reader.join().ok().flatten().filter(|_| ok)
    })
}

// --- Dentro del encierro ---

/// Si Ventanal se ha arrancado para decodificar, lo hace y devuelve `true`.
pub fn worker() -> bool {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let args = if cfg!(test) {
        args.iter().position(|a| a == WORKER).map_or(&[][..], |i| &args[i..])
    } else {
        &args[..]
    };
    let [first, width, height, file, generator @ ..] = args else { return false };
    if first != WORKER {
        return false;
    }
    let number = |n: &OsString| n.to_str().and_then(|n| n.parse().ok()).unwrap_or(1);
    let done = decode(Path::new(file), (number(width), number(height)), generator);
    std::process::exit(if done.is_some() { 0 } else { 1 })
}

fn decode(file: &Path, size: (i32, i32), generator: &[OsString]) -> Option<()> {
    let picture = if let [program, args @ ..] = generator {
        let quiet = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        quiet.ok().filter(|s| s.success())?;
        load(Path::new(OUTPUT), size)?
    } else {
        load(file, size)?
    };
    let Picture { pixbuf, original } = picture;
    let (width, height, channels) = (pixbuf.width(), pixbuf.height(), pixbuf.n_channels());
    let mut reply = MAGIC.to_vec();
    for number in [width, height, channels, original.0, original.1] {
        reply.extend(number.to_le_bytes());
    }
    let pixels = pixbuf.read_pixel_bytes();
    for row in pixels.chunks(pixbuf.rowstride() as usize).take(height as usize) {
        reply.extend(row.get(..(width * channels) as usize)?);
    }
    std::io::stdout().write_all(&reply).ok()
}

/// Carga una imagen reducida, sin ampliarla (salvo las vectoriales) y con la orientación de la
/// cámara aplicada.
fn load(path: &Path, (max_width, max_height): (i32, i32)) -> Option<Picture> {
    let (format, width, height) = Pixbuf::file_info(path)?;
    if i64::from(width) * i64::from(height) > MAX_PIXELS {
        return None;
    }
    let pixbuf = if width > max_width || height > max_height || format.is_scalable() {
        Pixbuf::from_file_at_scale(path, max_width, max_height, true).ok()?
    } else {
        Pixbuf::from_file(path).ok()?
    };
    let pixbuf = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    let turned = (width > height) != (pixbuf.width() > pixbuf.height()) && pixbuf.width() != pixbuf.height();
    let original = if turned { (height, width) } else { (width, height) };
    (pixbuf.colorspace() == Colorspace::Rgb && pixbuf.bits_per_sample() == 8).then_some(Picture { pixbuf, original })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    static GO: AtomicBool = AtomicBool::new(false);

    /// No prueba nada por sí mismo: es el decodificador que usan los demás tests.
    #[test]
    fn worker() {
        super::worker();
    }

    fn sh(path: &Path, script: &str) -> Option<String> {
        let args = ["sh", "-c", script, "sh", &input(path)].map(OsString::from);
        output(path, &args, &GO).map(|o| String::from_utf8_lossy(&o).trim().to_owned())
    }

    fn sample(dir: &Path, name: &str, width: i32, height: i32) -> PathBuf {
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, width, height).unwrap();
        pixbuf.fill(0x3366_99ff);
        let path = dir.join(name);
        pixbuf.savev(&path, "png", &[]).unwrap();
        path
    }

    /// Lo que podría hacer un archivo que se adueñara del generador.
    #[test]
    fn a_hijacked_generator_gets_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (file, secret) = (tmp.path().join("a.txt"), tmp.path().join("secreto"));
        fs::write(&file, "visible").unwrap();
        fs::write(&secret, "privado").unwrap();
        assert_eq!(sh(&file, "cat \"$1\"").unwrap(), "visible");
        // Ni otros archivos, ni tu carpeta, ni la sesión.
        assert_eq!(sh(&file, &format!("cat '{}' 2>/dev/null; echo fin", secret.display())).unwrap(), "fin");
        assert_eq!(sh(&file, "ls -d /home/* /run/user /root /etc/passwd 2>/dev/null; echo fin").unwrap(), "fin");
        assert_eq!(sh(&file, "echo \"$DBUS_SESSION_BUS_ADDRESS$WAYLAND_DISPLAY$DISPLAY$HOME\"").unwrap(), "/tmp");
        // Solo la interfaz de red interna.
        assert_eq!(sh(&file, "tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' '").unwrap(), "lo");
        // Ni modificar el archivo ni el sistema.
        let writes = "for f in \"$1\" /x /dev/x /dev/shm/x /entrada/x /usr/x /usr/bin/true; do (echo mal > \"$f\") 2>/dev/null && echo \"$f\"; done; echo fin";
        assert_eq!(sh(&file, writes).unwrap(), "fin");
        assert_eq!(fs::read_to_string(&file).unwrap(), "visible");
        // Ni ver los demás procesos.
        assert!(sh(&file, "ls -d /proc/[0-9]* | wc -l").unwrap().parse::<u32>().unwrap() < 8);
    }

    /// Lo mismo, con un programa que tiene dónde escribir.
    #[test]
    fn a_hijacked_extractor_only_writes_in_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (input, out) = (tmp.path().join("a.zip"), tmp.path().join("fuera/dentro"));
        fs::create_dir_all(&out).unwrap();
        fs::write(&input, "original").unwrap();
        fs::write(tmp.path().join("fuera/mio"), "intacto").unwrap();
        let script = "echo bien > /salida/x; ln -s ../mio /salida/enlace; \
            for f in /entrada/a.zip /entrada/y /salida/../mio /salida/enlace /y /usr/y; do (echo mal > $f) 2>/dev/null; done; \
            ls /home /run 2>/dev/null; tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' '";
        let mut command = confine("sh", &[(input.clone(), "/entrada/a.zip".into())], &out).unwrap();
        let output = command.args(["-c", script]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "lo");
        assert_eq!(fs::read_to_string(out.join("x")).unwrap(), "bien\n");
        assert_eq!(fs::read_to_string(&input).unwrap(), "original");
        assert_eq!(fs::read_to_string(tmp.path().join("fuera/mio")).unwrap(), "intacto");
        assert_eq!(fs::read_dir(tmp.path().join("fuera")).unwrap().count(), 2);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
    }

    #[test]
    fn stuck_failing_or_endless_generators() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a");
        fs::write(&file, "x").unwrap();
        assert_eq!(sh(&file, "echo sí; exit 3"), None);
        let start = Instant::now();
        assert!(output(&file, &["sleep", "10"].map(OsString::from), &AtomicBool::new(true)).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
        // Más temporales de los permitidos, y más salida de la permitida.
        assert_eq!(sh(&file, "head -c 300M /dev/zero > /tmp/x 2>/dev/null; stat -c %s /tmp/x").unwrap(), "268435456");
        assert_eq!(sh(&file, "head -c 300M /dev/zero"), None);
    }

    #[test]
    fn pictures() {
        let tmp = tempfile::tempdir().unwrap();
        let get = |path: &Path, generator: &[&str]| {
            let generator: Vec<OsString> = generator.iter().map(Into::into).collect();
            picture(path, (128, 128), &generator, &GO).map(|p| (p.pixbuf.width(), p.pixbuf.height(), p.original))
        };
        let big = sample(tmp.path(), "-grande \n;$(id).png", 1000, 500);
        assert_eq!(get(&big, &[]), Some((128, 64, (1000, 500))));
        assert_eq!(get(&sample(tmp.path(), "a.png", 21, 10), &[]), Some((21, 10, (21, 10))));
        assert_eq!(get(&big, &["cp", &input(&big), OUTPUT]), Some((128, 64, (1000, 500))));
        assert_eq!(get(&big, &["false"]), None);
        assert_eq!(get(&big, &["true"]), None, "no ha dejado nada");
        // Un enlace en la salida no lleva a ninguna parte.
        assert_eq!(get(&big, &["ln", "-s", big.to_str().unwrap(), OUTPUT]), None);
    }

    /// Imágenes rotas de muchas maneras: puede no haber miniatura, pero nada más.
    #[test]
    fn broken_pictures() {
        let tmp = tempfile::tempdir().unwrap();
        let good = fs::read(sample(tmp.path(), "a.png", 300, 300)).unwrap();
        let path = tmp.path().join("rota.png");
        let mut seed = 12345u32;
        for round in 0..12 {
            let mut bad = good.clone();
            for _ in 0..=round {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = seed as usize % bad.len();
                bad[at] ^= (seed >> 24) as u8 | 1;
            }
            bad.truncate(good.len() - round * good.len() / 14);
            fs::write(&path, bad).unwrap();
            if let Some(p) = picture(&path, (64, 64), &[], &GO) {
                assert!(p.pixbuf.width() <= 64 && p.pixbuf.height() <= 64);
            }
        }
    }

    #[test]
    fn lying_replies() {
        let reply = |numbers: [i32; 5], pixels: usize| {
            let mut all = MAGIC.to_vec();
            numbers.iter().for_each(|n| all.extend(n.to_le_bytes()));
            all.resize(all.len() + pixels, 7);
            parse(&all, (100, i32::MAX)).is_some()
        };
        assert!(reply([10, 5, 3, 10, 5], 150));
        assert!(!reply([10, 5, 3, 10, 5], 149) && !reply([10, 5, 3, 10, 5], 151));
        assert!(!reply([101, 1, 3, 1, 1], 303) && !reply([0, 5, 3, 1, 1], 0) && !reply([-1, -1, 4, 1, 1], 4));
        assert!(!reply([10, 5, 1, 1, 1], 50) && !reply([10, 5, 3, 0, 5], 150));
        assert!(!reply([100, i32::MAX, 4, 1, 1], 400));
        assert!(parse(b"VENTANAL", (9, 9)).is_none() && parse(b"", (9, 9)).is_none());
    }
}
