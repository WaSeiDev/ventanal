# Ventanal

[English](README.md) · **Español**

Explorador de archivos para Linux (Wayland), en Rust y GTK4, con un diseño familiar para quien viene
de Windows.

[![Tests](https://github.com/WaSeiDev/ventanal/actions/workflows/tests.yml/badge.svg?branch=main)](https://github.com/WaSeiDev/ventanal/actions/workflows/tests.yml)

![Ventanal con dos pestañas, miniaturas y el panel de vista previa](docs/captura.png)

> Proyecto independiente, sin relación con Microsoft ni respaldado por ella. Windows es una marca
> registrada del grupo de empresas Microsoft.

## Qué hace

- **Pestañas**, con arrastrar archivos de una a otra. En «Ver» se puede pedir que se recuperen al
  volver a abrir.
- **Miniaturas y vista previa** de imágenes, vídeos, PDF y texto.
- **Vista rápida:** `Espacio` enseña el archivo en grande y las flechas pasan al siguiente.
- **Página de Inicio** con carpetas ancladas y archivos recientes.
- **Búsqueda** en subcarpetas, con filtros por tipo, fecha y tamaño, y **grupos** por fecha, tipo o tamaño.
- **Comprimir y extraer:** crea ZIP, 7z, TAR.GZ y GZIP; abre también RAR y otros TAR.
- **Copiar y mover** con una ventana flotante que muestra velocidad, tiempo restante y archivo actual.
- **Accesos directos** (enlaces simbólicos) desde el menú contextual.
- **Renombrar varios a la vez** (`F2`): buscar y reemplazar o numerar, viendo antes cómo queda.
- **Barra de ruta:** clic central para abrir en otra pestaña, soltar archivos encima y sugerencias
  al escribir.
- **Plantillas:** «Nuevo» ofrece los archivos de tu carpeta Plantillas.
- **Papelera**, también la de otros discos, y deshacer.
- **Discos y USB** en el panel lateral, y «Mostrar en carpeta» desde otros programas.
- En **español e inglés**.

## Instalar

Es un proyecto joven, probado sobre todo en Arch Linux (CachyOS) con KDE Plasma. Ten copia de
seguridad de lo importante.

Hace falta Rust ≥ 1.92, GTK ≥ 4.16 y libadwaita ≥ 1.7. En Arch y derivadas:

```sh
sudo pacman -S --needed rust gtk4 libadwaita bubblewrap 7zip libarchive poppler ffmpegthumbnailer
```

| Paquete | Para qué | Si falta |
|---|---|---|
| `bubblewrap` | Aislar los programas que leen archivos ajenos | Ni miniaturas, ni vista previa de imágenes, ni comprimir o extraer |
| `7zip` | ZIP, 7z, RAR, GZIP | No se abren ni se crean |
| `libarchive` | Archivos TAR | No se abren ni se crean |
| `poppler` | PDF | Sin miniatura ni vista previa |
| `ffmpegthumbnailer` | Vídeo y audio | Sin miniatura ni vista previa |

En Fedora, 7-Zip viene sin RAR. Ventanal usa entonces `libarchive`, que no abre los RAR con contraseña
ni divididos.

En otras distribuciones los nombres cambian. Los tests automáticos se ejecutan también en Fedora; en las
demás no está probado.

Después, en la carpeta del proyecto:

```sh
./install.sh              # compila e instala solo para tu usuario
./install.sh --uninstall  # lo quita
```

Para probarlo sin instalar: `cargo run --release`, o `cargo run --release -- ~/Descargas`.

## Atajos

| Atajo | Acción |
|---|---|
| Ctrl+T / Ctrl+W / Ctrl+Tab | Nueva pestaña / cerrar / siguiente |
| Ctrl+N | Nueva ventana |
| Alt+← → ↑, Retroceso | Atrás, adelante, subir; atrás |
| Ctrl+L, F4 | Escribir la ruta |
| Ctrl+F, F3 | Buscar en la carpeta |
| Ctrl+C / X / V / Z | Copiar, cortar, pegar, deshacer |
| Ctrl+Mayús+C | Copiar como ruta |
| Ctrl+Mayús+N | Nueva carpeta |
| Espacio | Vista rápida |
| F2, Supr, Mayús+Supr | Renombrar, papelera, eliminar definitivamente |
| Ctrl+H | Mostrar ocultos |
| Arrastrar a una pestaña | Mover ahí; esperando encima, se abre |
| Alt+P | Panel de vista previa |
| F5, Alt+Intro | Actualizar, propiedades |
| Escribir letras | Saltar al elemento que empieza así |

## Seguridad

- Imágenes, vídeos, audio y PDF se leen en un proceso encerrado con `bwrap` (paquete `bubblewrap`):
  sin red, sin acceso a tus archivos y sin poder escribir. Si `bwrap` falta o no funciona, no hay
  miniaturas ni vista previa de esos archivos.
- `7z` y `bsdtar` también se ejecutan encerrados: solo leen lo que se comprime o extrae (al comprimir,
  las carpetas que lo contienen) y solo escriben en una carpeta temporal junto al destino. Sin `bwrap` no se puede comprimir ni extraer.
- Al extraer, se para y se pregunta si el contenido ocupa más de 1 GB y más de 100 veces lo que el
  archivo comprimido, o si hay algo que no se puede contar. Nunca se llena el disco del todo.
- Los nombres con caracteres que invierten el texto se muestran con «�».

Para avisar de un fallo de seguridad, lee [SECURITY.md](SECURITY.md).

## Idiomas

Se usa el del sistema; si no está traducido, el inglés. Para probar otro: `LANGUAGE=en ventanal`.

Los textos se escriben en español en el código, con `tr!("…")` o, si dependen de una cantidad,
`trn!("{n} archivo", "{n} archivos", n)`. Después, `po/update.sh` (necesita `gettext`) los lleva a
los archivos de `po/`.

Para añadir un idioma, por ejemplo francés:

1. `po/update.sh && msginit -i po/ventanal.pot -l fr -o po/fr.po`
2. Traducir `po/fr.po` a mano o con Poedit. Lo que quede vacío saldrá en inglés.
3. Añadir `("fr", include_str!("../po/fr.po"))` a `CATALOGS` en `src/i18n.rs`.

`cargo test` comprueba que no falte ningún texto en inglés y que los `{huecos}` coincidan.

## Código

| Archivo | Contenido |
|---|---|
| `src/ops.rs` | Copiar, mover, borrar, papelera. Sin interfaz y con tests |
| `src/conflict.rs` | Opción sugerida cuando el destino ya existe |
| `src/entry.rs` | Lectura de carpetas, iconos y formatos |
| `src/pane.rs` | Contenido de una pestaña: vistas, selección, historial |
| `src/archive.rs` | Comprimir y extraer (necesita `7zip` y `libarchive`) |
| `src/filemanager.rs` | «Mostrar en carpeta» desde otras aplicaciones (D-Bus) |
| `src/group.rs` | Agrupar por fecha, tipo o tamaño |
| `src/i18n.rs` | Idiomas |
| `src/home.rs` | Página de Inicio y archivos recientes |
| `src/pins.rs` | Carpetas ancladas a Acceso rápido |
| `src/search.rs` | Búsqueda en subcarpetas |
| `src/filters.rs` | Filtros de la búsqueda |
| `src/preview.rs` | Panel de vista previa (los PDF necesitan `poppler`) |
| `src/quick.rs` | Vista rápida |
| `src/thumbs.rs` | Miniaturas y su caché |
| `src/sandbox.rs` | Lectura de imágenes, vídeos y PDF en un proceso encerrado |
| `src/window.rs` | Ventana, barras, atajos y acciones |
| `src/sidebar.rs` | Panel lateral y discos |
| `src/speed.rs` | Velocidad y tiempo restante de una copia |
| `src/templates.rs` | Plantillas del menú «Nuevo» |
| `src/rename.rs`, `rename_dialog.rs` | Renombrar varios elementos a la vez |
| `src/session.rs` | Pestañas que se recuperan al volver a abrir |
| `src/suggest.rs` | Sugerencias al escribir una ruta |
| `src/style.css` | Todo el aspecto visual |

## Licencia

Ventanal es software libre: puedes usarlo, modificarlo y distribuirlo según la Licencia Pública
General de GNU, versión 3 o, si lo prefieres, cualquier versión posterior. Se ofrece sin ninguna
garantía. El texto completo está en [LICENSE](LICENSE).

No incluye tipos de letra ni iconos de terceros: usa los que haya en el sistema.
