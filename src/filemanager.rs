//! Servicio D-Bus `org.freedesktop.FileManager1`: el «Mostrar en carpeta» de navegadores,
//! clientes de correo, etc.

use crate::window::Window;
use gtk::{gio, prelude::*};
use std::path::{Path, PathBuf};

const NAME: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";
const XML: &str = r#"<node><interface name="org.freedesktop.FileManager1">
  <method name="ShowFolders"><arg type="as" name="URIs" direction="in"/><arg type="s" name="StartupId" direction="in"/></method>
  <method name="ShowItems"><arg type="as" name="URIs" direction="in"/><arg type="s" name="StartupId" direction="in"/></method>
  <method name="ShowItemProperties"><arg type="as" name="URIs" direction="in"/><arg type="s" name="StartupId" direction="in"/></method>
</interface></node>"#;

/// Se llama al arrancar la instancia principal. Sin bus de sesión, simplemente no hay servicio.
pub fn register(app: &adw::Application) {
    let Some(connection) = app.dbus_connection() else { return };
    let node = gio::DBusNodeInfo::for_xml(XML).expect("XML válido");
    let interface = node.lookup_interface(NAME).expect("interfaz declarada arriba");
    let weak = app.downgrade();
    let registered = connection
        .register_object(PATH, &interface)
        .method_call(move |_, _, _, _, method, args, invocation| {
            let parsed = args.get::<(Vec<String>, String)>();
            let (Some((uris, startup_id)), Some(app)) = (parsed, weak.upgrade()) else {
                return invocation.return_error(gio::DBusError::InvalidArgs, "argumentos no válidos");
            };
            // Se contesta ya: quien llama no tiene que esperar a que se dibuje la ventana.
            invocation.return_value(None);
            let paths = local_paths(&uris);
            if paths.is_empty() {
                return;
            }
            let folders = if method == "ShowFolders" {
                paths.into_iter().map(|p| (existing_folder(&p), Vec::new())).collect()
            } else {
                by_folder(paths)
            };
            Window::show(&app, folders, &startup_id, method == "ShowItemProperties");
        })
        .build();
    if let Err(e) = registered {
        return eprintln!("«Mostrar en carpeta» no disponible: {e}");
    }
    // REPLACE solo surte efecto si el dueño actual lo permite; si no, queda en cola.
    let flags = gio::BusNameOwnerFlags::ALLOW_REPLACEMENT | gio::BusNameOwnerFlags::REPLACE;
    gio::bus_own_name_on_connection(&connection, NAME, flags, |_, _| {}, |_, _| {});
}

fn local_paths(uris: &[String]) -> Vec<PathBuf> {
    uris.iter()
        .filter_map(|uri| gio::File::for_uri(uri).path())
        // «file:///a/b/» → «/a/b», para que coincida con las entradas de la carpeta.
        .map(|path| path.components().collect())
        .collect()
}

/// La carpeta, o la más cercana que siga existiendo.
fn existing_folder(path: &Path) -> PathBuf {
    path.ancestors().find(|p| p.is_dir()).unwrap_or(Path::new("/")).to_owned()
}

/// Agrupa por carpeta los elementos que hay que seleccionar, conservando el orden.
fn by_folder(paths: Vec<PathBuf>) -> Vec<(PathBuf, Vec<PathBuf>)> {
    let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for path in paths {
        let folder = existing_folder(path.parent().unwrap_or(&path));
        match groups.iter_mut().find(|(f, _)| *f == folder) {
            Some((_, items)) => items.push(path),
            None => groups.push((folder, vec![path])),
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_items_and_survives_missing_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a b"), tmp.path().join("ñ"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let uri = |p: PathBuf| gio::File::for_path(p).uri().to_string();
        let uris = [uri(a.join("1")), uri(b.join("2")), uri(a.join("3")), "https://example.com/x".into()];
        let paths = local_paths(&uris);
        assert_eq!(paths.len(), 3);
        let expected = vec![(a.clone(), vec![a.join("1"), a.join("3")]), (b.clone(), vec![b.join("2")])];
        assert_eq!(by_folder(paths), expected);
        assert_eq!(existing_folder(&a.join("borrada/x")), a);
        assert_eq!(local_paths(&[format!("{}/", uri(a.clone()))]), [a]);
    }

    #[test]
    fn interface_is_valid() {
        let node = gio::DBusNodeInfo::for_xml(XML).unwrap();
        assert!(node.lookup_interface(NAME).unwrap().lookup_method("ShowItems").is_some());
    }
}
