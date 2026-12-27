//! Renombrar varios elementos a la vez: calcular los nombres nuevos, comprobarlos y aplicarlos.

use crate::ops::{self, Outcome};
use crate::tr;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Un elemento elegido: dónde está, cómo se llama y si es una carpeta.
#[derive(Clone)]
pub struct Item {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

pub enum Rule {
    /// Distingue mayúsculas. Sin `extension`, la extensión no se toca.
    Replace { find: String, with: String, extension: bool },
    /// «Foto (1).jpg», «Foto (2).png»… Cada uno conserva su extensión.
    Number { base: String },
}

/// (nombre, extensión con su punto)
fn split(item: &Item) -> (&str, &str) {
    let stem = ops::stem_chars(&item.name, item.is_dir) as usize;
    let cut = item.name.char_indices().nth(stem).map_or(item.name.len(), |(i, _)| i);
    item.name.split_at(cut)
}

/// El nombre nuevo de cada elemento, en el mismo orden.
pub fn names(items: &[Item], rule: &Rule) -> Vec<String> {
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let (stem, ext) = split(item);
            match rule {
                Rule::Replace { find, .. } if find.is_empty() => item.name.clone(),
                Rule::Replace { find, with, extension: true } => item.name.replace(find, with),
                Rule::Replace { find, with, extension: false } => stem.replace(find, with) + ext,
                Rule::Number { base } if base.is_empty() => item.name.clone(),
                Rule::Number { base } => format!("{base} ({}){ext}", i + 1),
            }
        })
        .collect()
}

/// Por qué no se puede usar cada nombre, si es que no se puede.
pub fn problems(items: &[Item], names: &[String]) -> Vec<Option<&'static str>> {
    let target = |item: &Item, name: &str| {
        if name == item.name { item.path.clone() } else { item.path.with_file_name(name) }
    };
    let targets: Vec<PathBuf> = items.iter().zip(names).map(|(i, n)| target(i, n)).collect();
    let mut uses: HashMap<&Path, usize> = HashMap::new();
    for path in &targets {
        *uses.entry(path).or_default() += 1;
    }
    // Los que cambian de nombre dejan libre el suyo.
    let leaving: std::collections::HashSet<&Path> =
        items.iter().zip(&targets).filter(|(i, t)| i.path != **t).map(|(i, _)| i.path.as_path()).collect();
    items
        .iter()
        .zip(names)
        .zip(&targets)
        .map(|((item, name), path)| {
            if let Err(e) = ops::check_name(name) {
                Some(e)
            } else if uses[path.as_path()] > 1 {
                Some(tr!("Dos elementos quedarían con este nombre."))
            } else if item.path != *path && ops::exists(path) && !leaving.contains(path.as_path()) {
                Some(tr!("Ya existe un elemento con este nombre."))
            } else {
                None
            }
        })
        .collect()
}

/// Cambia cada `from` por su `to` sin pisar nunca nada. Los pasos dados quedan en
/// `Outcome::moved`, en orden, y lo que cambió de nombre, en `Outcome::renamed`.
///
/// Se pasa por nombres provisionales porque unos pueden ocupar el sitio de otros: al numerar,
/// «Foto (2)» puede pasar a ser «Foto (1)» y al revés.
pub fn apply(pairs: &[(PathBuf, PathBuf)]) -> Outcome {
    let mut out = Outcome::default();
    let mut aside = Vec::new();
    for (from, to) in pairs.iter().filter(|(from, to)| from != to) {
        let tmp = ops::temp_sibling(from);
        match ops::rename_noreplace(from, &tmp) {
            Ok(()) => {
                out.moved.push((from.clone(), tmp.clone()));
                aside.push((from, to, tmp));
            }
            Err(e) => out.errors.push(ops::describe(from, &e)),
        }
    }
    for (from, to, tmp) in aside {
        match ops::rename_noreplace(&tmp, to) {
            Ok(()) => {
                out.moved.push((tmp, to.clone()));
                out.created.push(to.clone());
                out.renamed.push((from.clone(), to.clone()));
            }
            Err(e) => {
                out.errors.push(ops::describe(to, &e));
                // Vuelve a su nombre; si ya lo ha cogido otro, a uno parecido. Nunca se queda con
                // el provisional, que está oculto.
                let back = ops::unique_path(from, tmp.is_dir(), false);
                match ops::rename_noreplace(&tmp, &back) {
                    Ok(()) => {
                        out.moved.push((tmp, back.clone()));
                        if back != *from {
                            out.renamed.push((from.clone(), back));
                        }
                    }
                    Err(e) => out.errors.push(ops::describe(&tmp, &e)),
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn item(dir: &Path, name: &str) -> Item {
        Item { path: dir.join(name), name: name.into(), is_dir: false }
    }

    fn pairs(items: &[Item], names: &[String]) -> Vec<(PathBuf, PathBuf)> {
        items.iter().zip(names).map(|(i, n)| (i.path.clone(), i.path.with_file_name(n))).collect()
    }

    #[test]
    fn replace_and_number_keep_extensions() {
        let items = ["mar.jpg", "mar y mar.tar.gz", ".mar"].map(|n| item(Path::new("/x"), n));
        let replace = |extension| Rule::Replace { find: "mar".into(), with: "rio".into(), extension };
        assert_eq!(names(&items, &replace(false)), ["rio.jpg", "rio y rio.tar.gz", ".rio"]);
        let rule = Rule::Replace { find: "g".into(), with: "G".into(), extension: false };
        assert_eq!(names(&items, &rule), ["mar.jpg", "mar y mar.tar.gz", ".mar"]);
        let rule = Rule::Replace { find: "g".into(), with: "G".into(), extension: true };
        assert_eq!(names(&items, &rule), ["mar.jpG", "mar y mar.tar.Gz", ".mar"]);
        let numbered = names(&items, &Rule::Number { base: "Foto".into() });
        assert_eq!(numbered, ["Foto (1).jpg", "Foto (2).tar.gz", "Foto (3)"]);
    }

    #[test]
    fn clashes_are_reported_before_touching_anything() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c", "ocupado"] {
            fs::write(tmp.path().join(name), name).unwrap();
        }
        let items = ["a", "b", "c"].map(|n| item(tmp.path(), n));
        let bad = |names: [&str; 3]| problems(&items, &names.map(String::from)).iter().map(Option::is_some).collect::<Vec<_>>();
        assert_eq!(bad(["x", "x", "c"]), [true, true, false]);
        assert_eq!(bad(["ocupado", "y/z", ""]), [true, true, true]);
        // «c» se queda: no deja su sitio. «a» y «b» se intercambian: sí.
        assert_eq!(bad(["c", "y", "c"]), [true, false, true]);
        assert_eq!(bad(["b", "a", "c"]), [false, false, false]);
    }

    #[test]
    fn swaps_and_undoes_without_overwriting() {
        let tmp = tempfile::tempdir().unwrap();
        let read = |n: &str| fs::read_to_string(tmp.path().join(n)).unwrap();
        for name in ["a", "b", "ocupado"] {
            fs::write(tmp.path().join(name), name).unwrap();
        }
        let items = ["a", "b"].map(|n| item(tmp.path(), n));
        let swap = apply(&pairs(&items, &["b".into(), "a".into()]));
        assert!(swap.errors.is_empty());
        assert_eq!((read("a"), read("b")), ("b".into(), "a".into()));
        let undo: Vec<_> = swap.renamed.into_iter().map(|(from, to)| (to, from)).collect();
        assert!(apply(&undo).errors.is_empty());
        assert_eq!((read("a"), read("b")), ("a".into(), "b".into()));
        // Algo apareció después de la comprobación: no se pisa y nadie pierde su contenido.
        let out = apply(&pairs(&items, &["ocupado".into(), "c".into()]));
        assert_eq!(out.errors.len(), 1);
        assert_eq!((read("a"), read("c"), read("ocupado")), ("a".into(), "b".into(), "ocupado".into()));
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 3);
    }
}
