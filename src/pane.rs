//! Contenido de una pestaña: una carpeta, su historial y sus vistas de detalles y cuadrícula.

use crate::entry::{self, Entry, FileItem};
use crate::filters::{self, Filters};
use crate::search::{self, Search};
use crate::group::{self, Group, Grouping};
use crate::{home, i18n, mark, pins, tr};
use crate::thumbs;
use gtk::{gdk, gio, glib, graphene, pango, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    Details,
    Medium,
    Large,
    Huge,
}

impl ViewMode {
    pub const ALL: [(ViewMode, &'static str, &'static str); 4] = [
        (ViewMode::Details, mark!("Detalles"), "details"),
        (ViewMode::Medium, mark!("Iconos medianos"), "medium"),
        (ViewMode::Large, mark!("Iconos grandes"), "large"),
        (ViewMode::Huge, mark!("Iconos muy grandes"), "huge"),
    ];

    fn icon_size(self) -> i32 {
        match self {
            ViewMode::Details | ViewMode::Medium => 48,
            ViewMode::Large => 96,
            ViewMode::Huge => 192,
        }
    }
}

pub enum Event {
    /// Cambió la carpeta o el historial.
    Navigated,
    /// Cambió la selección o el contenido.
    Changed,
    Open(Vec<Entry>),
    OpenInNewTab(PathBuf),
    /// Clic derecho, en coordenadas de `Pane::root`.
    Menu(f64, f64),
    /// Clic derecho en una carpeta anclada.
    PinMenu(PathBuf, f64, f64),
    Dropped { files: Vec<PathBuf>, dest: PathBuf, copy_only: bool },
}

type Handler = Box<dyn Fn(&Rc<Pane>, Event)>;

pub struct Pane {
    pub root: gtk::Overlay,
    /// Acceso rápido, encima de los recientes; solo en Inicio.
    quick: gtk::Box,
    tiles: gtk::FlowBox,
    stack: gtk::Stack,
    message: gtk::Label,
    /// La carpeta abierta.
    store: gio::ListStore,
    /// Lo encontrado en sus subcarpetas.
    deep: gio::ListStore,
    filter: gtk::CustomFilter,
    sorted: gtk::SortListModel,
    selection: gtk::MultiSelection,
    columns: gtk::ColumnView,
    grid: gtk::GridView,
    mode: Cell<ViewMode>,
    /// Vista y orden guardados: los de Inicio dentro de una carpeta y al revés.
    elsewhere: Cell<(ViewMode, u32, gtk::SortType)>,
    grouping: RefCell<Option<Grouping>>,
    /// Vista a la que volver al salir de una carpeta agrupada, que se ve siempre en detalles.
    ungrouped: Cell<Option<ViewMode>>,
    recent: RefCell<Option<glib::SignalHandlerId>>,
    path: RefCell<PathBuf>,
    back: RefCell<Vec<PathBuf>>,
    forward: RefCell<Vec<PathBuf>>,
    monitor: RefCell<Option<gio::FileMonitor>>,
    refresh_queued: Cell<bool>,
    generation: Cell<u64>,
    loaded: Cell<bool>,
    restoring: Cell<bool>,
    query: RefCell<String>,
    words: Rc<RefCell<Vec<String>>>,
    filters: Rc<Cell<Filters>>,
    search: RefCell<Option<Search>>,
    searching: Cell<bool>,
    search_id: Cell<u64>,
    show_hidden: Rc<Cell<bool>>,
    reveal: RefCell<Vec<PathBuf>>,
    typed: RefCell<(String, i64)>,
    handler: Handler,
}

fn file_item(object: &glib::Object) -> &FileItem {
    object.downcast_ref().expect("el modelo solo contiene FileItem")
}

fn list_item(object: &glib::Object) -> &gtk::ListItem {
    object.downcast_ref().expect("la fábrica solo recibe ListItem")
}

fn sorter(cmp: impl Fn(&FileItem, &FileItem) -> std::cmp::Ordering + 'static) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |a, b| cmp(file_item(a), file_item(b)).into())
}

impl Drop for Pane {
    fn drop(&mut self) {
        if let Some(id) = self.recent.take() {
            gtk::RecentManager::default().disconnect(id);
        }
    }
}

impl Pane {
    pub fn new(
        path: PathBuf,
        mode: ViewMode,
        show_hidden: Rc<Cell<bool>>,
        handler: impl Fn(&Rc<Pane>, Event) + 'static,
    ) -> Rc<Self> {
        let store = gio::ListStore::new::<FileItem>();
        let deep = gio::ListStore::new::<FileItem>();
        let words = Rc::new(RefCell::new(Vec::new()));
        let filters = Rc::new(Cell::new(Filters::default()));
        let filter = gtk::CustomFilter::new(glib::clone!(
            #[strong]
            filters,
            #[strong]
            words,
            #[strong]
            show_hidden,
            move |object| {
                let item = file_item(object);
                // En Inicio se busca en la carpeta personal, no solo en los recientes.
                if item.entry().used.is_some() && (!words.borrow().is_empty() || !filters.get().is_empty()) {
                    return false;
                }
                (show_hidden.get() || !item.entry().hidden)
                    && search::matches(item.folded_name(), &words.borrow())
                    && filters.get().matches(item.entry())
            }
        ));
        let columns = gtk::ColumnView::builder()
            .enable_rubberband(true)
            .show_column_separators(false)
            .show_row_separators(false)
            .build();
        // Las carpetas van siempre primero; después manda la columna elegida.
        let sorters = gtk::MultiSorter::new();
        sorters.append(sorter(|a, b| b.entry().is_dir.cmp(&a.entry().is_dir)));
        sorters.append(columns.sorter().expect("ColumnView siempre tiene sorter"));
        let stores = gio::ListStore::new::<gio::ListStore>();
        stores.extend_from_slice(&[store.clone(), deep.clone()]);
        let both = gtk::FlattenListModel::new(Some(stores));
        let filtered = gtk::FilterListModel::new(Some(both), Some(filter.clone()));
        let sorted = gtk::SortListModel::new(Some(filtered), Some(sorters));
        let selection = gtk::MultiSelection::new(Some(sorted.clone()));
        let grid = gtk::GridView::builder().enable_rubberband(true).min_columns(2).max_columns(40).build();

        let pane = Rc::new_cyclic(|weak: &Weak<Pane>| {
            build_columns(&columns, weak);
            let stack = gtk::Stack::new();
            for (name, view) in [("details", columns.upcast_ref::<gtk::Widget>()), ("grid", grid.upcast_ref())] {
                let scroll = gtk::ScrolledWindow::builder().child(view).vexpand(true).hexpand(true).build();
                stack.add_named(&scroll, Some(name));
            }
            let message = gtk::Label::builder()
                .visible(false)
                .can_target(false)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Start)
                .margin_top(72)
                .wrap(true)
                .build();
            message.add_css_class("empty-message");
            let files = gtk::Overlay::builder().child(&stack).build();
            files.add_overlay(&message);
            let tiles = gtk::FlowBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .homogeneous(true)
                .max_children_per_line(8)
                .build();
            let scroll = gtk::ScrolledWindow::builder()
                .child(&tiles)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .max_content_height(236)
                .build();
            let quick = gtk::Box::builder().orientation(gtk::Orientation::Vertical).visible(false).build();
            quick.add_css_class("quick-access");
            quick.append(&home::heading("view-pin-symbolic", tr!("Acceso rápido")));
            quick.append(&scroll);
            quick.append(&home::heading("document-open-recent-symbolic", tr!("Recientes")));
            let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
            body.append(&quick);
            body.append(&files);
            let root = gtk::Overlay::builder().child(&body).build();
            root.add_css_class("content");
            Pane {
                root,
                quick,
                tiles,
                stack,
                message,
                store,
                deep,
                filter,
                sorted,
                selection,
                columns,
                grid,
                mode: Cell::new(mode),
                elsewhere: Cell::new((ViewMode::Details, DATE, gtk::SortType::Descending)),
                grouping: RefCell::default(),
                ungrouped: Cell::default(),
                recent: RefCell::default(),
                path: RefCell::new(path),
                back: RefCell::default(),
                forward: RefCell::default(),
                monitor: RefCell::default(),
                refresh_queued: Cell::new(false),
                generation: Cell::new(0),
                loaded: Cell::new(false),
                restoring: Cell::new(false),
                query: RefCell::default(),
                words,
                filters,
                search: RefCell::default(),
                searching: Cell::new(false),
                search_id: Cell::new(0),
                show_hidden,
                reveal: RefCell::default(),
                typed: RefCell::default(),
                handler: Box::new(handler),
            }
        });
        pane.connect();
        pane.show_mode(mode);
        pane.columns.sort_by_column(pane.column(0).as_ref(), gtk::SortType::Ascending);
        if pane.is_home() {
            pane.cross();
        }
        pane.apply_group(group::of(&pane.path()));
        pane.show_location(false);
        pane.connect_home();
        pane.load();
        pane
    }

    fn emit(self: &Rc<Self>, event: Event) {
        (self.handler)(self, event);
    }

    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.selection.connect_selection_changed(move |_, _, _| {
            if let Some(pane) = weak.upgrade()
                && !pane.restoring.get()
            {
                pane.emit(Event::Changed);
            }
        });
        let weak = Rc::downgrade(self);
        self.columns.connect_activate(move |_, _| {
            if let Some(pane) = weak.upgrade() {
                pane.emit(Event::Open(pane.selected()));
            }
        });
        let weak = Rc::downgrade(self);
        self.grid.connect_activate(move |_, _| {
            if let Some(pane) = weak.upgrade() {
                pane.emit(Event::Open(pane.selected()));
            }
        });

        // Clics en el espacio vacío: deseleccionar o menú de la carpeta.
        for button in [gdk::BUTTON_PRIMARY, gdk::BUTTON_SECONDARY] {
            let click = gtk::GestureClick::builder().button(button).build();
            let weak = Rc::downgrade(self);
            click.connect_pressed(move |_, _, x, y| {
                let Some(pane) = weak.upgrade() else { return };
                if pane.is_background(x, y) {
                    pane.selection.unselect_all();
                    if button == gdk::BUTTON_SECONDARY {
                        pane.emit(Event::Menu(x, y));
                    }
                }
            });
            self.root.add_controller(click);
        }

        // Sobre el icono o el nombre se arrastra; en el resto se dibuja el rectángulo de selección.
        // Hay que decidirlo antes de que los gestos compitan: DragSource espera un instante y,
        // moviendo rápido, siempre perdería.
        let press = gtk::GestureClick::builder()
            .button(gdk::BUTTON_PRIMARY)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let weak = Rc::downgrade(self);
        press.connect_pressed(move |_, _, x, y| {
            if let Some(pane) = weak.upgrade() {
                let on_item = pane
                    .root
                    .pick(x, y, gtk::PickFlags::DEFAULT)
                    .and_then(|w| w.parent())
                    .is_some_and(|cell| cell.has_css_class("draggable"));
                pane.columns.set_enable_rubberband(!on_item);
                pane.grid.set_enable_rubberband(!on_item);
            }
        });
        self.root.add_controller(press);

        let weak = Rc::downgrade(self);
        self.root.add_controller(drop_target(move || {
            // Los resultados vienen de muchas carpetas: soltarlos en el fondo los movería a esta.
            let pane = weak.upgrade().filter(|p| !p.is_searching() && !p.is_home())?;
            let dest = pane.path();
            Some((pane, dest))
        }));
    }

    fn is_background(&self, x: f64, y: f64) -> bool {
        let mut widget = self.root.pick(x, y, gtk::PickFlags::DEFAULT);
        while let Some(w) = widget {
            if matches!(w.css_name().as_str(), "row" | "child" | "button" | "header" | "scrollbar" | "popover") {
                return false;
            }
            if w == *self.root.upcast_ref::<gtk::Widget>() {
                return true;
            }
            widget = w.parent();
        }
        false
    }

    // --- Inicio ---

    pub fn is_home(&self) -> bool {
        home::is_page(&self.path.borrow())
    }

    /// Carpeta donde se busca y desde la que se cuentan las ubicaciones.
    fn base(&self) -> PathBuf {
        if self.is_home() { glib::home_dir() } else { self.path() }
    }

    /// Inicio tiene su propia vista y su propio orden: se intercambian al entrar y al salir.
    fn cross(self: &Rc<Self>) {
        let (column, order) = self.sort_state();
        let (mode, other_column, other_order) = self.elsewhere.replace((self.mode.get(), column, order));
        self.show_mode(mode);
        self.sort_by(other_column, other_order);
    }

    /// Vista de las carpetas, aunque ahora se esté en Inicio.
    pub fn folder_mode(&self) -> ViewMode {
        if self.is_home() { self.elsewhere.get().0 } else { self.ungrouped.get().unwrap_or(self.mode.get()) }
    }

    fn connect_home(self: &Rc<Self>) {
        self.fill_tiles();
        let weak = Rc::downgrade(self);
        pins::on_change(move || weak.upgrade().map(|pane| pane.fill_tiles()).is_some());
        let weak = Rc::downgrade(self);
        let id = gtk::RecentManager::default().connect_changed(move |_| {
            if let Some(pane) = weak.upgrade().filter(|p| p.is_home()) {
                pane.queue_refresh();
            }
        });
        self.recent.replace(Some(id));
    }

    fn fill_tiles(self: &Rc<Self>) {
        self.tiles.remove_all();
        for path in pins::all() {
            let tile = home::tile(&path);
            let (weak, target) = (Rc::downgrade(self), path.clone());
            tile.connect_clicked(move |_| {
                if let Some(pane) = weak.upgrade() {
                    pane.navigate(target.clone());
                    pane.focus();
                }
            });
            let middle = gtk::GestureClick::builder().button(gdk::BUTTON_MIDDLE).build();
            let (weak, target) = (Rc::downgrade(self), path.clone());
            middle.connect_released(move |_, _, _, _| {
                if let Some(pane) = weak.upgrade() {
                    pane.emit(Event::OpenInNewTab(target.clone()));
                }
            });
            tile.add_controller(middle);
            let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
            let (weak, target) = (Rc::downgrade(self), path.clone());
            right.connect_pressed(move |gesture, _, x, y| {
                let (Some(pane), Some(tile)) = (weak.upgrade(), gesture.widget()) else { return };
                if let Some(p) = tile.compute_point(&pane.root, &graphene::Point::new(x as f32, y as f32)) {
                    pane.emit(Event::PinMenu(target.clone(), p.x().into(), p.y().into()));
                }
            });
            tile.add_controller(right);
            let weak = Rc::downgrade(self);
            tile.add_controller(drop_target(move || Some((weak.upgrade()?, path.clone()))));
            // El foco del teclado va al botón, no a la celda que lo envuelve.
            self.tiles.append(&gtk::FlowBoxChild::builder().child(&tile).focusable(false).build());
        }
    }

    // --- Grupos ---

    pub fn group(&self) -> Option<Group> {
        self.grouping.borrow().as_ref().map(|g| g.by)
    }

    /// Agrupa esta carpeta, ahora y las próximas veces.
    pub fn set_group(self: &Rc<Self>, group: Option<Group>) {
        if !self.is_home() {
            group::remember(&self.path(), group);
            self.apply_group(group);
        }
    }

    /// GTK solo pone rótulos en listas, no en cuadrículas: agrupar implica la vista de detalles.
    fn apply_group(self: &Rc<Self>, group: Option<Group>) {
        if group == self.group() {
            return;
        }
        self.arrange(group.map(Grouping::now));
        match group {
            Some(_) if self.ungrouped.get().is_none() => {
                self.ungrouped.set(Some(self.mode.get()));
                self.show_mode(ViewMode::Details);
            }
            Some(_) => {}
            None => {
                if let Some(mode) = self.ungrouped.take() {
                    self.show_mode(mode);
                }
            }
        }
    }

    fn arrange(self: &Rc<Self>, grouping: Option<Grouping>) {
        let sections = grouping.clone().map(|g| sorter(move |a, b| g.compare(a.entry(), b.entry())));
        let headers = grouping.is_some().then(|| header_factory(&Rc::downgrade(self)));
        self.grouping.replace(grouping);
        self.columns.set_header_factory(headers.as_ref());
        self.sorted.set_section_sorter(sections.as_ref());
        self.show_first_title();
    }

    /// GTK pone arriba la primera fila y deja su rótulo escondido encima. Hay que esperar a que
    /// lo haya medido todo.
    fn show_first_title(self: &Rc<Self>) {
        if self.group().is_none() {
            return;
        }
        let frames = Cell::new(0);
        self.columns.add_tick_callback(move |columns, _| {
            frames.set(frames.get() + 1);
            if let Some(adjustment) = columns.vadjustment() {
                adjustment.set_value(0.0);
            }
            if frames.get() < 3 { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    }

    /// Pasada la medianoche, lo de «Hoy» es de «Ayer».
    fn renew_dates(self: &Rc<Self>) {
        if self.group() == Some(Group::Date) {
            let fresh = Grouping::now(Group::Date);
            if self.grouping.borrow().as_ref() != Some(&fresh) {
                self.arrange(Some(fresh));
            }
        }
    }

    // --- Navegación ---

    pub fn path(&self) -> PathBuf {
        self.path.borrow().clone()
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.borrow().is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.borrow().is_empty()
    }

    pub fn navigate(self: &Rc<Self>, to: PathBuf) {
        if *self.path.borrow() == to {
            return self.load();
        }
        self.forward.borrow_mut().clear();
        let from = self.path();
        self.back.borrow_mut().push(from);
        self.enter(to);
    }

    pub fn go_back(self: &Rc<Self>) {
        let Some(to) = self.back.borrow_mut().pop() else { return };
        self.forward.borrow_mut().push(self.path());
        self.enter(to);
    }

    pub fn go_forward(self: &Rc<Self>) {
        let Some(to) = self.forward.borrow_mut().pop() else { return };
        self.back.borrow_mut().push(self.path());
        self.enter(to);
    }

    pub fn go_up(self: &Rc<Self>) {
        if !self.is_home()
            && let Some(parent) = self.path().parent()
        {
            self.navigate(parent.to_owned());
        }
    }

    fn enter(self: &Rc<Self>, to: PathBuf) {
        self.apply_group(None);
        let from = self.path.replace(to.clone());
        // Al volver a una carpeta superior queda marcada aquella de la que vienes.
        *self.reveal.borrow_mut() = from
            .ancestors()
            .find(|a| a.parent() == Some(&to) && !home::is_page(&from))
            .map(Path::to_owned)
            .into_iter()
            .collect();
        if home::is_page(&from) != self.is_home() {
            self.cross();
        }
        self.apply_group(group::of(&to));
        self.loaded.set(false);
        self.query.borrow_mut().clear();
        self.words.borrow_mut().clear();
        self.filters.set(Filters::default());
        self.start_search(false);
        self.store.remove_all();
        self.filter.changed(gtk::FilterChange::Different);
        self.load();
        self.emit(Event::Navigated);
    }

    /// Relee la carpeta y, si hay una búsqueda, también la repite.
    pub fn load(self: &Rc<Self>) {
        self.read();
        if self.is_searching() {
            self.start_search(true);
        }
    }

    /// Lee la carpeta en segundo plano. Si entretanto se navega, el resultado se descarta.
    fn read(self: &Rc<Self>) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let path = self.path();
        if !self.loaded.get() {
            self.message.set_visible(false);
            self.watch(&path);
        }
        let weak = Rc::downgrade(self);
        let recent = if self.is_home() { home::candidates() } else { Vec::new() };
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                if home::is_page(&path) {
                    Ok(home::existing(recent))
                } else if path == crate::ops::trash_files_dir() {
                    Ok(entry::scan_trash())
                } else {
                    entry::scan(&path)
                }
            })
            .await;
            let Some(pane) = weak.upgrade() else { return };
            if pane.generation.get() != generation {
                return;
            }
            match result {
                Ok(Ok(entries)) => pane.show(entries),
                Ok(Err(e)) => pane.fail(&e),
                Err(_) => pane.fail(tr!("Error interno al leer la carpeta")),
            }
        });
    }

    fn fail(self: &Rc<Self>, error: &str) {
        self.store.remove_all();
        self.message.set_label(&tr!("No se puede abrir esta carpeta\n{error}", error = error));
        self.message.set_visible(true);
        self.emit(Event::Changed);
    }

    fn show(self: &Rc<Self>, entries: Vec<Entry>) {
        let first = !self.loaded.replace(true);
        let on_top = first || self.columns.vadjustment().is_none_or(|a| a.value() < 1.0);
        self.renew_dates();
        self.restoring.set(true);
        if first {
            let items: Vec<FileItem> = entries.into_iter().map(FileItem::new).collect();
            self.store.splice(0, self.store.n_items(), &items);
        } else {
            self.merge(&self.store, entries);
        }
        self.restoring.set(false);

        let wanted = self.reveal.take();
        let revealed = !wanted.is_empty() && self.select_paths(&wanted, true);
        if revealed {
            self.settle_scroll(wanted);
        } else if !wanted.is_empty() && !first {
            // Aún no aparece (el sistema tarda en avisar): se reintenta en la próxima lectura.
            *self.reveal.borrow_mut() = wanted;
        }
        if first && !revealed && self.selection.n_items() > 0 {
            self.scroll_to(0);
        }
        if on_top && !revealed {
            self.show_first_title();
        }
        self.update_message();
        self.emit(Event::Changed);
    }

    /// Aplica solo las diferencias, para conservar el scroll y la selección.
    fn merge(&self, store: &gio::ListStore, entries: Vec<Entry>) {
        let selected: Vec<PathBuf> = self.selected().into_iter().map(|e| e.path).collect();
        let mut fresh: HashMap<PathBuf, Entry> = entries.into_iter().map(|e| (e.path.clone(), e)).collect();
        let mut touched = false;
        for i in (0..store.n_items()).rev() {
            let Some(item) = store.item(i) else { continue };
            let old = file_item(&item).entry();
            match fresh.remove(&old.path) {
                Some(new) if new == *old => {}
                Some(new) => {
                    store.splice(i, 1, &[FileItem::new(new)]);
                    touched = true;
                }
                None => {
                    store.remove(i);
                    touched = true;
                }
            }
        }
        if !fresh.is_empty() {
            let items: Vec<FileItem> = fresh.into_values().map(FileItem::new).collect();
            store.extend_from_slice(&items);
            touched = true;
        }
        if touched {
            self.select_paths(&selected, false);
        }
    }

    fn update_message(&self) {
        let empty = self.selection.n_items() == 0;
        self.message.set_label(if self.is_home() && !self.is_searching() {
            tr!("Aquí aparecerán los archivos que abras.")
        } else if !self.is_searching() {
            tr!("Esta carpeta está vacía.")
        } else if self.searching.get() {
            tr!("Buscando…")
        } else {
            tr!("Ningún elemento coincide con la búsqueda.")
        });
        self.message.set_visible(empty && self.loaded.get());
    }

    fn watch(self: &Rc<Self>, path: &Path) {
        let monitor = gio::File::for_path(path)
            .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
            .ok()
            .filter(|_| !home::is_page(path));
        if let Some(monitor) = &monitor {
            let weak = Rc::downgrade(self);
            monitor.connect_changed(move |_, _, _, _| {
                if let Some(pane) = weak.upgrade() {
                    pane.queue_refresh();
                }
            });
        }
        if let Some(old) = self.monitor.replace(monitor) {
            old.cancel();
        }
    }

    /// Agrupa ráfagas de avisos (una descarga, un `git checkout`) en una sola lectura.
    fn queue_refresh(self: &Rc<Self>) {
        if self.refresh_queued.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            if let Some(pane) = weak.upgrade() {
                pane.refresh_queued.set(false);
                // Sin repetir la búsqueda: con una descarga en marcha no terminaría nunca.
                pane.read();
            }
        });
    }

    // --- Selección ---

    pub fn selected(&self) -> Vec<Entry> {
        let set = self.selection.selection();
        (0..set.size() as u32)
            .filter_map(|i| self.selection.item(set.nth(i)))
            .map(|o| file_item(&o).entry().clone())
            .collect()
    }

    pub fn count(&self) -> u32 {
        self.selection.n_items()
    }

    pub fn select_all(&self) {
        self.selection.select_all();
    }

    /// Selecciona estos elementos en cuanto aparezcan en la carpeta.
    pub fn reveal(self: &Rc<Self>, paths: Vec<PathBuf>) {
        if paths.iter().any(|p| p.parent() == Some(&*self.path.borrow())) {
            *self.reveal.borrow_mut() = paths;
        }
        self.load();
    }

    fn select_paths(&self, paths: &[PathBuf], scroll: bool) -> bool {
        let wanted: HashSet<&PathBuf> = paths.iter().collect();
        let set = gtk::Bitset::new_empty();
        for i in 0..self.selection.n_items() {
            if let Some(o) = self.selection.item(i)
                && wanted.contains(&file_item(&o).entry().path)
            {
                set.add(i);
            }
        }
        if set.is_empty() {
            return false;
        }
        let all = gtk::Bitset::new_range(0, self.selection.n_items());
        self.selection.set_selection(&set, &all);
        if scroll {
            self.scroll_to(set.minimum());
        }
        true
    }

    /// GTK limita el desplazamiento al alto que la lista tenía antes de añadir las filas nuevas:
    /// se repite cuando ya se han medido, unos fotogramas después.
    fn settle_scroll(self: &Rc<Self>, paths: Vec<PathBuf>) {
        let weak = Rc::downgrade(self);
        let frames = Cell::new(0);
        self.stack.add_tick_callback(move |_, _| {
            frames.set(frames.get() + 1);
            if frames.get() < 3 {
                return glib::ControlFlow::Continue;
            }
            if let Some(pane) = weak.upgrade() {
                let selected = pane.selected();
                // Si el usuario ya ha seleccionado otra cosa, no se le mueve la lista.
                if selected.iter().any(|e| paths.contains(&e.path)) {
                    let set = pane.selection.selection();
                    pane.scroll_to(set.minimum());
                }
            }
            glib::ControlFlow::Break
        });
    }

    fn scroll_to(&self, position: u32) {
        let flags = gtk::ListScrollFlags::FOCUS;
        if self.mode.get() == ViewMode::Details {
            self.columns.scroll_to(position, None, flags, None);
        } else {
            self.grid.scroll_to(position, flags, None);
        }
    }

    /// Selecciona solo el elemento anterior o el siguiente al primero de los elegidos.
    pub fn step(&self, by: i32) {
        let set = self.selection.selection();
        if set.is_empty() {
            return;
        }
        let next = set.minimum().saturating_add_signed(by).min(self.selection.n_items() - 1);
        self.selection.select_item(next, true);
        self.scroll_to(next);
    }

    /// Escribir letras salta al primer elemento que empieza así.
    pub fn type_ahead(&self, c: char) {
        let now = glib::monotonic_time();
        let mut typed = self.typed.borrow_mut();
        if now - typed.1 > 1_000_000 {
            typed.0.clear();
        }
        typed.1 = now;
        typed.0 += &search::fold(&c.to_string());
        let hit = (0..self.selection.n_items()).find(|i| {
            self.selection.item(*i).is_some_and(|o| file_item(&o).folded_name().starts_with(&typed.0))
        });
        drop(typed);
        if let Some(i) = hit {
            self.selection.select_item(i, true);
            self.scroll_to(i);
        }
    }

    /// Deja el foco del teclado en lo seleccionado, no donde estuviera antes.
    pub fn focus_selection(&self) {
        self.focus();
        let set = self.selection.selection();
        if !set.is_empty() {
            self.scroll_to(set.minimum());
        }
    }

    pub fn typing(&self) -> bool {
        let typed = self.typed.borrow();
        !typed.0.is_empty() && glib::monotonic_time() - typed.1 < 1_000_000
    }

    pub fn focus(&self) {
        if self.mode.get() == ViewMode::Details {
            self.columns.grab_focus();
        } else {
            self.grid.grab_focus();
        }
    }

    // --- Vista ---

    pub fn query(&self) -> String {
        self.query.borrow().clone()
    }

    pub fn set_query(self: &Rc<Self>, text: &str) {
        self.query.replace(text.to_owned());
        let words = search::words(text);
        if *self.words.borrow() != words {
            self.words.replace(words);
            self.start_search(false);
            self.refilter();
        }
    }

    pub fn is_searching(&self) -> bool {
        !self.words.borrow().is_empty() || !self.filters.get().is_empty()
    }

    pub fn filters(&self) -> filters::Choice {
        self.filters.get().choice
    }

    pub fn set_filters(self: &Rc<Self>, choice: filters::Choice) {
        if choice != self.filters() {
            self.filters.set(Filters::new(choice));
            self.start_search(false);
            self.refilter();
        }
    }

    /// Aviso para la barra de estado.
    pub fn search_status(&self) -> Option<String> {
        if self.searching.get() {
            Some(tr!("Buscando en subcarpetas…").into())
        } else if self.search.borrow().as_ref().is_some_and(Search::truncated) {
            Some(tr!("Hay más de {max} resultados: precisa la búsqueda", max = search::MAX_RESULTS))
        } else {
            None
        }
    }

    /// Busca en las subcarpetas lo que haya en `words`; sin palabras, vuelve a la vista normal.
    /// Con `again` se repite la misma búsqueda y al final solo se aplican las diferencias.
    fn start_search(self: &Rc<Self>, again: bool) {
        let words = self.words.borrow().clone();
        let path = self.path();
        // La Papelera ya reúne varias carpetas y dentro de lo borrado no se busca.
        let active = self.is_searching() && path != crate::ops::trash_files_dir();
        self.show_location(active);
        self.searching.set(active);
        if !active {
            self.search.take();
            self.deep.remove_all();
            return;
        }
        let id = self.search_id.get() + 1;
        self.search_id.set(id);
        let (hidden, top) = (self.show_hidden.get(), self.is_home());
        self.search.replace(Some(Search::start(self.base(), words, self.filters.get(), hidden, top)));
        let weak = Rc::downgrade(self);
        let mut held = Vec::new();
        let mut fresh = true;
        glib::timeout_add_local(Duration::from_millis(80), move || {
            let Some(pane) = weak.upgrade().filter(|p| p.search_id.get() == id) else {
                return glib::ControlFlow::Break;
            };
            let Some((found, done)) = pane.search.borrow().as_ref().map(Search::take) else {
                return glib::ControlFlow::Break;
            };
            let news = !found.is_empty() || done;
            pane.restoring.set(true);
            if again {
                held.extend(found);
                if done {
                    pane.merge(&pane.deep, std::mem::take(&mut held));
                }
            } else if news {
                // Lo de la búsqueda anterior se queda hasta tener algo mejor, para que no parpadee.
                let old = if std::mem::take(&mut fresh) { pane.deep.n_items() } else { 0 };
                let items: Vec<FileItem> = found.into_iter().map(FileItem::new).collect();
                pane.deep.splice(if old > 0 { 0 } else { pane.deep.n_items() }, old, &items);
            }
            pane.restoring.set(false);
            if done {
                pane.searching.set(false);
            }
            if news {
                pane.update_message();
                pane.emit(Event::Changed);
            }
            if done { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        });
    }

    /// Al buscar, la columna del tipo deja sitio a la de la ubicación.
    fn show_location(&self, searching: bool) {
        let on = searching || self.is_home();
        self.quick.set_visible(self.is_home() && !searching);
        if let Some(date) = self.column(DATE) {
            date.set_title(Some(if self.is_home() && !searching { tr!("Último uso") } else { i18n::text(COLUMNS[1]) }));
        }
        let (Some(kind), Some(location)) = (self.column(KIND), self.column(LOCATION)) else { return };
        if !on && self.sort_state().0 == LOCATION {
            self.sort_by(0, gtk::SortType::Ascending);
        }
        kind.set_visible(!on);
        location.set_visible(on);
    }

    /// Carpeta de un resultado, contada desde la abierta.
    fn location(&self, entry: &Entry) -> String {
        let base = self.base();
        let parent = entry.path.parent().unwrap_or(&entry.path);
        match parent.strip_prefix(&*base) {
            Ok(rest) if rest.as_os_str().is_empty() => entry::folder_title(&base),
            Ok(rest) => rest.to_string_lossy().into(),
            Err(_) => parent.to_string_lossy().into(),
        }
    }

    /// Abre la carpeta que contiene `path`, con él seleccionado.
    pub fn show_in_folder(self: &Rc<Self>, path: PathBuf) {
        if let Some(parent) = path.parent() {
            self.navigate(parent.to_owned());
            self.reveal(vec![path]);
        }
    }

    pub fn hidden_changed(self: &Rc<Self>) {
        if self.is_searching() {
            self.start_search(true);
        }
        self.refilter();
    }

    fn refilter(self: &Rc<Self>) {
        self.filter.changed(gtk::FilterChange::Different);
        self.update_message();
        self.emit(Event::Changed);
    }

    pub fn hidden_shown(&self) -> bool {
        self.show_hidden.get()
    }

    pub fn mode(&self) -> ViewMode {
        self.mode.get()
    }

    /// La vista que elige el usuario. Los iconos no admiten grupos, así que los quita.
    pub fn set_mode(self: &Rc<Self>, mode: ViewMode) {
        if mode != ViewMode::Details && self.group().is_some() {
            self.set_group(None);
        }
        self.show_mode(mode);
    }

    fn show_mode(self: &Rc<Self>, mode: ViewMode) {
        self.mode.set(mode);
        // La vista oculta se queda sin modelo para que no gaste nada.
        if mode == ViewMode::Details {
            self.grid.set_model(None::<&gtk::MultiSelection>);
            self.columns.set_model(Some(&self.selection));
            self.stack.set_visible_child_name("details");
        } else {
            self.columns.set_model(None::<&gtk::MultiSelection>);
            self.grid.set_factory(Some(&grid_factory(mode.icon_size(), &Rc::downgrade(self))));
            self.grid.set_model(Some(&self.selection));
            self.stack.set_visible_child_name("grid");
        }
    }

    fn column(&self, index: u32) -> Option<gtk::ColumnViewColumn> {
        self.columns.columns().item(index).and_downcast()
    }

    /// Columna por la que se ordena (en el orden de `COLUMNS`) y sentido.
    pub fn sort_state(&self) -> (u32, gtk::SortType) {
        let sorter = self.columns.sorter().and_downcast::<gtk::ColumnViewSorter>();
        let Some(sorter) = sorter else { return (0, gtk::SortType::Ascending) };
        let current = sorter.primary_sort_column();
        let index = (0..self.columns.columns().n_items()).find(|i| self.column(*i) == current).unwrap_or(0);
        (index, sorter.primary_sort_order())
    }

    pub fn sort_by(&self, column: u32, order: gtk::SortType) {
        // Sin esto, la columna anterior queda como segundo criterio y conserva su flecha.
        self.columns.sort_by_column(None, order);
        self.columns.sort_by_column(self.column(column).as_ref(), order);
    }
}

pub const COLUMNS: [&str; 4] = [mark!("Nombre"), mark!("Fecha de modificación"), mark!("Tipo"), mark!("Tamaño")];
const DATE: u32 = 1;
const KIND: u32 = 2;
/// Solo se ve al buscar y en Inicio, así que no está en `COLUMNS`.
const LOCATION: u32 = 4;

fn build_columns(view: &gtk::ColumnView, weak: &Weak<Pane>) {
    let name = gtk::ColumnViewColumn::new(Some(i18n::text(COLUMNS[0])), Some(name_factory(weak)));
    name.set_expand(true);
    name.set_sorter(Some(&sorter(|a, b| a.sort_key().cmp(b.sort_key()))));
    let modified = text_column(i18n::text(COLUMNS[1]), 170, 0.0, weak, |e| entry::date(e.when()));
    modified.set_sorter(Some(&sorter(|a, b| a.entry().when().cmp(&b.entry().when()))));
    let kind = text_column(i18n::text(COLUMNS[2]), 190, 0.0, weak, |e| e.kind.clone());
    kind.set_sorter(Some(&sorter(|a, b| {
        a.entry().kind.cmp(&b.entry().kind).then_with(|| a.sort_key().cmp(b.sort_key()))
    })));
    let size = text_column(i18n::text(COLUMNS[3]), 100, 1.0, weak, |e| {
        if e.is_dir { String::new() } else { entry::human_size(e.size) }
    });
    size.set_sorter(Some(&sorter(|a, b| a.entry().size.cmp(&b.entry().size))));
    let pane = weak.clone();
    let location = text_column(tr!("Ubicación"), 190, 0.0, weak, move |e| {
        pane.upgrade().map(|p| p.location(e)).unwrap_or_default()
    });
    location.set_sorter(Some(&sorter(|a, b| {
        a.entry().path.parent().cmp(&b.entry().path.parent()).then_with(|| a.sort_key().cmp(b.sort_key()))
    })));
    location.set_visible(false);
    for column in [name, modified, kind, size, location] {
        column.set_resizable(true);
        view.append_column(&column);
    }
}

fn text_column(
    title: &str,
    width: i32,
    xalign: f32,
    weak: &Weak<Pane>,
    text: impl Fn(&Entry) -> String + 'static,
) -> gtk::ColumnViewColumn {
    let factory = gtk::SignalListItemFactory::new();
    let weak = weak.clone();
    factory.connect_setup(move |_, object| {
        let li = list_item(object);
        let label = gtk::Label::builder().xalign(xalign).ellipsize(pango::EllipsizeMode::End).build();
        label.add_css_class("secondary");
        li.set_child(Some(&label));
        attach(&label, li, &weak, false);
    });
    factory.connect_bind(move |_, object| {
        let li = list_item(object);
        if let (Some(item), Some(label)) = (li.item(), li.child().and_downcast::<gtk::Label>()) {
            label.set_label(&text(file_item(&item).entry()));
        }
    });
    let column = gtk::ColumnViewColumn::new(Some(title), Some(factory));
    column.set_fixed_width(width);
    column
}

/// Rótulo de cada grupo. Pulsarlo selecciona todo lo que contiene.
fn header_factory(weak: &Weak<Pane>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let list_header = |object: &glib::Object| object.clone().downcast::<gtk::ListHeader>().expect("ListHeader");
    let refresh = {
        let weak = weak.clone();
        move |header: &gtk::ListHeader| {
            let (Some(pane), Some(item)) = (weak.upgrade(), header.item()) else { return };
            let title = pane.grouping.borrow().as_ref().map(|g| g.title(file_item(&item).entry()));
            if let (Some(title), Some(label)) = (title, header.child().and_downcast::<gtk::Label>()) {
                label.set_label(&format!("{title} ({})", header.n_items()));
            }
        }
    };
    let (weak, update) = (weak.clone(), refresh.clone());
    factory.connect_setup(move |_, object| {
        let header = list_header(object);
        let label = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).build();
        label.add_css_class("group-title");
        let click = gtk::GestureClick::new();
        let (weak, target) = (weak.clone(), header.downgrade());
        click.connect_released(move |_, _, _, _| {
            if let (Some(pane), Some(header)) = (weak.upgrade(), target.upgrade()) {
                pane.selection.select_range(header.start(), header.n_items(), true);
            }
        });
        label.add_controller(click);
        header.set_child(Some(&label));
        header.connect_n_items_notify(update.clone());
    });
    factory.connect_bind(move |_, object| refresh(&list_header(object)));
    factory
}

/// Rellena una celda compuesta por un icono seguido de una etiqueta.
fn bind_icon_label(object: &glib::Object, weak: &Weak<Pane>) {
    let li = list_item(object);
    let (Some(item), Some(cell)) = (li.item(), li.child()) else { return };
    let entry = file_item(&item).entry();
    let image = cell.first_child().and_downcast::<gtk::Image>().expect("icono");
    let label = cell.last_child().and_downcast::<gtk::Label>().expect("etiqueta");
    image.set_from_gicon(&entry::icon(entry));
    image.set_opacity(if entry.hidden { 0.55 } else { 1.0 });
    let name = crate::entry::visible_name(&entry.name);
    label.set_label(&name);
    let location = weak.upgrade().filter(|p| p.is_searching() || p.is_home()).map(|p| p.location(entry));
    cell.set_tooltip_text(Some(&location.map_or(name.clone(), |l| format!("{name}\n{l}"))));
}

fn name_factory(weak: &Weak<Pane>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let (weak, bound) = (weak.clone(), weak.clone());
    factory.connect_setup(move |_, object| {
        let li = list_item(object);
        let cell = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        cell.append(&gtk::Image::builder().pixel_size(20).build());
        cell.append(&gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).build());
        li.set_child(Some(&cell));
        attach(&cell, li, &weak, true);
    });
    let weak = bound;
    factory.connect_bind(move |_, object| bind_icon_label(object, &weak));
    factory
}

fn grid_factory(size: i32, weak: &Weak<Pane>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let (weak, bound) = (weak.clone(), weak.clone());
    factory.connect_setup(move |_, object| {
        let li = list_item(object);
        let cell = gtk::Box::new(gtk::Orientation::Vertical, 6);
        cell.add_css_class("grid-cell");
        cell.set_size_request(size + 48, -1);
        // El hueco es fijo: ni el texto salta al llegar la miniatura ni se amplían las pequeñas.
        let image = gtk::Image::builder().pixel_size(size).width_request(size).height_request(size).build();
        image.set_halign(gtk::Align::Center);
        cell.append(&image);
        let label = gtk::Label::builder()
            .justify(gtk::Justification::Center)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .lines(2)
            .width_chars(12)
            .max_width_chars(12)
            .ellipsize(pango::EllipsizeMode::End)
            .valign(gtk::Align::Start)
            .build();
        cell.append(&label);
        li.set_child(Some(&cell));
        attach(&cell, li, &weak, true);
    });
    factory.connect_bind(move |_, object| {
        bind_icon_label(object, &bound);
        bind_thumbnail(object, size);
    });
    factory
}

/// Cambia el icono por la miniatura en cuanto esté, si la celda sigue mostrando ese archivo.
fn bind_thumbnail(object: &glib::Object, size: i32) {
    let li = list_item(object);
    let (Some(item), Some(cell)) = (li.item(), li.child()) else { return };
    let Some(image) = cell.first_child().and_downcast::<gtk::Image>() else { return };
    image.set_pixel_size(size);
    let scale = cell.scale_factor();
    let (li, bound, weak_cell) = (li.downgrade(), item.downgrade(), cell.downgrade());
    let interest = move || {
        let shown = li.upgrade().and_then(|li| li.item());
        let Some(cell) = weak_cell.upgrade().filter(|_| shown.is_some() && shown == bound.upgrade()) else {
            return thumbs::Interest::Gone;
        };
        let view = cell.ancestor(gtk::GridView::static_type()).filter(|_| cell.is_mapped());
        let on_screen = view.is_some_and(|view| {
            let area = graphene::Rect::new(0.0, 0.0, view.width() as f32, view.height() as f32);
            cell.compute_bounds(&view).is_some_and(|b| b.intersection(&area).is_some())
        });
        if on_screen { thumbs::Interest::Visible } else { thumbs::Interest::Hidden }
    };
    let image = image.downgrade();
    thumbs::request(file_item(&item).entry(), size * scale, interest, move |texture| {
        if let Some(image) = image.upgrade() {
            let side = texture.width().max(texture.height()) / scale;
            image.set_pixel_size(side.clamp(1, size));
            image.set_paintable(Some(texture));
        }
    });
}

/// Añade a una celda el menú contextual, el clic central y, si procede, arrastrar y soltar.
fn attach(widget: &impl IsA<gtk::Widget>, li: &gtk::ListItem, weak: &Weak<Pane>, draggable: bool) {
    let entry_of = {
        let li = li.downgrade();
        move || Some(file_item(&li.upgrade()?.item()?).entry().clone())
    };

    let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
    let (pane, item) = (weak.clone(), li.downgrade());
    right.connect_pressed(move |gesture, _, x, y| {
        let (Some(pane), Some(li), Some(widget)) = (pane.upgrade(), item.upgrade(), gesture.widget()) else {
            return;
        };
        gesture.set_state(gtk::EventSequenceState::Claimed);
        if !li.is_selected() {
            pane.selection.select_item(li.position(), true);
        }
        if let Some(p) = widget.compute_point(&pane.root, &graphene::Point::new(x as f32, y as f32)) {
            pane.emit(Event::Menu(p.x().into(), p.y().into()));
        }
    });
    widget.add_controller(right);

    let middle = gtk::GestureClick::builder().button(gdk::BUTTON_MIDDLE).build();
    let (pane, entry) = (weak.clone(), entry_of.clone());
    middle.connect_released(move |_, _, _, _| {
        if let (Some(pane), Some(entry)) = (pane.upgrade(), entry())
            && entry.is_dir
        {
            pane.emit(Event::OpenInNewTab(entry.path));
        }
    });
    widget.add_controller(middle);

    if !draggable {
        return;
    }
    widget.add_css_class("draggable");
    let drag = gtk::DragSource::builder().actions(gdk::DragAction::COPY | gdk::DragAction::MOVE).build();
    let (pane, item) = (weak.clone(), li.downgrade());
    drag.connect_prepare(move |source, _, _| {
        let (pane, li) = (pane.upgrade()?, item.upgrade()?);
        if pane.columns.enables_rubberband() {
            return None;
        }
        if !li.is_selected() {
            pane.selection.select_item(li.position(), true);
        }
        let entries = pane.selected();
        let icon = entry::icon(entries.first()?);
        let theme = gtk::IconTheme::for_display(&source.widget()?.display());
        let paintable =
            theme.lookup_by_gicon(&icon, 48, 1, gtk::TextDirection::None, gtk::IconLookupFlags::empty());
        source.set_icon(Some(&paintable), 24, 24);
        let files: Vec<gio::File> = entries.iter().map(|e| gio::File::for_path(&e.path)).collect();
        Some(gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()))
    });
    widget.add_controller(drag);

    let pane = weak.clone();
    widget.add_controller(drop_target(move || {
        let entry = entry_of()?;
        Some((pane.upgrade()?, entry.is_dir.then_some(entry.path)?))
    }));
}

/// Destino para soltar archivos. `dest` devuelve `None` donde no se puede soltar.
pub fn drop_target(dest: impl Fn() -> Option<(Rc<Pane>, PathBuf)> + Clone + 'static) -> gtk::DropTarget {
    let target =
        gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
    let check = dest.clone();
    target.connect_accept(move |target, drop| {
        check().is_some()
            && target.formats().is_some_and(|f| f.match_(&drop.formats()))
    });
    target.connect_drop(move |target, value, _, _| {
        let (Some((pane, dest)), Ok(list)) = (dest(), value.get::<gdk::FileList>()) else { return false };
        let files: Vec<PathBuf> = list.files().iter().filter_map(|f| f.path()).collect();
        if files.is_empty() || files.contains(&dest) {
            return false;
        }
        let copy_only =
            target.current_drop().is_some_and(|d| !d.actions().contains(gdk::DragAction::MOVE));
        pane.emit(Event::Dropped { files, dest, copy_only });
        true
    });
    target
}
