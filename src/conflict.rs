//! Qué hacer cuando el destino ya contiene un elemento con el mismo nombre.

use std::fs::Metadata;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    Replace,
    Skip,
    KeepBoth,
}

/// Opción que el diálogo de conflictos trae preseleccionada (la que se aplica al pulsar Intro).
///
/// TODO(human): decide aquí la política. `src` es lo que se pega y `dst` lo que ya existía.
/// Puedes comparar `len()`, `modified()` e `is_dir()`. Mientras tanto se usa la opción que
/// nunca pierde datos.
pub fn suggested(_src: &Metadata, _dst: &Metadata) -> Conflict {
    Conflict::KeepBoth
}
