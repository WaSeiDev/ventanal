//! Panel de vista previa: muestra el archivo seleccionado sin abrirlo.
//!
//! El trabajo se hace en hilos. Al cambiar de archivo se cancela lo anterior y, si aun así llega
//! tarde, se descarta.

use crate::entry::{self, Entry, visible_name};
use crate::sandbox;
use crate::thumbs::{self, Pixels};
use crate::{tr, trn};
use gtk::{gio, glib, pango, prelude::*};
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

pub const MIN_WIDTH: i32 = 220;
const TEXT_LIMIT: usize = 128 << 10;
const LINE_LIMIT: usize = 1000;
const MAX_SIDE: i32 = 2400;
/// Al recorrer la lista con el teclado no se genera nada hasta que se para un instante.
const SETTLE: Duration = Duration::from_millis(80);
const SLOW: Duration = Duration::from_millis(250);

enum Content {
    Picture { pixels: Pixels, dimensions: Option<(i32, i32)>, pages: u32 },
    Text { text: String, truncated: bool },
    Empty,
    Unavailable,
}

pub struct Preview {
    me: Weak<Preview>,
    pub root: gtk::Box,
    title: gtk::Label,
    kind: gtk::Label,
    stack: gtk::Stack,
    picture: gtk::Picture,
    text: gtk::TextView,
    text_scroll: gtk::ScrolledWindow,
    icon: gtk::Image,
    message: gtk::Label,
    pager: gtk::Box,
    page_label: gtk::Label,
    page_buttons: [gtk::Button; 2],
    facts: gtk::Label,
    shown: RefCell<Vec<Entry>>,
    page: Cell<u32>,
    pages: Cell<u32>,
    /// Ancho para el que se pidió la imagen actual.
    rendered: Cell<i32>,
    job: RefCell<Arc<AtomicBool>>,
    pending: Cell<bool>,
}

fn label(class: &str) -> gtk::Label {
    let label = gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(pango::WrapMode::WordChar).build();
    label.add_css_class(class);
    label
}

impl Preview {
    pub fn new() -> Rc<Self> {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .width_request(MIN_WIDTH)
            .build();
        root.add_css_class("preview");
        let title = label("preview-title");
        title.set_lines(3);
        title.set_ellipsize(pango::EllipsizeMode::Middle);
        let kind = label("secondary");
        let facts = label("secondary");

        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::ScaleDown)
            .can_shrink(true)
            .build();
        let text = gtk::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .accepts_tab(false)
            .monospace(true)
            .wrap_mode(gtk::WrapMode::WordChar)
            .build();
        let text_scroll = gtk::ScrolledWindow::builder()
            .child(&text)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let note = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .build();
        let icon = gtk::Image::builder().pixel_size(96).build();
        let message = label("secondary");
        message.set_xalign(0.5);
        message.set_justify(gtk::Justification::Center);
        note.append(&icon);
        note.append(&message);
        let stack = gtk::Stack::builder().vexpand(true).build();
        stack.add_named(&note, Some("note"));
        stack.add_named(&picture, Some("picture"));
        stack.add_named(&text_scroll, Some("text"));

        let pager = gtk::Box::builder().spacing(4).halign(gtk::Align::Center).visible(false).build();
        let page_label = gtk::Label::new(None);
        let page_buttons = [("go-previous-symbolic", tr!("Página anterior")), ("go-next-symbolic", tr!("Página siguiente"))]
            .map(|(icon, tip)| {
                let button = gtk::Button::builder().icon_name(icon).tooltip_text(tip).build();
                button.add_css_class("flat");
                button
            });
        pager.append(&page_buttons[0]);
        pager.append(&page_label);
        pager.append(&page_buttons[1]);

        root.append(&title);
        root.append(&kind);
        root.append(&stack);
        root.append(&pager);
        root.append(&facts);

        let this = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            root,
            title,
            kind,
            stack,
            picture,
            text,
            text_scroll,
            icon,
            message,
            pager,
            page_label,
            page_buttons,
            facts,
            shown: RefCell::default(),
            page: Cell::new(1),
            pages: Cell::new(1),
            rendered: Cell::new(0),
            job: RefCell::default(),
            pending: Cell::new(false),
        });
        for (button, step) in this.page_buttons.iter().zip([-1, 1]) {
            let weak = this.me.clone();
            button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.turn(step);
                }
            });
        }
        this.describe(&[]);
        this
    }

    /// Muestra la selección. No hace nada si es lo que ya se ve y no ha cambiado.
    pub fn show(&self, selected: Vec<Entry>) {
        if *self.shown.borrow() == selected {
            return;
        }
        // Un archivo que solo cambió por dentro conserva la página y el contenido hasta el nuevo.
        let same = matches!((self.shown.borrow().as_slice(), selected.as_slice()),
            ([old], [new]) if old.path == new.path);
        if !same {
            self.page.set(1);
            self.pages.set(1);
            self.pager.set_visible(false);
        }
        self.describe(&selected);
        let previewable = matches!(selected.as_slice(), [entry] if !entry.is_dir);
        *self.shown.borrow_mut() = selected;
        if previewable { self.load(!same) } else { self.cancel(); }
    }

    /// El panel se ensanchó: la imagen reducida ya no llega.
    pub fn resized(&self) {
        let picture = self.stack.visible_child_name().as_deref() == Some("picture");
        if picture && self.rendered.get() > 0 && self.root.width() * 5 > self.rendered.get() * 6 {
            self.load(false);
        }
    }

    /// Olvida lo mostrado y para el trabajo pendiente, al ocultar el panel.
    pub fn clear(&self) {
        self.show(Vec::new());
    }

    pub fn has_focus(&self, focus: &gtk::Widget) -> bool {
        focus.is_ancestor(&self.root)
    }

    fn turn(&self, step: i32) {
        let page = self.page.get().saturating_add_signed(step).clamp(1, self.pages.get());
        if page != self.page.replace(page) {
            self.sync_pager();
            self.load(false);
        }
    }

    fn sync_pager(&self) {
        let (page, pages) = (self.page.get(), self.pages.get());
        self.page_label.set_label(&tr!("Página {page} de {pages}", page = page, pages = pages));
        self.page_buttons[0].set_sensitive(page > 1);
        self.page_buttons[1].set_sensitive(page < pages);
        self.pager.set_visible(pages > 1);
    }

    fn describe(&self, selected: &[Entry]) {
        let (title, kind) = match selected {
            [] => (String::new(), String::new()),
            [entry] => (visible_name(&entry.name), entry.kind.clone()),
            many => (trn!("{n} elemento seleccionado", "{n} elementos seleccionados", many.len()), String::new()),
        };
        self.title.set_label(&title);
        self.title.set_visible(!title.is_empty());
        self.kind.set_label(&kind);
        self.kind.set_visible(!kind.is_empty());
        self.set_facts(selected, None);
        match selected {
            [] => self.note(None, tr!("Selecciona un archivo para obtener una vista previa.")),
            [entry] if entry.is_dir => self.note(Some(entry), ""),
            [_] => {}
            _ => self.note(None, tr!("Selecciona un solo archivo para obtener una vista previa.")),
        }
    }

    fn set_facts(&self, selected: &[Entry], dimensions: Option<(i32, i32)>) {
        let mut lines = Vec::new();
        if let Some((w, h)) = dimensions {
            lines.push(tr!("Dimensiones: {w} × {h}", w = w, h = h));
        }
        if !selected.is_empty() && selected.iter().all(|e| !e.is_dir) {
            lines.push(tr!("Tamaño: {size}", size = entry::human_size(selected.iter().map(|e| e.size).sum())));
        }
        if let [entry] = selected {
            lines.push(tr!("Modificado: {date}", date = entry::date(entry.modified)));
        }
        self.facts.set_label(&lines.join("\n"));
        self.facts.set_visible(!lines.is_empty());
    }

    fn note(&self, entry: Option<&Entry>, message: &str) {
        if let Some(entry) = entry {
            self.icon.set_from_gicon(&entry::icon(entry));
        }
        self.icon.set_visible(entry.is_some());
        self.message.set_label(message);
        self.message.set_visible(!message.is_empty());
        self.stack.set_visible_child_name("note");
        // No retener una imagen grande que ya no se ve.
        self.picture.set_paintable(None::<&gtk::gdk::Paintable>);
        self.text.buffer().set_text("");
    }

    fn cancel(&self) -> Arc<AtomicBool> {
        let job = Arc::new(AtomicBool::new(false));
        self.job.replace(job.clone()).store(true, Relaxed);
        job
    }

    fn load(&self, new_file: bool) {
        let Some(entry) = self.shown.borrow().first().cloned() else { return };
        let cancel = self.cancel();
        self.pending.set(true);
        let weak = self.me.clone();
        if new_file {
            // Hasta entonces se deja lo anterior, para que no parpadee.
            let (weak, entry, cancel) = (weak.clone(), entry.clone(), cancel.clone());
            glib::timeout_add_local_once(SETTLE + SLOW, move || {
                if let Some(this) = weak.upgrade()
                    && !cancel.load(Relaxed)
                    && this.pending.get()
                {
                    this.note(Some(&entry), tr!("Cargando…"));
                }
            });
        }
        glib::spawn_future_local(async move {
            glib::timeout_future(SETTLE).await;
            let Some((width, page)) = weak.upgrade().map(|this| {
                let width = this.root.width().max(MIN_WIDTH);
                this.rendered.set(width);
                (width * this.root.scale_factor(), this.page.get())
            }) else {
                return;
            };
            if cancel.load(Relaxed) {
                return;
            }
            let (target, stop) = (entry.clone(), cancel.clone());
            let content = gio::spawn_blocking(move || read(&target, page, width, &stop)).await;
            if let Some(this) = weak.upgrade()
                && !cancel.load(Relaxed)
            {
                this.display(&entry, content.unwrap_or(Content::Unavailable));
            }
        });
    }

    fn display(&self, entry: &Entry, content: Content) {
        self.pending.set(false);
        let mut pages = 1;
        match content {
            Content::Picture { pixels, dimensions, pages: total } => {
                self.picture.set_paintable(Some(&pixels.texture()));
                self.stack.set_visible_child_name("picture");
                self.set_facts(std::slice::from_ref(entry), dimensions);
                self.text.buffer().set_text("");
                pages = total;
            }
            Content::Text { mut text, truncated } => {
                if truncated {
                    text.push_str("\n\n");
                    text.push_str(tr!("[Solo se muestra el principio del archivo]"));
                }
                self.text.buffer().set_text(&text);
                self.text_scroll.vadjustment().set_value(0.0);
                self.stack.set_visible_child_name("text");
                self.picture.set_paintable(None::<&gtk::gdk::Paintable>);
            }
            Content::Empty => self.note(Some(entry), tr!("El archivo está vacío.")),
            Content::Unavailable => self.note(Some(entry), tr!("No hay vista previa disponible.")),
        }
        self.pages.set(pages);
        self.page.set(self.page.get().min(pages));
        self.sync_pager();
    }
}

// --- A partir de aquí, todo se ejecuta en los hilos de trabajo ---

fn read(entry: &Entry, page: u32, width: i32, cancel: &AtomicBool) -> Content {
    let path = &entry.path;
    // Abrir una tubería o un dispositivo podría bloquearse para siempre.
    match std::fs::metadata(path) {
        Ok(meta) if !meta.is_file() => return Content::Unavailable,
        Ok(meta) if meta.len() == 0 => return Content::Empty,
        Ok(_) => {}
        Err(_) => return Content::Unavailable,
    }
    let kind = content_type(entry);
    // Algo más ancha que el panel, para poder ensancharlo un poco sin repetirla.
    let size = ((width * 3 / 2).min(MAX_SIDE), MAX_SIDE);

    if kind == thumbs::PDF {
        return match thumbs::pdf_page(path, page, size.0, cancel) {
            Some(pixels) => Content::Picture { pixels, dimensions: None, pages: pdf_pages(path, cancel) },
            None => Content::Unavailable,
        };
    }
    if thumbs::is_image(&kind)
        && let Some((pixels, dimensions)) = thumbs::picture(path, size, cancel)
    {
        return Content::Picture { pixels, dimensions: Some(dimensions), pages: 1 };
    }
    let known_text = gio::content_type_is_a(&kind, "text/plain") || kind.starts_with("text/");
    if known_text && let Some(content) = text(path, true) {
        return content;
    }
    if let Some(pixels) = thumbs::external(path, &kind, size.0, cancel) {
        return Content::Picture { pixels, dimensions: None, pages: 1 };
    }
    // Sin extensión o con una equívoca (.ts es vídeo y también TypeScript): decide el contenido.
    text(path, false).unwrap_or(Content::Unavailable)
}

/// El tipo de la lista sale solo del nombre; sin extensión hay que mirar dentro.
fn content_type(entry: &Entry) -> String {
    if entry.content_type != "application/octet-stream" {
        return entry.content_type.clone();
    }
    let start = head(&entry.path, 4096).unwrap_or_default();
    gio::content_type_guess(None::<&Path>, Some(start.as_slice())).0.into()
}

fn head(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(limit as u64).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn text(path: &Path, known: bool) -> Option<Content> {
    let mut bytes = head(path, TEXT_LIMIT + 1)?;
    let truncated = bytes.len() > TEXT_LIMIT;
    bytes.truncate(TEXT_LIMIT);
    let text = decode(&bytes, truncated, known)?;
    Some(Content::Text { text: tidy(&text), truncated })
}

/// Si no se sabe que es texto, solo se acepta UTF-8 sin caracteres de control.
fn decode(bytes: &[u8], truncated: bool, known: bool) -> Option<String> {
    let wide = |of: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes[2..].as_chunks().0.iter().map(|c| of(*c)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, ..] => return Some(wide(u16::from_le_bytes)),
        [0xFE, 0xFF, ..] => return Some(wide(u16::from_be_bytes)),
        _ => {}
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        // El corte cayó en mitad de una letra.
        Err(e) if truncated && e.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
        }
        // Textos antiguos de Windows en español: Latin-1.
        Err(_) if known => bytes.iter().map(|&b| b as char).collect(),
        Err(_) => return None,
    };
    (known || !text.contains(is_binary)).then_some(text)
}

fn is_binary(c: char) -> bool {
    c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\x0c' | '\x1b')
}

/// Recorta las líneas enormes (JSON o JavaScript minificado), que bloquearían la interfaz al
/// componerlas, y quita lo que GTK no admite.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut chars = line.chars();
        out.extend(chars.by_ref().take(LINE_LIMIT).map(|c| if c.is_control() && c != '\t' { '\u{FFFD}' } else { c }));
        if chars.next().is_some() {
            out.push('…');
        }
    }
    out
}

fn pdf_pages(path: &Path, cancel: &AtomicBool) -> u32 {
    let info = sandbox::output(path, &["pdfinfo".into(), sandbox::input(path).into()], cancel);
    info.and_then(|o| parse_pages(&String::from_utf8_lossy(&o))).unwrap_or(1)
}

fn parse_pages(info: &str) -> Option<u32> {
    info.lines().find_map(|l| l.strip_prefix("Pages:"))?.trim().parse().ok().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_usual_encodings() {
        assert_eq!(decode("añó".as_bytes(), false, false).as_deref(), Some("añó"));
        assert_eq!(decode(b"\xEF\xBB\xBFhola", false, false).as_deref(), Some("hola"));
        assert_eq!(decode(b"\xFF\xFEh\0i\0", false, false).as_deref(), Some("hi"));
        assert_eq!(decode(b"\xFE\xFF\0h\0i", false, false).as_deref(), Some("hi"));
        assert_eq!(decode(b"a\xF1o", false, true).as_deref(), Some("año"));
        // Cortado en mitad de la «ñ».
        assert_eq!(decode(b"a\xC3", true, false).as_deref(), Some("a"));
    }

    #[test]
    fn binaries_are_not_text() {
        assert_eq!(decode(b"a\xF1o", false, false), None);
        assert_eq!(decode(b"PK\x03\x04", false, false), None);
        assert_eq!(decode(b"\x7fELF\0\0", false, false), None);
    }

    #[test]
    fn long_lines_and_control_characters() {
        let text = tidy(&format!("{}\r\nb\0c\n", "x".repeat(5000)));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0].chars().count(), LINE_LIMIT + 1);
        assert_eq!(lines[1], "b\u{FFFD}c");
    }

    #[test]
    fn page_count() {
        assert_eq!(parse_pages("Title: x\nPages:           12\n"), Some(12));
        assert_eq!(parse_pages("Pages: 0\n"), None);
        assert_eq!(parse_pages(""), None);
    }

    #[test]
    fn special_and_misnamed_files() {
        let tmp = tempfile::tempdir().unwrap();
        let go = AtomicBool::new(false);
        let see = |name: &str, bytes: &[u8]| {
            let path = tmp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            read(&entry::read(&path).unwrap(), 1, 300, &go)
        };
        assert!(matches!(see("vacio.txt", b""), Content::Empty));
        assert!(matches!(see("LEEME", b"hola"), Content::Text { truncated: false, .. }));
        assert!(matches!(see("codigo.ts", b"const a = 1;\n"), Content::Text { .. }));
        assert!(matches!(see("roto.png", b"\x89PNG\0\0"), Content::Unavailable));
        assert!(matches!(see("grande.txt", &vec![b'a'; TEXT_LIMIT + 10]), Content::Text { truncated: true, .. }));
        // Una tubería sin nadie al otro lado: no debe quedarse esperando.
        let fifo = tmp.path().join("tuberia");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        assert!(matches!(read(&entry::read(&fifo).unwrap(), 1, 300, &go), Content::Unavailable));
    }
}
