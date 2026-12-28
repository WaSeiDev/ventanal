//! Plantillas: los archivos de la carpeta Plantillas del usuario, que «Nuevo» ofrece copiar.

use crate::entry::{self, Entry};
use crate::ops;
use crate::tr;
use gtk::glib;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// La carpeta Plantillas del escritorio. Puede no existir todavía.
pub fn folder() -> PathBuf {
    let home = glib::home_dir();
    glib::user_special_dir(glib::UserDirectory::Templates)
        // Un directorio XDG sin configurar apunta al propio $HOME, que no son plantillas.
        .filter(|dir| dir.components().ne(home.components()))
        .unwrap_or_else(|| home.join(tr!("Plantillas")))
}

pub fn all(folder: &Path) -> Vec<Entry> {
    let mut found = entry::scan(folder).unwrap_or_default();
    found.retain(|e| !e.is_dir && !e.hidden);
    found.sort_by_cached_key(|e| glib::FilenameCollationKey::from(e.name.to_lowercase()));
    found
}

/// Crea `target` a partir de una plantilla, sin pisar nada.
pub fn create(template: &Path, target: &Path, progress: &ops::Progress) -> io::Result<()> {
    // Si es un enlace, se copia el archivo: copiando el enlace, al escribir en el documento nuevo
    // se cambiaría la plantilla.
    ops::copy_file(&template.canonicalize()?, target, false, progress)?;
    // Es un documento de ahora y se va a escribir en él, aunque la plantilla sea antigua o de solo
    // lectura. FAT y algunas redes no lo guardan: no es motivo para fallar.
    if let Ok(meta) = fs::metadata(target) {
        let _ = fs::set_permissions(target, fs::Permissions::from_mode(meta.permissions().mode() | 0o200));
    }
    let _ = fs::File::options().write(true).open(target).and_then(|f| f.set_modified(SystemTime::now()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_visible_files_in_natural_order() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["Informe 10.odt", "Informe 2.odt", ".oculta"] {
            fs::write(tmp.path().join(name), "").unwrap();
        }
        fs::create_dir(tmp.path().join("Carpeta")).unwrap();
        let names: Vec<String> = all(tmp.path()).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["Informe 2.odt", "Informe 10.odt"]);
        assert!(all(&tmp.path().join("no existe")).is_empty());
    }

    #[test]
    fn the_new_document_is_independent() {
        let tmp = tempfile::tempdir().unwrap();
        let (real, template, new) = (tmp.path().join("real"), tmp.path().join("p.txt"), tmp.path().join("n.txt"));
        fs::write(&real, "hola").unwrap();
        fs::File::open(&real).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o444)).unwrap();
        std::os::unix::fs::symlink(&real, &template).unwrap();
        create(&template, &new, &ops::Progress::default()).unwrap();
        fs::write(&new, "adiós").unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), "hola");
        assert!(fs::metadata(&new).unwrap().modified().unwrap() > SystemTime::UNIX_EPOCH);
        let again = create(&template, &new, &ops::Progress::default());
        assert_eq!(again.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&new).unwrap(), "adiós");
    }
}
