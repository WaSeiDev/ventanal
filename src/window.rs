//! Ventana principal: pestañas, barras, atajos y las acciones sobre archivos.

use crate::archive::{self, Format};
use crate::conflict::{self, Conflict};
use crate::entry::{self, Entry};
use crate::filters;
use crate::group::{self, Group};
use crate::home;
use crate::i18n;
use crate::menu::Menu;
use crate::ops::{self, Kind, Outcome, Progress};
use crate::pane::{COLUMNS, Event, Pane, ViewMode, drop_target};
use crate::pins;
use crate::preview::Preview;
use crate::progress_window::ProgressWindow;
use crate::quick::QuickLook;
use crate::rename;
use crate::rename_dialog;
use crate::session;
use crate::settings::Settings;
use crate::sidebar::{self, Sidebar};
use crate::speed::Speed;
use crate::suggest::Suggestions;
use crate::templates;
use crate::{tr, trn};
use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const GNOME_COPIED: &str = "x-special/gnome-copied-files";
const URI_LIST: &str = "text/uri-list";
/// Cuánto hay que esperar sobre una pestaña, arrastrando, para que se abra.
const TAB_HOVER: Duration = Duration::from_millis(600);

struct Tab {
    pane: Rc<Pane>,
    header: gtk::Box,
    label: gtk::Label,
}

thread_local! {
    /// La última ventana usada: ahí se abre lo que piden otras aplicaciones.
    static RECENT: RefCell<Weak<Window>> = RefCell::default();
}

enum Undo {
    /// (ruta actual, ruta anterior)
    Move(Vec<(PathBuf, PathBuf)>),
    Trash(Vec<PathBuf>),
    /// (acceso directo, destino)
    Link(Vec<(PathBuf, PathBuf)>),
    /// (nombre actual, nombre anterior), a deshacer todos a la vez
    Rename(Vec<(PathBuf, PathBuf)>),
}

pub struct Window {
    me: Weak<Window>,
    win: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    tabs: RefCell<Vec<Tab>>,
    current: Cell<usize>,
    /// Cambia al entrar, salir o soltar en una pestaña: así caduca la espera anterior.
    tab_hover: Cell<u32>,
    tab_box: gtk::Box,
    pages: gtk::Stack,
    sidebar: Rc<Sidebar>,
    preview: Rc<Preview>,
    /// La vista rápida, mientras está abierta.
    quick: RefCell<Option<QuickLook>>,
    preview_split: gtk::Paned,
    preview_button: gtk::Button,
    preview_width: Cell<i32>,
    back: gtk::Button,
    forward: gtk::Button,
    up: gtk::Button,
    address: gtk::Stack,
    crumbs: gtk::Box,
    crumb_scroll: gtk::ScrolledWindow,
    path_entry: gtk::Entry,
    suggestions: OnceCell<Rc<Suggestions>>,
    search: gtk::SearchEntry,
    filter_button: gtk::Button,
    filter_bar: gtk::Box,
    /// Tipo, fecha y tamaño.
    filter_picks: [gtk::DropDown; 3],
    /// Mientras los botones se ponen al día no se aplica lo que dicen a medias.
    syncing_filters: Cell<bool>,
    needs_selection: Vec<gtk::Button>,
    /// No sirven en Inicio, que no es una carpeta.
    needs_folder: [gtk::Button; 2],
    rename: gtk::Button,
    status: gtk::Label,
    free: gtk::Label,
    view_buttons: [gtk::Button; 2],
    operations: ProgressWindow,
    running: RefCell<Vec<Arc<Progress>>>,
    undo: RefCell<Vec<Undo>>,
    show_hidden: Rc<Cell<bool>>,
    view: Cell<ViewMode>,
    /// Sus pestañas son las que se recuperarán: solo una ventana abierta sin pedir nada concreto.
    keeps_session: Cell<bool>,
}

fn icon_button(icon: &str, tip: &str) -> gtk::Button {
    let button = gtk::Button::builder().icon_name(icon).tooltip_text(tip).build();
    button.add_css_class("flat");
    button
}

fn drop_button(icon: &str, label: &str) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&gtk::Label::new(Some(label)));
    let arrow = gtk::Image::from_icon_name("pan-down-symbolic");
    arrow.set_pixel_size(10);
    content.append(&arrow);
    let button = gtk::Button::builder().child(&content).build();
    button.add_css_class("flat");
    button
}

fn bar(class: &str, spacing: i32) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    bar.add_css_class(class);
    bar
}

fn paths(entries: &[Entry]) -> Vec<PathBuf> {
    ops::outermost(entries.iter().map(|e| e.path.clone()).collect())
}

impl Window {
    pub fn open(app: &adw::Application, paths: Vec<PathBuf>) {
        // Con otra ventana abierta, recuperar las pestañas solo las duplicaría.
        let plain = paths.is_empty() && app.windows().is_empty();
        let this = Self::build(app);
        let restored = session::load().filter(|_| plain);
        if let Some((tabs, active)) = &restored {
            for path in tabs {
                this.add_tab(path.clone());
            }
            this.select_tab(*active);
        }
        for path in paths {
            let absolute = std::path::absolute(&path).unwrap_or(path);
            if home::is_page(&absolute) || absolute.is_dir() {
                this.add_tab(absolute);
            } else {
                // Un archivo: se abre su carpeta con él seleccionado.
                this.add_tab(absolute.parent().map_or_else(glib::home_dir, Path::to_owned));
                this.pane().reveal(vec![absolute]);
            }
        }
        if this.tabs.borrow().is_empty() {
            this.add_tab(home::page());
        }
        // Ahora y no antes: a medio recuperar se guardaría una lista incompleta.
        this.keeps_session.set(plain);
        this.save_session();
        this.win.present();
        this.pane().focus();
    }

    /// Muestra carpetas a petición de otra aplicación, con los elementos indicados seleccionados.
    /// Usa pestañas de la última ventana o, si no hay, abre una.
    pub fn show(
        app: &adw::Application,
        folders: Vec<(PathBuf, Vec<PathBuf>)>,
        startup_id: &str,
        properties: bool,
    ) {
        let this = RECENT.with_borrow(Weak::upgrade).unwrap_or_else(|| Self::build(app));
        let mut targets = Vec::new();
        for (folder, items) in folders {
            let open = this.tabs.borrow().iter().position(|t| t.pane.path() == folder);
            match open {
                Some(index) => this.select_tab(index),
                None => this.add_tab(folder.clone()),
            }
            if !items.is_empty() {
                this.pane().reveal(items.clone());
            }
            targets.extend(items);
        }
        if !startup_id.is_empty() {
            // Permiso del compositor para pasar al frente.
            this.win.set_startup_id(startup_id);
        }
        this.win.present();
        this.pane().focus();
        targets.retain(|t| ops::exists(t));
        if properties && !targets.is_empty() {
            this.properties_of(targets);
        }
    }

    fn build(app: &adw::Application) -> Rc<Self> {
        let settings = Settings::load();
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        let tiling = ["hyprland", "sway", "niri", "river"].iter().any(|d| desktop.contains(d));
        let win = adw::ApplicationWindow::builder()
            .application(app)
            .title(tr!("Explorador de archivos"))
            .icon_name("dev.waseidel.Ventanal")
            .default_width(1180)
            .default_height(720)
            // Estos compositores ya dibujan borde, sombra y redondeo.
            .decorated(!tiling)
            .build();
        win.add_css_class("ventanal");

        // Fila 1: pestañas y botones de ventana.
        let strip = bar("tab-strip", 0);
        let tab_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        let tab_scroll = gtk::ScrolledWindow::builder()
            .child(&tab_box)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(true)
            .build();
        strip.append(&tab_scroll);
        let new_tab = icon_button("list-add-symbolic", tr!("Nueva pestaña (Ctrl+T)"));
        strip.append(&new_tab);
        strip.append(&gtk::Box::builder().hexpand(true).build());
        let minimize = icon_button("window-minimize-symbolic", tr!("Minimizar"));
        let maximize = icon_button("window-maximize-symbolic", tr!("Maximizar"));
        let close = icon_button("window-close-symbolic", tr!("Cerrar"));
        close.add_css_class("close");
        for button in [&minimize, &maximize, &close] {
            button.add_css_class("caption");
            button.set_valign(gtk::Align::Start);
            strip.append(button);
        }
        // Un compositor de mosaico no minimiza: el botón no haría nada.
        minimize.set_visible(!tiling);
        let handle = gtk::WindowHandle::builder().child(&strip).build();

        // Fila 2: navegación, ruta y búsqueda.
        let nav = bar("nav-bar", 4);
        let back = icon_button("go-previous-symbolic", tr!("Atrás (Alt+Izquierda)"));
        let forward = icon_button("go-next-symbolic", tr!("Adelante (Alt+Derecha)"));
        let up = icon_button("go-up-symbolic", tr!("Subir un nivel (Alt+Arriba)"));
        let refresh = icon_button("view-refresh-symbolic", tr!("Actualizar (F5)"));
        for button in [&back, &forward, &up, &refresh] {
            nav.append(button);
        }
        let crumbs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let crumb_scroll = gtk::ScrolledWindow::builder()
            .child(&crumbs)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .build();
        let path_entry = gtk::Entry::builder().hexpand(true).build();
        let address = gtk::Stack::builder().hexpand(true).build();
        address.add_css_class("address");
        address.add_named(&crumb_scroll, Some("crumbs"));
        address.add_named(&path_entry, Some("entry"));
        nav.append(&address);
        let search = gtk::SearchEntry::builder().width_request(240).margin_start(6).build();
        search.add_css_class("search");
        nav.append(&search);
        let filter_button = gtk::Button::with_label(tr!("Filtros"));
        filter_button.add_css_class("flat");
        filter_button.set_tooltip_text(Some(tr!("Filtrar por tipo, fecha y tamaño")));
        nav.append(&filter_button);

        let filter_bar = bar("filter-bar", 8);
        let filter_picks = [&filters::KINDS[..], &filters::DATES[..], &filters::SIZES[..]].map(|names| {
            let names: Vec<&str> = names.iter().map(|name| i18n::text(name)).collect();
            let pick = gtk::DropDown::from_strings(&names);
            filter_bar.append(&pick);
            pick
        });
        let clear_filters = gtk::Button::with_label(tr!("Quitar filtros"));
        clear_filters.add_css_class("flat");
        filter_bar.append(&clear_filters);
        filter_bar.set_visible(false);

        // Fila 3: comandos.
        let commands = bar("command-bar", 2);
        let new_button = drop_button("list-add-symbolic", tr!("Nuevo"));
        let cut = icon_button("edit-cut-symbolic", tr!("Cortar (Ctrl+X)"));
        let copy = icon_button("edit-copy-symbolic", tr!("Copiar (Ctrl+C)"));
        let paste = icon_button("edit-paste-symbolic", tr!("Pegar (Ctrl+V)"));
        let rename = icon_button("document-edit-symbolic", tr!("Cambiar nombre (F2)"));
        let trash = icon_button("user-trash-symbolic", tr!("Eliminar (Supr)"));
        let sort = drop_button("view-sort-ascending-symbolic", tr!("Ordenar"));
        let view = drop_button("view-grid-symbolic", tr!("Ver"));
        commands.append(&new_button);
        commands.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        for button in [&cut, &copy, &paste, &rename, &trash] {
            commands.append(button);
        }
        commands.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        commands.append(&sort);
        commands.append(&view);
        commands.append(&gtk::Box::builder().hexpand(true).build());
        let preview_button = icon_button("sidebar-show-right-symbolic", tr!("Panel de vista previa (Alt+P)"));
        commands.append(&preview_button);

        // Barra de estado.
        let status_bar = bar("status-bar", 12);
        let status = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(pango::EllipsizeMode::End).build();
        let free = gtk::Label::new(None);
        let details = icon_button("view-list-symbolic", tr!("Detalles"));
        let icons = icon_button("view-grid-symbolic", tr!("Iconos grandes"));
        status_bar.append(&status);
        status_bar.append(&free);
        let toggles = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        toggles.append(&details);
        toggles.append(&icons);
        status_bar.append(&toggles);

        let operations = ProgressWindow::new(&win);
        let this = Rc::new_cyclic(|me: &Weak<Window>| {
            let weak = me.clone();
            let sidebar = Sidebar::new(move |event| {
                let Some(this) = weak.upgrade() else { return };
                match event {
                    sidebar::Event::Open(path) => this.pane().navigate(path),
                    sidebar::Event::OpenInNewTab(path) => this.add_tab(path),
                    sidebar::Event::PinMenu(path, x, y) => this.pin_menu(&this.sidebar.root, path, x, y),
                    sidebar::Event::Error(e) => this.toast(&e),
                }
            });
            Window {
                me: me.clone(),
                win,
                toasts: adw::ToastOverlay::new(),
                tabs: RefCell::default(),
                current: Cell::new(0),
                tab_hover: Cell::new(0),
                tab_box,
                pages: gtk::Stack::new(),
                sidebar,
                preview: Preview::new(),
                quick: RefCell::default(),
                preview_split: gtk::Paned::new(gtk::Orientation::Horizontal),
                preview_button,
                preview_width: Cell::new(settings.preview_width),
                back,
                forward,
                up,
                address,
                crumbs,
                crumb_scroll,
                path_entry,
                suggestions: OnceCell::new(),
                search,
                filter_button,
                filter_bar,
                filter_picks,
                syncing_filters: Cell::new(false),
                needs_selection: vec![cut.clone(), copy.clone(), trash.clone()],
                needs_folder: [new_button.clone(), paste.clone()],
                rename,
                status,
                free,
                view_buttons: [details, icons],
                operations,
                running: RefCell::default(),
                undo: RefCell::default(),
                show_hidden: Rc::new(Cell::new(settings.show_hidden)),
                view: Cell::new(settings.view),
                keeps_session: Cell::new(false),
            }
        });

        this.sidebar.root.add_css_class("side-bg");
        this.preview.root.set_visible(false);
        let split = &this.preview_split;
        split.set_start_child(Some(&this.pages));
        split.set_end_child(Some(&this.preview.root));
        split.set_resize_end_child(false);
        split.set_shrink_start_child(false);
        split.set_shrink_end_child(false);
        let paned = gtk::Paned::builder()
            .start_child(&this.sidebar.root)
            .end_child(&this.preview_split)
            .resize_start_child(false)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .position(240)
            .vexpand(true)
            .build();
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
        layout.append(&handle);
        layout.append(&nav);
        layout.append(&commands);
        layout.append(&this.filter_bar);
        layout.append(&paned);
        layout.append(&status_bar);
        this.toasts.set_child(Some(&layout));
        this.win.set_content(Some(&this.toasts));

        this.on(&new_tab, |w| w.add_tab(home::page()));
        this.on(&minimize, |w| w.win.minimize());
        this.on(&maximize, |w| if w.win.is_maximized() { w.win.unmaximize() } else { w.win.maximize() });
        this.on(&close, |w| w.win.close());
        this.on(&this.back, |w| w.pane().go_back());
        this.on(&this.forward, |w| w.pane().go_forward());
        this.on(&this.up, |w| w.pane().go_up());
        this.on(&refresh, |w| w.pane().load());
        this.on(&this.filter_button, |w| {
            // Ocultar la barra quita los filtros: activos y sin verse despistarían.
            if w.filter_bar.is_visible() {
                w.clear_filters();
                w.filter_bar.set_visible(false);
                w.pane().focus();
            } else {
                w.filter_bar.set_visible(true);
                w.filter_picks[0].grab_focus();
            }
        });
        this.on(&clear_filters, |w| {
            w.clear_filters();
            w.pane().focus();
        });
        for pick in &this.filter_picks {
            let weak = this.me.clone();
            pick.connect_selected_notify(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.apply_filters();
                }
            });
        }
        this.on(&cut, |w| w.copy_selection(Kind::Move));
        this.on(&copy, |w| w.copy_selection(Kind::Copy));
        this.on(&paste, |w| w.paste());
        this.on(&this.rename, |w| w.rename_selected());
        this.on(&trash, |w| w.delete_selected(false));
        this.on(&this.preview_button, |w| w.toggle_preview());
        this.on(&this.view_buttons[0], |w| w.set_view(ViewMode::Details));
        this.on(&this.view_buttons[1], |w| w.set_view(ViewMode::Large));
        this.menu_on(&new_button, |w, menu| {
            w.item(menu, "folder-new-symbolic", tr!("Carpeta"), tr!("Ctrl+Mayús+N"), true, |w| w.create(true));
            w.item(menu, "document-new-symbolic", tr!("Documento de texto"), "", true, |w| w.create(false));
            menu.separator();
            let templates = templates::all(&templates::folder());
            if !templates.is_empty() {
                let list = menu.scrolled();
                for template in templates {
                    let (icon, name) = (entry::icon(&template), entry::visible_name(&template.name));
                    list.file(&icon, &name, w.act_from_menu(move |w| w.create_from(&template)));
                }
                menu.separator();
            }
            w.item(menu, "folder-templates-symbolic", tr!("Abrir la carpeta de plantillas"), "", true, |w| {
                w.open_templates();
            });
        });
        this.menu_on(&sort, |w, menu| w.fill_sort_menu(menu));
        this.menu_on(&view, |w, menu| w.fill_view_menu(menu));
        this.connect_fields();
        this.connect_keys();
        this.connect_theme();
        this.connect_close();
        this.connect_preview(settings.preview);
        RECENT.set(this.me.clone());
        let weak = this.me.clone();
        this.win.connect_is_active_notify(move |win| {
            if win.is_active() {
                RECENT.set(weak.clone());
            }
        });
        this
    }

    // --- Utilidades de conexión ---

    fn on(&self, button: &gtk::Button, action: impl Fn(&Rc<Window>) + 'static) {
        let weak = self.me.clone();
        button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                action(&this);
            }
        });
    }

    fn menu_on(&self, button: &gtk::Button, fill: impl Fn(&Rc<Window>, &Menu) + 'static) {
        let weak = self.me.clone();
        button.connect_clicked(move |button| {
            if let Some(this) = weak.upgrade() {
                let menu = Menu::new(button);
                fill(&this, &menu);
                menu.popup();
            }
        });
    }

    /// Envuelve una acción para que no mantenga viva la ventana.
    fn act(&self, action: impl Fn(&Rc<Window>) + 'static) -> impl Fn() + 'static {
        let weak = self.me.clone();
        move || {
            if let Some(this) = weak.upgrade() {
                action(&this);
            }
        }
    }

    /// El menú desaparece al pulsar; si nadie recoge el foco, acaba en la «X» de la pestaña y un
    /// Intro de más cerraría la ventana.
    fn act_from_menu(&self, action: impl Fn(&Rc<Window>) + 'static) -> impl Fn() + 'static {
        self.act(move |w| {
            w.pane().focus();
            action(w);
        })
    }

    fn item(
        &self,
        menu: &Menu,
        icon: &str,
        label: &str,
        keys: &str,
        enabled: bool,
        action: impl Fn(&Rc<Window>) + 'static,
    ) {
        menu.item(icon, label, keys, enabled, self.act_from_menu(action));
    }

    fn connect_fields(self: &Rc<Self>) {
        let weak = self.me.clone();
        self.search.connect_search_changed(move |entry| {
            if let Some(this) = weak.upgrade() {
                this.pane().set_query(&entry.text());
            }
        });
        let weak = self.me.clone();
        self.search.connect_stop_search(move |entry| {
            entry.set_text("");
            if let Some(this) = weak.upgrade() {
                this.pane().focus();
            }
        });
        let weak = self.me.clone();
        self.search.connect_activate(move |_| {
            if let Some(this) = weak.upgrade() {
                this.pane().focus();
            }
        });

        let weak = self.me.clone();
        self.path_entry.connect_activate(move |entry| {
            if let Some(this) = weak.upgrade() {
                this.go_to_typed(&entry.text());
            }
        });
        let (resolve, hidden, open) = (self.me.clone(), self.show_hidden.clone(), self.me.clone());
        let suggestions = Suggestions::attach(
            &self.path_entry,
            move |typed| resolve.upgrade().map(|this| this.typed_path(typed)).unwrap_or_default(),
            move || hidden.get(),
            move |text| {
                if let Some(this) = open.upgrade() {
                    this.go_to_typed(text);
                }
            },
        );
        let _ = self.suggestions.set(suggestions);
        let leave = gtk::EventControllerFocus::new();
        let weak = self.me.clone();
        leave.connect_leave(move |_| {
            if let Some(this) = weak.upgrade() {
                this.address.set_visible_child_name("crumbs");
                if let Some(suggestions) = this.suggestions.get() {
                    suggestions.hide();
                }
            }
        });
        self.path_entry.add_controller(leave);
        // Pulsar el hueco a la derecha de la ruta permite escribirla.
        let click = gtk::GestureClick::new();
        let weak = self.me.clone();
        click.connect_released(move |_, _, _, _| {
            if let Some(this) = weak.upgrade() {
                this.edit_path();
            }
        });
        self.crumb_scroll.add_controller(click);
        // Al cambiar de carpeta se ve siempre el final de una ruta larga.
        self.crumb_scroll.hadjustment().connect_changed(|a| a.set_value(a.upper() - a.page_size()));
    }

    fn connect_theme(self: &Rc<Self>) {
        let style = adw::StyleManager::default();
        let apply = glib::clone!(
            #[weak(rename_to = win)]
            self.win,
            #[weak(rename_to = floating)]
            self.operations.win,
            move |style: &adw::StyleManager| {
                let (add, remove) = if style.is_dark() { ("dark", "light") } else { ("light", "dark") };
                for win in [win.upcast_ref::<gtk::Window>(), floating.upcast_ref()] {
                    win.add_css_class(add);
                    win.remove_css_class(remove);
                }
            }
        );
        apply(&style);
        style.connect_dark_notify(apply);
    }

    fn connect_close(self: &Rc<Self>) {
        // Esta es la única referencia fuerte a la ventana: vive hasta que se cierra.
        let keep = RefCell::new(Some(self.clone()));
        self.win.connect_close_request(move |_| {
            let Some(this) = keep.borrow().clone() else { return glib::Propagation::Proceed };
            if !this.running.borrow().is_empty() {
                this.confirm_close();
                return glib::Propagation::Stop;
            }
            let preview = this.preview.root.is_visible();
            if preview {
                this.remember_preview();
            }
            Settings {
                view: this.view.get(),
                show_hidden: this.show_hidden.get(),
                preview,
                preview_width: this.preview_width.get(),
            }
            .save();
            this.save_session();
            keep.take();
            glib::Propagation::Proceed
        });
    }

    fn confirm_close(self: &Rc<Self>) {
        let dialog = adw::AlertDialog::new(
            Some(tr!("Hay operaciones en curso")),
            Some(tr!("Si cierras ahora se cancelarán. Lo que ya se haya copiado se conserva.")),
        );
        dialog.add_responses(&[("wait", tr!("Seguir copiando")), ("cancel", tr!("Cancelar y cerrar"))]);
        dialog.set_response_appearance("cancel", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("wait"));
        dialog.set_close_response("wait");
        let this = self.clone();
        glib::spawn_future_local(async move {
            if dialog.choose_future(Some(&this.win)).await == "cancel" {
                for progress in this.running.borrow().iter() {
                    progress.cancel.store(true, Relaxed);
                }
                // Espera a que los hilos limpien sus archivos temporales.
                while !this.running.borrow().is_empty() {
                    glib::timeout_future(Duration::from_millis(30)).await;
                }
                this.win.close();
            }
        });
    }

    fn connect_keys(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = self.me.clone();
        keys.connect_key_pressed(move |_, key, _, state| match weak.upgrade() {
            Some(this) if this.handle_key(key, state) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        });
        self.win.add_controller(keys);
        // Botones laterales del ratón.
        for (button, forward) in [(8, false), (9, true)] {
            let click = gtk::GestureClick::builder().button(button).build();
            let weak = self.me.clone();
            click.connect_pressed(move |_, _, _, _| {
                if let Some(this) = weak.upgrade() {
                    if forward { this.pane().go_forward() } else { this.pane().go_back() }
                }
            });
            self.win.add_controller(click);
        }
    }

    fn handle_key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> bool {
        use gdk::ModifierType as M;
        let (ctrl, alt, shift) =
            (state.contains(M::CONTROL_MASK), state.contains(M::ALT_MASK), state.contains(M::SHIFT_MASK));
        if self.win.visible_dialog().is_some() {
            return false;
        }
        let focus = gtk::prelude::GtkWindowExt::focus(&self.win);
        let editing = focus.as_ref().is_some_and(|f| f.is::<gtk::Text>() || f.is::<gtk::TextView>());
        let in_files = focus.as_ref().is_some_and(|f| {
            f.is_ancestor(&self.pages) && f.ancestor(gtk::Popover::static_type()).is_none()
        });
        let pane = self.pane();
        let lower = key.to_lower();
        match (lower, ctrl, alt, shift) {
            (gdk::Key::t, true, false, false) => self.add_tab(home::page()),
            (gdk::Key::w, true, false, false) => self.close_tab(self.current.get()),
            (gdk::Key::n, true, false, false) => {
                if let Some(app) = self.win.application().and_downcast::<adw::Application>() {
                    Window::open(&app, vec![pane.path()]);
                }
            }
            (gdk::Key::n, true, false, true) => self.create(true),
            (gdk::Key::l, true, false, false) | (gdk::Key::F4, false, false, false) => self.edit_path(),
            (gdk::Key::f, true, false, false) | (gdk::Key::F3, false, false, false) => {
                self.search.grab_focus();
            }
            (gdk::Key::h, true, false, false) => self.toggle_hidden(),
            (gdk::Key::Tab, true, false, false) => self.cycle_tab(1),
            (gdk::Key::Tab | gdk::Key::ISO_Left_Tab, true, false, true) => self.cycle_tab(-1),
            (gdk::Key::F5, false, false, false) | (gdk::Key::r, true, false, false) => pane.load(),
            (gdk::Key::Left, false, true, false) => pane.go_back(),
            (gdk::Key::Right, false, true, false) => pane.go_forward(),
            (gdk::Key::Up, false, true, false) => pane.go_up(),
            (gdk::Key::Escape, false, false, false) if editing && self.address.visible_child_name().as_deref() == Some("entry") => {
                pane.focus();
            }
            (gdk::Key::p, false, true, false) => self.toggle_preview(),
            (gdk::Key::Escape, false, false, false) if focus.as_ref().is_some_and(|f| self.preview.has_focus(f)) => {
                pane.focus();
            }
            // A partir de aquí, atajos que en un campo de texto significan otra cosa.
            _ if editing => return false,
            (gdk::Key::x, true, false, false) => self.copy_selection(Kind::Move),
            (gdk::Key::c, true, false, false) => self.copy_selection(Kind::Copy),
            (gdk::Key::c, true, false, true) => self.copy_as_path(),
            (gdk::Key::v, true, false, false) => self.paste(),
            (gdk::Key::z, true, false, false) => self.undo_last(),
            (gdk::Key::a, true, false, false) => pane.select_all(),
            // Escribiendo un nombre, el espacio es parte de él.
            (gdk::Key::space, false, false, false) if in_files && !pane.typing() && !pane.selected().is_empty() => {
                self.quick_look();
            }
            (gdk::Key::F2, false, false, false) => self.rename_selected(),
            (gdk::Key::Delete | gdk::Key::KP_Delete, false, false, _) => self.delete_selected(shift),
            (gdk::Key::BackSpace, false, false, false) => pane.go_back(),
            (gdk::Key::Return, false, true, false) => self.properties(),
            (gdk::Key::Menu, false, false, false) | (gdk::Key::F10, false, false, true) => {
                self.context_menu(60.0, 60.0);
            }
            (_, false, false, _) if in_files => match key.to_unicode() {
                Some(c) if c.is_alphanumeric() || (pane.typing() && !c.is_control()) => pane.type_ahead(c),
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    // --- Pestañas ---

    fn pane(&self) -> Rc<Pane> {
        self.tabs.borrow()[self.current.get()].pane.clone()
    }

    fn add_tab(self: &Rc<Self>, path: PathBuf) {
        let weak = self.me.clone();
        let pane = Pane::new(path, self.view.get(), self.show_hidden.clone(), move |pane, event| {
            if let Some(this) = weak.upgrade() {
                this.pane_event(pane, event);
            }
        });
        let label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .width_chars(18)
            .max_width_chars(18)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        // hexpand explícito: si no, el de la etiqueta se propaga y la pestaña ocupa toda la barra.
        let header = gtk::Box::builder().spacing(8).hexpand(false).build();
        header.add_css_class("tab");
        let icon = gtk::Image::from_gicon(&gio::ThemedIcon::from_names(&["folder-yellow", "folder"]));
        header.append(&icon);
        header.append(&label);
        let close = icon_button("window-close-symbolic", tr!("Cerrar pestaña (Ctrl+W)"));
        close.set_valign(gtk::Align::Center);
        header.append(&close);

        let (weak, target) = (self.me.clone(), header.downgrade());
        let index = move || {
            let (this, header) = (weak.upgrade()?, target.upgrade()?);
            let index = this.tabs.borrow().iter().position(|t| t.header == header)?;
            Some((this, index))
        };
        let find = index.clone();
        close.connect_clicked(move |_| {
            if let Some((this, i)) = find() {
                this.close_tab(i);
            }
        });
        for button in [gdk::BUTTON_PRIMARY, gdk::BUTTON_MIDDLE] {
            let click = gtk::GestureClick::builder().button(button).build();
            let find = index.clone();
            click.connect_released(move |_, _, _, _| {
                if let Some((this, i)) = find() {
                    if button == gdk::BUTTON_MIDDLE { this.close_tab(i) } else { this.select_tab(i) }
                }
            });
            header.add_controller(click);
        }

        // Soltar en la pestaña lleva los archivos a su carpeta; esperar encima la abre.
        let target = Rc::downgrade(&pane);
        header.add_controller(drop_target(move || {
            let pane = target.upgrade().filter(|p| !p.is_home())?;
            let dest = pane.path();
            Some((pane, dest))
        }));
        let hover = gtk::DropControllerMotion::new();
        let find = index.clone();
        hover.connect_enter(move |_, _, _| {
            let Some((this, _)) = find() else { return };
            let (id, find) = (this.end_tab_hover(), find.clone());
            glib::timeout_add_local_once(TAB_HOVER, move || {
                if let Some((this, i)) = find()
                    && this.tab_hover.get() == id
                    && this.current.get() != i
                {
                    this.select_tab(i);
                }
            });
        });
        let weak = self.me.clone();
        hover.connect_leave(move |_| {
            if let Some(this) = weak.upgrade() {
                this.end_tab_hover();
            }
        });
        header.add_controller(hover);

        self.tab_box.append(&header);
        self.pages.add_child(&pane.root);
        self.tabs.borrow_mut().push(Tab { pane, header, label });
        self.select_tab(self.tabs.borrow().len() - 1);
    }

    fn end_tab_hover(&self) -> u32 {
        self.tab_hover.set(self.tab_hover.get().wrapping_add(1));
        self.tab_hover.get()
    }

    fn select_tab(self: &Rc<Self>, index: usize) {
        self.current.set(index);
        let pane = self.pane();
        self.pages.set_visible_child(&pane.root);
        for (i, tab) in self.tabs.borrow().iter().enumerate() {
            if i == index {
                tab.header.add_css_class("current");
            } else {
                tab.header.remove_css_class("current");
            }
        }
        self.view.set(pane.folder_mode());
        // Primero el texto de búsqueda propio de la pestaña, para no filtrar con el de otra.
        self.search.set_text(&pane.query());
        self.sync_filters();
        self.sync_location();
        self.sync_status();
        pane.focus();
    }

    fn cycle_tab(self: &Rc<Self>, step: isize) {
        let n = self.tabs.borrow().len() as isize;
        self.select_tab((self.current.get() as isize + step).rem_euclid(n) as usize);
    }

    fn close_tab(self: &Rc<Self>, index: usize) {
        if self.tabs.borrow().len() == 1 {
            return self.win.close();
        }
        let tab = self.tabs.borrow_mut().remove(index);
        let current = self.current.get();
        let next = if index < current { current - 1 } else { current.min(self.tabs.borrow().len() - 1) };
        self.select_tab(next);
        self.tab_box.remove(&tab.header);
        self.pages.remove(&tab.pane.root);
        self.save_session();
    }

    /// Se guarda con cada cambio: al cerrar la sesión del escritorio nadie avisa a las ventanas.
    fn save_session(&self) {
        if self.keeps_session.get() && session::enabled() {
            let tabs: Vec<PathBuf> = self.tabs.borrow().iter().map(|t| t.pane.path()).collect();
            session::save(&tabs, self.current.get());
        }
    }

    fn toggle_session(&self) {
        let on = !session::enabled();
        if on {
            self.keeps_session.set(true);
            session::save(&[self.pane().path()], 0);
            self.save_session();
        } else {
            session::disable();
        }
    }

    fn pane_event(self: &Rc<Self>, pane: &Rc<Pane>, event: Event) {
        let active = self.tabs.borrow().get(self.current.get()).is_some_and(|t| Rc::ptr_eq(&t.pane, pane));
        match event {
            Event::Navigated => {
                if active {
                    self.search.set_text("");
                    self.sync_filters();
                }
                self.sync_location();
            }
            Event::Changed if active => self.sync_status(),
            Event::Changed => {}
            Event::Open(entries) => self.open_entries(&entries),
            Event::OpenInNewTab(path) => self.add_tab(path),
            Event::PinMenu(path, x, y) => self.pin_menu(&pane.root, path, x, y),
            Event::Menu(x, y) => self.context_menu(x, y),
            Event::Dropped { files, dest, copy_only } => {
                // Al soltar GTK no avisa de la salida.
                self.end_tab_hover();
                if ops::inside_trash(&dest) && !copy_only {
                    return self.transfer(Kind::Move, files, dest);
                }
                // Como Windows: mover dentro del mismo disco, copiar entre discos.
                let local = files.iter().all(|f| ops::same_device(f, &dest));
                let kind = if copy_only || !local { Kind::Copy } else { Kind::Move };
                if kind == Kind::Move && files.iter().all(|f| ops::already_in(f, &dest)) {
                    return;
                }
                self.transfer(kind, files, dest);
            }
        }
    }

    // --- Barras ---

    fn apply_filters(&self) {
        if self.syncing_filters.get() {
            return;
        }
        let [kind, date, size] = self.filter_picks.each_ref().map(gtk::DropDown::selected);
        self.pane().set_filters(filters::Choice { kind, date, size });
    }

    fn clear_filters(&self) {
        for pick in &self.filter_picks {
            pick.set_selected(0);
        }
    }

    /// Los botones enseñan los filtros de la pestaña abierta.
    fn sync_filters(&self) {
        let choice = self.pane().filters();
        self.syncing_filters.set(true);
        for (pick, value) in self.filter_picks.iter().zip([choice.kind, choice.date, choice.size]) {
            pick.set_selected(value);
        }
        self.syncing_filters.set(false);
        if choice != filters::Choice::default() {
            self.filter_bar.set_visible(true);
        }
    }

    fn sync_location(self: &Rc<Self>) {
        for tab in self.tabs.borrow().iter() {
            tab.label.set_label(&entry::folder_title(&tab.pane.path()));
            let path = tab.pane.path();
            let tip = if tab.pane.is_home() { tr!("Inicio").into() } else { path.to_string_lossy() };
            tab.header.set_tooltip_text(Some(&tip));
        }
        let pane = self.pane();
        let path = pane.path();
        let title = entry::folder_title(&path);
        self.win.set_title(Some(&title));
        self.search.set_placeholder_text(Some(&tr!("Buscar en {folder}", folder = title)));
        self.back.set_sensitive(pane.can_go_back());
        self.forward.set_sensitive(pane.can_go_forward());
        self.up.set_sensitive(path.parent().is_some() && !pane.is_home());
        for button in &self.needs_folder {
            button.set_sensitive(!pane.is_home());
        }
        self.sidebar.set_current(&path);
        self.save_session();
        self.address.set_visible_child_name("crumbs");

        while let Some(child) = self.crumbs.first_child() {
            self.crumbs.remove(&child);
        }
        // La ruta empieza en Inicio, en la carpeta personal, en la Papelera o en la raíz.
        let anchors = [home::page(), ops::trash_files_dir(), glib::home_dir()];
        let base = anchors.into_iter().find(|a| path.starts_with(a)).unwrap_or_else(|| "/".into());
        let mut trail: Vec<&Path> = path.ancestors().take_while(|p| p.starts_with(&base)).collect();
        trail.reverse();
        for (i, step) in trail.into_iter().enumerate() {
            if i > 0 {
                let arrow = gtk::Image::from_icon_name("go-next-symbolic");
                arrow.add_css_class("crumb-sep");
                self.crumbs.append(&arrow);
            }
            let button = gtk::Button::with_label(&entry::folder_title(step));
            button.add_css_class("flat");
            button.set_valign(gtk::Align::Center);
            let target = step.to_owned();
            self.on(&button, move |w| w.pane().navigate(target.clone()));
            let middle = gtk::GestureClick::builder().button(gdk::BUTTON_MIDDLE).build();
            let (weak, target) = (self.me.clone(), step.to_owned());
            middle.connect_released(move |_, _, _, _| {
                if let Some(this) = weak.upgrade() {
                    this.add_tab(target.clone());
                }
            });
            button.add_controller(middle);
            if !home::is_page(step) {
                let (weak, target) = (self.me.clone(), step.to_owned());
                button.add_controller(drop_target(move || Some((weak.upgrade()?.pane(), target.clone()))));
            }
            self.crumbs.append(&button);
        }

        let weak = self.me.clone();
        glib::spawn_future_local(async move {
            let file = gio::File::for_path(&path);
            let info = file.query_filesystem_info_future("filesystem::free", glib::Priority::DEFAULT).await;
            if let Some(this) = weak.upgrade()
                && this.pane().path() == path
            {
                let text = info
                    .map(|i| tr!("{size} libres", size = entry::human_size(i.attribute_uint64("filesystem::free"))));
                this.free.set_label(&text.unwrap_or_default());
            }
        });
    }

    fn sync_status(&self) {
        let pane = self.pane();
        let selected = pane.selected();
        if self.preview.root.is_visible() {
            self.preview.show(selected.clone());
        }
        if let Some(quick) = &*self.quick.borrow() {
            // Si el archivo desaparece mientras se ve, no queda nada que enseñar.
            if selected.is_empty() { quick.close() } else { quick.show(selected.clone()) }
        }
        let mut text = trn!("{n} elemento", "{n} elementos", pane.count() as usize);
        if !selected.is_empty() {
            text += "   |   ";
            text += &trn!("{n} elemento seleccionado", "{n} elementos seleccionados", selected.len());
            if selected.iter().all(|e| !e.is_dir) {
                text += &format!("   {}", entry::human_size(selected.iter().map(|e| e.size).sum()));
            }
        }
        if let Some(status) = pane.search_status() {
            text += &format!("   |   {status}");
        }
        self.status.set_label(&text);
        for button in &self.needs_selection {
            button.set_sensitive(!selected.is_empty());
        }
        self.rename.set_sensitive(!selected.is_empty());
        for (button, on) in self.view_buttons.iter().zip([
            pane.mode() == ViewMode::Details,
            pane.mode() != ViewMode::Details,
        ]) {
            if on { button.add_css_class("active") } else { button.remove_css_class("active") }
        }
    }

    fn edit_path(&self) {
        let path = if self.pane().is_home() { glib::home_dir() } else { self.pane().path() };
        match self.suggestions.get() {
            Some(suggestions) => suggestions.set_text(&path.to_string_lossy()),
            None => self.path_entry.set_text(&path.to_string_lossy()),
        }
        self.address.set_visible_child_name("entry");
        self.path_entry.grab_focus();
        self.path_entry.select_region(0, -1);
    }

    /// La ruta que nombra un texto escrito en el campo, relativa a la carpeta abierta.
    fn typed_path(&self, text: &str) -> PathBuf {
        let path = match text.strip_prefix('~') {
            Some(rest) => glib::home_dir().join(rest.trim_start_matches('/')),
            None if text.starts_with("file://") => gio::File::for_uri(text).path().unwrap_or_default(),
            None if self.pane().is_home() => glib::home_dir().join(text),
            None => self.pane().path().join(text),
        };
        // Resuelve «..» y barras sobrantes sin seguir enlaces.
        let mut clean = PathBuf::new();
        for part in path.components() {
            match part {
                std::path::Component::ParentDir => {
                    clean.pop();
                }
                std::path::Component::CurDir => {}
                other => clean.push(other),
            }
        }
        clean
    }

    fn go_to_typed(self: &Rc<Self>, text: &str) {
        let text = text.trim();
        let clean = self.typed_path(text);
        if clean.is_dir() {
            self.pane().navigate(clean);
            self.address.set_visible_child_name("crumbs");
            self.pane().focus();
        } else if clean.is_file() {
            self.launch(&clean);
            self.pane().focus();
        } else {
            self.toast(&tr!("No se encuentra «{name}»", name = text));
        }
    }

    fn set_view(self: &Rc<Self>, mode: ViewMode) {
        self.pane().set_mode(mode);
        self.view.set(self.pane().folder_mode());
        self.sync_status();
        self.pane().focus();
    }

    fn connect_preview(self: &Rc<Self>, visible: bool) {
        let weak = self.me.clone();
        self.preview_split.connect_position_notify(move |_| {
            // La posición cambia antes que el tamaño del panel.
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.preview.resized();
                }
            });
        });
        if visible {
            self.set_preview(true);
            // El ancho recordado solo se puede aplicar cuando la ventana ya tiene tamaño.
            let (weak, done) = (self.me.clone(), Cell::new(false));
            self.preview_split.connect_max_position_notify(move |split| {
                if split.width() > 0
                    && !done.replace(true)
                    && let Some(this) = weak.upgrade()
                {
                    glib::idle_add_local_once(move || this.place_preview());
                }
            });
        }
    }

    fn place_preview(&self) {
        self.preview_split.set_position(self.preview_split.width() - self.preview_width.get());
    }

    /// Se mide con el separador: `width()` del panel no incluye sus márgenes y encogería cada vez.
    fn remember_preview(&self) {
        self.preview_width.set(self.preview_split.width() - self.preview_split.position());
    }

    fn set_preview(&self, on: bool) {
        self.preview.root.set_visible(on);
        if on { self.preview_button.add_css_class("active") } else { self.preview_button.remove_css_class("active") }
    }

    fn toggle_preview(self: &Rc<Self>) {
        let on = !self.preview.root.is_visible();
        if !on {
            self.remember_preview();
        }
        // El botón se queda con el foco y las flechas dejarían de mover la selección.
        self.pane().focus();
        self.set_preview(on);
        if on {
            self.place_preview();
            self.preview.show(self.pane().selected());
        } else {
            self.preview.clear();
        }
    }

    fn quick_look(self: &Rc<Self>) {
        let (step, closed) = (self.me.clone(), self.me.clone());
        let quick = QuickLook::open(
            &self.win,
            self.pane().selected(),
            move |by| {
                if let Some(this) = step.upgrade() {
                    this.pane().step(by);
                }
            },
            move || {
                // Puede cerrarse desde `sync_status`, que aún tiene la referencia tomada.
                let closed = closed.clone();
                glib::idle_add_local_once(move || {
                    if let Some(this) = closed.upgrade() {
                        this.quick.take();
                        this.pane().focus_selection();
                    }
                });
            },
        );
        self.quick.replace(Some(quick));
    }

    fn set_group(self: &Rc<Self>, group: Option<Group>) {
        self.pane().set_group(group);
        self.sync_status();
        self.pane().focus();
    }

    fn toggle_hidden(self: &Rc<Self>) {
        self.show_hidden.set(!self.show_hidden.get());
        let panes: Vec<_> = self.tabs.borrow().iter().map(|t| t.pane.clone()).collect();
        for pane in panes {
            pane.hidden_changed();
        }
    }

    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(text).use_markup(false).timeout(5).build());
    }

    // --- Menús ---

    fn fill_sort_menu(self: &Rc<Self>, menu: &Menu) {
        let (column, order) = self.pane().sort_state();
        for (i, name) in COLUMNS.iter().enumerate() {
            let i = i as u32;
            menu.choice(i18n::text(name), i == column, self.act(move |w| w.pane().sort_by(i, order)));
        }
        menu.separator();
        for (name, o) in [(tr!("Ascendente"), gtk::SortType::Ascending), (tr!("Descendente"), gtk::SortType::Descending)] {
            menu.choice(name, o == order, self.act(move |w| w.pane().sort_by(column, o)));
        }
        if self.pane().is_home() {
            return;
        }
        menu.separator();
        let current = self.pane().group();
        menu.choice(tr!("No agrupar"), current.is_none(), self.act(|w| w.set_group(None)));
        for (group, name, _) in Group::ALL {
            menu.choice(i18n::text(name), current == Some(group), self.act(move |w| w.set_group(Some(group))));
        }
    }

    fn fill_view_menu(self: &Rc<Self>, menu: &Menu) {
        let pane = self.pane();
        for (mode, name, _) in ViewMode::ALL {
            menu.choice(i18n::text(name), mode == pane.mode(), self.act(move |w| w.set_view(mode)));
        }
        menu.separator();
        menu.choice(tr!("Panel de vista previa (Alt+P)"), self.preview.root.is_visible(), self.act(|w| w.toggle_preview()));
        menu.choice(tr!("Elementos ocultos (Ctrl+H)"), pane.hidden_shown(), self.act(|w| w.toggle_hidden()));
        menu.separator();
        menu.choice(tr!("Recuperar las pestañas al abrir"), session::enabled(), self.act(|w| w.toggle_session()));
    }

    fn context_menu(self: &Rc<Self>, x: f64, y: f64) {
        let pane = self.pane();
        let selected = pane.selected();
        let menu = Menu::new(&pane.root);
        let (one, any) = (selected.len() == 1, !selected.is_empty());
        let in_trash = pane.path() == ops::trash_files_dir();
        if in_trash {
            self.item(&menu, "edit-undo-symbolic", tr!("Restaurar"), "", any, |w| w.restore_selected());
            self.item(&menu, "edit-delete-symbolic", tr!("Eliminar definitivamente"), tr!("Supr"), any, |w| {
                w.delete_selected(true);
            });
            menu.separator();
            self.item(&menu, "document-properties-symbolic", tr!("Propiedades"), tr!("Alt+Intro"), any, |w| w.properties());
            return menu.popup_at(x, y);
        }
        if !any && pane.is_home() {
            self.item(&menu, "view-refresh-symbolic", tr!("Actualizar"), "F5", true, |w| w.pane().load());
            return menu.popup_at(x, y);
        }
        if any {
            let row = menu.quick_row();
            menu.quick(&row, "edit-cut-symbolic", tr!("Cortar"), true, self.act(|w| w.copy_selection(Kind::Move)));
            menu.quick(&row, "edit-copy-symbolic", tr!("Copiar"), true, self.act(|w| w.copy_selection(Kind::Copy)));
            menu.quick(&row, "document-edit-symbolic", tr!("Cambiar nombre"), true, self.act_from_menu(|w| w.rename_selected()));
            menu.quick(&row, "user-trash-symbolic", tr!("Eliminar"), true, self.act_from_menu(|w| w.delete_selected(false)));
            menu.separator();
            self.item(&menu, "document-open-symbolic", tr!("Abrir"), tr!("Intro"), true, |w| {
                w.open_entries(&w.pane().selected());
            });
            if one && (pane.is_searching() || pane.is_home()) {
                let path = selected[0].path.clone();
                self.item(&menu, "folder-open-symbolic", tr!("Abrir ubicación"), "", true, move |w| {
                    w.pane().show_in_folder(path.clone());
                });
            }
            if one && selected[0].is_dir {
                let path = selected[0].path.clone();
                self.item(&menu, "tab-new-symbolic", tr!("Abrir en pestaña nueva"), "", true, move |w| {
                    w.add_tab(path.clone());
                });
                self.pin_item(&menu, selected[0].path.clone());
                let path = selected[0].path.clone();
                self.item(&menu, "utilities-terminal-symbolic", tr!("Abrir en terminal"), "", true, move |w| {
                    w.terminal(&path);
                });
            } else if one {
                let entry = selected[0].clone();
                self.item(&menu, "view-more-symbolic", tr!("Abrir con…"), "", true, move |w| w.open_with(&entry));
            }
            if pane.is_home() && !pane.is_searching() {
                self.item(&menu, "list-remove-symbolic", tr!("Quitar de recientes"), "", true, |w| {
                    home::forget(&paths(&w.pane().selected()));
                });
            }
            menu.separator();
            if selected.iter().all(|e| !e.is_dir && archive::is_archive(&e.name)) {
                self.item(&menu, "media-zip-symbolic", tr!("Extraer aquí"), "", true, |w| w.extract_selected(false));
                let label = if one { tr!("Extraer en una carpeta") } else { tr!("Extraer cada uno en su carpeta") };
                self.item(&menu, "media-zip-symbolic", label, "", true, |w| w.extract_selected(true));
            }
            self.item(&menu, "media-zip-symbolic", tr!("Comprimir en archivo ZIP"), "", true, |w| {
                w.compress_selected(true);
            });
            self.item(&menu, "media-zip-symbolic", tr!("Comprimir…"), "", true, |w| w.compress_selected(false));
            menu.separator();
            self.item(&menu, "insert-link-symbolic", tr!("Crear acceso directo"), "", true, |w| w.link_selected());
            self.item(&menu, "edit-copy-symbolic", tr!("Copiar como ruta de acceso"), tr!("Ctrl+Mayús+C"), true, |w| {
                w.copy_as_path();
            });
        } else {
            self.item(&menu, "folder-new-symbolic", tr!("Nueva carpeta"), tr!("Ctrl+Mayús+N"), true, |w| w.create(true));
            self.item(&menu, "document-new-symbolic", tr!("Nuevo documento de texto"), "", true, |w| w.create(false));
            self.item(&menu, "edit-paste-symbolic", tr!("Pegar"), "Ctrl+V", true, |w| w.paste());
            let can_undo = !self.undo.borrow().is_empty();
            self.item(&menu, "edit-undo-symbolic", tr!("Deshacer"), "Ctrl+Z", can_undo, |w| w.undo_last());
            menu.separator();
            self.item(&menu, "utilities-terminal-symbolic", tr!("Abrir en terminal"), "", true, |w| {
                w.terminal(&w.pane().path());
            });
            self.item(&menu, "view-refresh-symbolic", tr!("Actualizar"), "F5", true, |w| w.pane().load());
        }
        menu.separator();
        self.item(&menu, "document-properties-symbolic", tr!("Propiedades"), tr!("Alt+Intro"), true, |w| w.properties());
        menu.popup_at(x, y);
    }

    fn pin_item(&self, menu: &Menu, path: PathBuf) {
        if pins::contains(&path) {
            self.item(menu, "view-pin-symbolic", tr!("Desanclar de Acceso rápido"), "", true, move |_| pins::unpin(&path));
        } else {
            self.item(menu, "view-pin-symbolic", tr!("Anclar a Acceso rápido"), "", true, move |_| pins::pin(&path));
        }
    }

    /// Menú de una carpeta anclada. Cuelga de `parent` y no de su botón, que desaparece al desanclar.
    fn pin_menu(self: &Rc<Self>, parent: &impl IsA<gtk::Widget>, path: PathBuf, x: f64, y: f64) {
        let menu = Menu::new(parent);
        let target = path.clone();
        self.item(&menu, "document-open-symbolic", tr!("Abrir"), "", true, move |w| w.pane().navigate(target.clone()));
        let target = path.clone();
        self.item(&menu, "tab-new-symbolic", tr!("Abrir en pestaña nueva"), "", true, move |w| w.add_tab(target.clone()));
        self.pin_item(&menu, path.clone());
        menu.separator();
        self.item(&menu, "document-properties-symbolic", tr!("Propiedades"), "", true, move |w| {
            w.properties_of(vec![path.clone()]);
        });
        menu.popup_at(x, y);
    }

    /// Las carpetas ancladas y los recientes siguen a lo que se mueve o cambia de nombre.
    fn followed(&self, moves: &[(PathBuf, PathBuf)]) {
        for (from, to) in moves {
            pins::moved(from, to);
            group::moved(from, to);
            home::moved(from, to);
        }
    }

    // --- Abrir ---

    fn open_entries(self: &Rc<Self>, entries: &[Entry]) {
        if let [entry] = entries
            && entry.is_dir
        {
            return self.pane().navigate(entry.path.clone());
        }
        for entry in entries {
            if entry.is_dir { self.add_tab(entry.path.clone()) } else { self.launch(&entry.path) }
        }
    }

    fn launch(self: &Rc<Self>, path: &Path) {
        let uri = gio::File::for_path(path).uri();
        let context = WidgetExt::display(&self.win).app_launch_context();
        if let Err(e) = gio::AppInfo::launch_default_for_uri(&uri, Some(&context)) {
            self.toast(&tr!("No se puede abrir: {error}", error = e.message()));
        } else {
            home::opened(path);
        }
    }

    fn open_with(self: &Rc<Self>, entry: &Entry) {
        let mut apps = gio::AppInfo::recommended_for_type(&entry.content_type);
        let mut others: Vec<_> =
            gio::AppInfo::all().into_iter().filter(|a| a.should_show() && (a.supports_uris() || a.supports_files())).collect();
        others.sort_by_key(|a| a.display_name().to_lowercase());
        for app in others {
            if !apps.iter().any(|a| a.equal(&app)) {
                apps.push(app);
            }
        }
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("boxed-list");
        for app in &apps {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&app.display_name()))
                .activatable(true)
                .build();
            if let Some(icon) = app.icon() {
                let image = gtk::Image::from_gicon(&icon);
                image.set_pixel_size(28);
                row.add_prefix(&image);
            }
            list.append(&row);
        }
        let dialog = self.dialog(&tr!("Abrir «{name}» con", name = entry.name), &list, 420, 520);
        let (weak, file, dialog_ref) = (self.me.clone(), gio::File::for_path(&entry.path), dialog.downgrade());
        list.connect_row_activated(move |_, row| {
            let Some(this) = weak.upgrade() else { return };
            let context = WidgetExt::display(&this.win).app_launch_context();
            if let Err(e) = apps[row.index() as usize].launch(std::slice::from_ref(&file), Some(&context)) {
                this.toast(e.message());
            } else if let Some(path) = file.path() {
                home::opened(&path);
            }
            if let Some(dialog) = dialog_ref.upgrade() {
                dialog.close();
            }
        });
        dialog.present(Some(&self.win));
    }

    fn dialog(&self, title: &str, content: &impl IsA<gtk::Widget>, width: i32, height: i32) -> adw::Dialog {
        content.set_margin_top(12);
        content.set_margin_bottom(18);
        content.set_margin_start(18);
        content.set_margin_end(18);
        content.set_valign(gtk::Align::Start);
        let scroll = gtk::ScrolledWindow::builder().child(content).propagate_natural_height(true).build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&scroll));
        adw::Dialog::builder().title(title).child(&view).content_width(width).content_height(height).build()
    }

    fn terminal(&self, dir: &Path) {
        let preferred = std::env::var("TERMINAL").unwrap_or_default();
        let candidates = [preferred.as_str(), "kitty", "foot", "alacritty", "ghostty", "wezterm", "konsole", "xterm"];
        for name in candidates.into_iter().filter(|c| !c.is_empty()) {
            if let Some(program) = glib::find_program_in_path(name) {
                match std::process::Command::new(program).current_dir(dir).spawn() {
                    // Un hilo recoge el proceso para que no quede zombi.
                    Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
                    Err(e) => self.toast(&tr!("No se pudo abrir la terminal: {error}", error = e)),
                }
                return;
            }
        }
        self.toast(tr!("No se encontró ninguna terminal. Define la variable TERMINAL."));
    }

    fn properties(self: &Rc<Self>) {
        let selected = self.pane().selected();
        if selected.is_empty() && self.pane().is_home() {
            return;
        }
        self.properties_of(if selected.is_empty() { vec![self.pane().path()] } else { paths(&selected) });
    }

    fn properties_of(self: &Rc<Self>, targets: Vec<PathBuf>) {
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("boxed-list");
        let add = |title: &str, value: &str| {
            let row = adw::ActionRow::builder()
                .title(title)
                .subtitle(glib::markup_escape_text(value))
                .subtitle_selectable(true)
                .build();
            row.add_css_class("property");
            list.append(&row);
            row
        };
        let title = if let [path] = targets.as_slice() {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            add(tr!("Nombre"), &path.file_name().unwrap_or(path.as_os_str()).to_string_lossy());
            add(tr!("Tipo"), &entry::kind_of(path));
            add(tr!("Ubicación"), &path.parent().unwrap_or(path).to_string_lossy());
            if let Ok(target) = std::fs::read_link(path) {
                add(tr!("Enlace a"), &target.to_string_lossy());
            }
            if let Ok(meta) = std::fs::metadata(path) {
                add(tr!("Modificado"), &entry::date(meta.mtime()));
                add(tr!("Permisos"), &format!("{:o}", meta.permissions().mode() & 0o7777));
            }
            tr!("Propiedades").to_owned()
        } else {
            trn!("Propiedades de {n} elemento", "Propiedades de {n} elementos", targets.len())
        };
        let size = add(tr!("Tamaño"), tr!("Calculando…"));
        let dialog = self.dialog(&title, &list, 420, -1);
        let progress = Arc::new(Progress::default());
        let stop = progress.clone();
        dialog.connect_closed(move |_| stop.cancel.store(true, Relaxed));
        dialog.present(Some(&self.win));
        glib::spawn_future_local(async move {
            let total = gio::spawn_blocking(move || {
                targets.iter().map(|t| ops::tree_size(t, &progress.cancel)).sum::<u64>()
            })
            .await;
            if let Ok(total) = total {
                size.set_subtitle(&tr!("{size} ({total} bytes)", size = entry::human_size(total), total = total));
            }
        });
    }

    // --- Portapapeles ---

    fn copy_selection(&self, kind: Kind) {
        let selected = self.pane().selected();
        if selected.is_empty() {
            return;
        }
        let files: Vec<gio::File> = selected.iter().map(|e| gio::File::for_path(&e.path)).collect();
        // Formato que entienden Thunar, Nautilus y compañía: distingue copiar de cortar.
        let mut text = String::from(if kind == Kind::Move { "cut" } else { "copy" });
        for file in &files {
            text.push('\n');
            text.push_str(&file.uri());
        }
        let content = gdk::ContentProvider::new_union(&[
            gdk::ContentProvider::for_bytes(GNOME_COPIED, &glib::Bytes::from_owned(text.into_bytes())),
            gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()),
        ]);
        if let Err(e) = self.win.clipboard().set_content(Some(&content)) {
            self.toast(&e.to_string());
        }
    }

    fn copy_as_path(&self) {
        let lines: Vec<String> =
            self.pane().selected().iter().map(|e| e.path.to_string_lossy().into_owned()).collect();
        if !lines.is_empty() {
            self.win.clipboard().set_text(&lines.join("\n"));
        }
    }

    fn paste(self: &Rc<Self>) {
        if self.pane().is_home() {
            return self.toast(tr!("Abre una carpeta para pegar en ella"));
        }
        let this = self.clone();
        let dest = self.pane().path();
        glib::spawn_future_local(async move {
            let clipboard = this.win.clipboard();
            let read = clipboard.read_future(&[GNOME_COPIED, URI_LIST], glib::Priority::DEFAULT).await;
            let Ok((stream, _)) = read else {
                return this.toast(tr!("No hay archivos en el portapapeles"));
            };
            let sink = gio::MemoryOutputStream::new_resizable();
            let flags = gio::OutputStreamSpliceFlags::CLOSE_SOURCE | gio::OutputStreamSpliceFlags::CLOSE_TARGET;
            if let Err(e) = sink.splice_future(&stream, flags, glib::Priority::DEFAULT).await {
                return this.toast(e.message());
            }
            let bytes = sink.steal_as_bytes();
            let (kind, sources) = parse_clipboard(&String::from_utf8_lossy(&bytes));
            if sources.is_empty() {
                return this.toast(tr!("No hay archivos en el portapapeles"));
            }
            if kind == Kind::Move {
                // Lo cortado se pega una sola vez.
                let _ = clipboard.set_content(None::<&gdk::ContentProvider>);
            }
            this.transfer(kind, sources, dest);
        });
    }

    // --- Operaciones ---

    fn transfer(self: &Rc<Self>, kind: Kind, sources: Vec<PathBuf>, dest: PathBuf) {
        // Al mover una carpeta, lo que va dentro ya se mueve con ella.
        let sources = if kind == Kind::Move { ops::outermost(sources) } else { sources };
        if ops::inside_trash(&dest) {
            // Hay que apuntar de dónde viene cada cosa, o no se podría restaurar.
            return if kind == Kind::Copy {
                self.toast(tr!("No se puede copiar en la papelera"));
            } else {
                self.delete(sources.into_iter().filter(|s| !ops::is_trashed(s)).collect(), false);
            };
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let clashes = ops::conflicts(&sources, &dest);
            let policy = if clashes.is_empty() {
                // Si algo aparece entre medias, conservar ambos es lo seguro.
                Conflict::KeepBoth
            } else {
                match this.ask_conflict(&clashes).await {
                    Some(policy) => policy,
                    None => return,
                }
            };
            let progress = Arc::new(Progress::default());
            let (count, folder) = (sources.len(), entry::folder_title(&dest));
            let title = if kind == Kind::Copy {
                trn!("Copiando {n} elemento a {folder}", "Copiando {n} elementos a {folder}", count, folder = folder)
            } else {
                trn!("Moviendo {n} elemento a {folder}", "Moviendo {n} elementos a {folder}", count, folder = folder)
            };
            let shared = progress.clone();
            let target = dest.clone();
            let outcome = this
                .run(&title, progress, move || ops::transfer(kind, &sources, &target, policy, &shared))
                .await;
            if !outcome.moved.is_empty() {
                this.followed(&outcome.moved);
                let back = outcome.moved.iter().map(|(from, to)| (to.clone(), from.clone())).collect();
                this.undo.borrow_mut().push(Undo::Move(back));
            }
            this.finish(&outcome);
        });
    }

    /// Ejecuta un trabajo en un hilo; si tarda, muestra una barra de progreso con cancelar.
    async fn run(
        self: &Rc<Self>,
        title: &str,
        progress: Arc<Progress>,
        job: impl FnOnce() -> Outcome + Send + 'static,
    ) -> Outcome {
        let row = gtk::Box::new(gtk::Orientation::Vertical, 6);
        row.add_css_class("operation");
        let line = |text: &str| {
            let label = gtk::Label::builder()
                .label(text)
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::Middle)
                .max_width_chars(48)
                .build();
            row.append(&label);
            label
        };
        line(title);
        let meter = gtk::ProgressBar::new();
        row.append(&meter);
        // Solo al copiar: qué archivo, a qué velocidad y cuánto falta.
        let (file, pace) = (line(""), line(""));
        for label in [&file, &pace] {
            label.add_css_class("operation-details");
            label.set_visible(false);
        }
        let cancel = gtk::Button::with_label(tr!("Cancelar"));
        cancel.set_halign(gtk::Align::End);
        let stop = progress.clone();
        cancel.connect_clicked(move |button| {
            stop.cancel.store(true, Relaxed);
            button.set_sensitive(false);
        });
        row.append(&cancel);
        row.set_visible(false);
        self.operations.add(&row);
        self.running.borrow_mut().push(progress.clone());

        let (shown, watched) = (row.downgrade(), progress.clone());
        let ticks = Cell::new(0);
        let mut speed = Speed::default();
        let window = self.me.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(row) = shown.upgrade().filter(|r| r.parent().is_some()) else {
                return glib::ControlFlow::Break;
            };
            ticks.set(ticks.get() + 1);
            row.set_visible(ticks.get() > 3);
            if ticks.get() == 4
                && let Some(this) = window.upgrade()
            {
                this.operations.reveal();
            }
            let (total, done) = (watched.total.load(Relaxed), watched.done.load(Relaxed));
            if total > 0 {
                meter.set_fraction((done as f64 / total as f64).min(1.0));
            } else {
                meter.pulse();
            }
            if watched.bytes.load(Relaxed) {
                speed.add(glib::monotonic_time(), done);
                // Dos veces por segundo: más a menudo no daría tiempo a leerlo.
                if ticks.get() % 5 == 0 || !file.get_visible() {
                    file.set_visible(true);
                    pace.set_visible(true);
                    file.set_label(&entry::visible_name(&watched.current()));
                    pace.set_label(&speed.describe(total.saturating_sub(done)));
                }
            }
            glib::ControlFlow::Continue
        });

        let result = gio::spawn_blocking(job).await;
        self.operations.remove(&row);
        self.running.borrow_mut().retain(|p| !Arc::ptr_eq(p, &progress));
        result.unwrap_or_else(|_| Outcome {
            errors: vec![tr!("Error interno: la operación no terminó").into()],
            ..Default::default()
        })
    }

    fn finish(self: &Rc<Self>, outcome: &Outcome) {
        match outcome.errors.as_slice() {
            // En Inicio no se vería dónde ha quedado.
            [] if self.pane().is_home() => {
                if let Some(folder) = outcome.created.first().and_then(|p| p.parent()) {
                    self.toast(&tr!("Guardado en «{folder}»", folder = entry::folder_title(folder)));
                }
            }
            [] => {}
            [error] => self.toast(error),
            many => {
                let mut text = many.iter().take(12).cloned().collect::<Vec<_>>().join("\n");
                if many.len() > 12 {
                    text += &trn!("\n… y {n} más", "\n… y {n} más", many.len() - 12);
                }
                let title = trn!("{n} elemento dio error", "{n} elementos dieron error", many.len());
                let dialog = adw::AlertDialog::new(Some(&title), Some(&text));
                dialog.add_response("ok", tr!("Aceptar"));
                dialog.present(Some(&self.win));
            }
        }
        self.pane().reveal(outcome.created.clone());
    }

    async fn ask_conflict(self: &Rc<Self>, clashes: &[(PathBuf, PathBuf)]) -> Option<Conflict> {
        let name = clashes[0].1.file_name().unwrap_or_default().to_string_lossy();
        let title = if clashes.len() == 1 {
            tr!("El destino ya tiene «{name}»", name = name)
        } else {
            trn!(
                "El destino ya tiene {n} elemento con el mismo nombre",
                "El destino ya tiene {n} elementos con el mismo nombre",
                clashes.len()
            )
        };
        let body = tr!("Reemplazar sobrescribe los archivos del destino. Las carpetas se combinan: también se sobrescriben los archivos repetidos que haya dentro.");
        let dialog = adw::AlertDialog::new(Some(&title), Some(body));
        dialog.add_responses(&[
            ("cancel", tr!("Cancelar")),
            ("skip", tr!("Omitir")),
            ("both", tr!("Conservar ambos")),
            ("replace", tr!("Reemplazar")),
        ]);
        dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
        let mut hints = clashes.iter().map(|(src, dst)| {
            match (std::fs::symlink_metadata(src), std::fs::symlink_metadata(dst)) {
                (Ok(src), Ok(dst)) => conflict::suggested(&src, &dst),
                _ => Conflict::KeepBoth,
            }
        });
        // Con varios archivos solo se sugiere algo si vale para todos.
        let first = hints.next().unwrap_or(Conflict::KeepBoth);
        let hint = if hints.all(|h| h == first) { first } else { Conflict::KeepBoth };
        dialog.set_default_response(Some(match hint {
            Conflict::Replace => "replace",
            Conflict::Skip => "skip",
            Conflict::KeepBoth => "both",
        }));
        dialog.set_close_response("cancel");
        match dialog.choose_future(Some(&self.win)).await.as_str() {
            "replace" => Some(Conflict::Replace),
            "skip" => Some(Conflict::Skip),
            "both" => Some(Conflict::KeepBoth),
            _ => None,
        }
    }

    fn delete_selected(self: &Rc<Self>, forever: bool) {
        self.delete(paths(&self.pane().selected()), forever);
    }

    fn delete(self: &Rc<Self>, targets: Vec<PathBuf>, forever: bool) {
        if targets.is_empty() {
            return;
        }
        // Lo que ya está en una papelera no se puede tirar otra vez.
        let forever = forever || targets.iter().any(|t| ops::is_trashed(t));
        let this = self.clone();
        glib::spawn_future_local(async move {
            let count = targets.len();
            if forever {
                let dialog = adw::AlertDialog::new(
                    Some(&trn!(
                        "¿Eliminar {n} elemento definitivamente?",
                        "¿Eliminar {n} elementos definitivamente?",
                        count
                    )),
                    Some(tr!("Esta acción no se puede deshacer.")),
                );
                dialog.add_responses(&[("cancel", tr!("Cancelar")), ("delete", tr!("Eliminar"))]);
                dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                if dialog.choose_future(Some(&this.win)).await != "delete" {
                    return;
                }
            }
            let title = trn!("Eliminando {n} elemento", "Eliminando {n} elementos", count);
            let mut outcome = this
                .run(&title, Arc::default(), move || {
                    if forever { ops::delete_forever(&targets) } else { ops::trash(&targets) }
                })
                .await;
            // En la papelera, «created» son las rutas que ya no están: sirven para deshacer.
            let trashed = std::mem::take(&mut outcome.created);
            if !trashed.is_empty() {
                let toast = adw::Toast::builder()
                    .title(trn!(
                        "{n} elemento enviado a la papelera",
                        "{n} elementos enviados a la papelera",
                        trashed.len()
                    ))
                    .button_label(tr!("Deshacer"))
                    .build();
                let undo = this.act(|w| w.undo_last());
                toast.connect_button_clicked(move |_| undo());
                this.undo.borrow_mut().push(Undo::Trash(trashed));
                this.toasts.add_toast(toast);
            }
            this.finish(&outcome);
        });
    }

    fn restore_selected(self: &Rc<Self>) {
        let targets = paths(&self.pane().selected());
        self.restore(targets);
    }

    fn restore(self: &Rc<Self>, trashed: Vec<PathBuf>) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            let outcome = this
                .run(tr!("Restaurando"), Arc::default(), move || {
                    let mut out = Outcome::default();
                    for path in trashed {
                        match ops::restore(&path) {
                            Ok(to) => out.created.push(to),
                            Err(e) => out.errors.push(ops::describe(&path, &e)),
                        }
                    }
                    out
                })
                .await;
            this.finish(&outcome);
        });
    }

    fn link_selected(self: &Rc<Self>) {
        let targets = paths(&self.pane().selected());
        let this = self.clone();
        glib::spawn_future_local(async move {
            let mut outcome =
                this.run(tr!("Creando accesos directos"), Arc::default(), move || ops::link(&targets)).await;
            let linked = std::mem::take(&mut outcome.linked);
            if !linked.is_empty() {
                this.undo.borrow_mut().push(Undo::Link(linked));
            }
            this.finish(&outcome);
        });
    }

    fn undo_last(self: &Rc<Self>) {
        let Some(last) = self.undo.borrow_mut().pop() else {
            return self.toast(tr!("No hay nada que deshacer"));
        };
        // Un aviso con «Deshacer» ya usado desharía la operación anterior.
        self.toasts.dismiss_all();
        match last {
            Undo::Trash(originals) => {
                let this = self.clone();
                glib::spawn_future_local(async move {
                    let total = originals.len();
                    let found = gio::spawn_blocking(move || {
                        let trashes = ops::all_trash_dirs();
                        originals.iter().filter_map(|p| ops::find_trashed(&trashes, p)).collect::<Vec<_>>()
                    })
                    .await
                    .unwrap_or_default();
                    if found.len() < total {
                        this.toast(tr!("Algún elemento ya no está en la papelera"));
                    }
                    this.restore(found);
                });
            }
            Undo::Link(links) => {
                let this = self.clone();
                glib::spawn_future_local(async move {
                    let outcome = this
                        .run(tr!("Deshaciendo"), Arc::default(), move || {
                            let mut out = Outcome::default();
                            for (link, target) in links {
                                if let Err(e) = ops::unlink(&link, &target) {
                                    out.errors.push(ops::describe(&link, &e));
                                }
                            }
                            out
                        })
                        .await;
                    this.finish(&outcome);
                });
            }
            Undo::Rename(pairs) => self.apply_names(pairs, false),
            Undo::Move(pairs) => {
                let this = self.clone();
                let mut back = pairs.clone();
                glib::spawn_future_local(async move {
                    let outcome = this
                        .run(tr!("Deshaciendo"), Arc::default(), move || {
                            let mut out = Outcome::default();
                            for (from, to) in pairs {
                                match ops::move_back(&from, &to) {
                                    Ok(()) => out.created.push(to),
                                    Err(e) => out.errors.push(ops::describe(&from, &e)),
                                }
                            }
                            out
                        })
                        .await;
                    back.retain(|(_, to)| outcome.created.contains(to));
                    this.followed(&back);
                    this.finish(&outcome);
                });
            }
        }
    }

    // --- Comprimir y extraer ---

    fn extract_selected(self: &Rc<Self>, own_folder: bool) {
        let mut pending = paths(&self.pane().selected());
        let this = self.clone();
        glib::spawn_future_local(async move {
            let mut total = Outcome::default();
            let mut password = String::new();
            let mut bombs = Vec::new();
            loop {
                let progress = Arc::new(Progress::default());
                let title = trn!("Extrayendo {n} archivo", "Extrayendo {n} archivos", pending.len());
                let (shared, key) = (progress.clone(), password.clone());
                let mut outcome = this
                    .run(&title, progress, move || archive::extract(&pending, None, own_folder, &key, false, &shared))
                    .await;
                total.created.append(&mut outcome.created);
                total.errors.append(&mut outcome.errors);
                // La contraseña con la que se ha podido abrir cada uno.
                bombs.extend(outcome.bombs.drain(..).map(|path| (path, password.clone())));
                let Some(locked) = outcome.locked.first() else { break };
                match this.ask_password(locked, !password.is_empty()).await {
                    Some(text) => password = text,
                    None => break,
                }
                pending = outcome.locked;
            }
            for (path, password) in bombs {
                if !this.confirm_bomb(&path).await {
                    continue;
                }
                let progress = Arc::new(Progress::default());
                let title = trn!("Extrayendo {n} archivo", "Extrayendo {n} archivos", 1);
                let shared = progress.clone();
                let mut outcome = this
                    .run(&title, progress, move || {
                        archive::extract(&[path], None, own_folder, &password, true, &shared)
                    })
                    .await;
                total.created.append(&mut outcome.created);
                total.errors.append(&mut outcome.errors);
            }
            this.finish(&total);
        });
    }

    async fn confirm_bomb(self: &Rc<Self>, path: &Path) -> bool {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let dialog = adw::AlertDialog::new(
            Some(tr!("Podría ser una bomba de compresión")),
            Some(&tr!(
                "«{name}» ocupa más de 100 veces su tamaño al extraerse, o esconde parte de lo que contiene. Son trucos para llenar el disco. Se ha parado y no ha quedado nada. Extráelo solo si sabes qué contiene.",
                name = name
            )),
        );
        dialog.add_responses(&[("cancel", tr!("Cancelar")), ("ok", tr!("Extraer igualmente"))]);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.choose_future(Some(&self.win)).await == "ok"
    }

    async fn ask_password(self: &Rc<Self>, path: &Path, wrong: bool) -> Option<String> {
        let entry = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let body = if wrong {
            tr!("La contraseña no sirve para «{name}». Prueba con otra.", name = name)
        } else {
            tr!("«{name}» está protegido.", name = name)
        };
        let dialog =
            adw::AlertDialog::builder().heading(tr!("Escribe la contraseña")).body(body).extra_child(&entry).build();
        dialog.add_responses(&[("cancel", tr!("Cancelar")), ("ok", tr!("Extraer"))]);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("ok", false);
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("cancel");
        dialog.set_focus(Some(&entry));
        entry.connect_changed(glib::clone!(
            #[weak]
            dialog,
            move |entry| dialog.set_response_enabled("ok", !entry.text().is_empty())
        ));
        (dialog.choose_future(Some(&self.win)).await == "ok").then(|| entry.text().into())
    }

    fn compress_selected(self: &Rc<Self>, quick: bool) {
        let selected = self.pane().selected();
        let sources = paths(&selected);
        let Some(first) = selected.first() else { return };
        // Los resultados de una búsqueda pueden venir de varias carpetas.
        let parent = sources[0].parent().unwrap_or(Path::new("/")).to_owned();
        let together = sources.iter().all(|s| s.parent() == Some(&parent));
        let dest = if together || self.pane().is_home() { parent } else { self.pane().path() };
        let single_file = sources.len() == 1 && !first.is_dir;
        let full = if sources.len() == 1 { first.name.clone() } else { entry::folder_title(&dest).replace('/', "") };
        let base: String = if single_file {
            full.chars().take(ops::stem_chars(&full, false) as usize).collect()
        } else {
            full.clone()
        };
        let this = self.clone();
        glib::spawn_future_local(async move {
            let (name, format, password) = if quick {
                (format!("{base}.zip"), Format::Zip, String::new())
            } else {
                match this.ask_compress(&base, single_file.then_some(full.as_str())).await {
                    Some(answer) => answer,
                    None => return,
                }
            };
            let progress = Arc::new(Progress::default());
            let shared = progress.clone();
            let title = tr!("Comprimiendo en {name}", name = name);
            let outcome = this
                .run(&title, progress, move || {
                    archive::compress(&sources, &dest, &name, format, &password, &shared)
                })
                .await;
            this.finish(&outcome);
        });
    }

    /// Nombre, formato y contraseña. `single` es el nombre completo si solo hay un archivo.
    async fn ask_compress(self: &Rc<Self>, base: &str, single: Option<&str>) -> Option<(String, Format, String)> {
        let formats: Vec<_> =
            Format::ALL.into_iter().filter(|(f, _)| *f != Format::Gzip || single.is_some()).collect();
        let labels: Vec<&str> = formats.iter().map(|(_, label)| *label).collect();
        let name = adw::EntryRow::builder().title(tr!("Nombre")).text(base).activates_default(true).build();
        let suffix = gtk::Label::new(None);
        suffix.add_css_class("dim-label");
        name.add_suffix(&suffix);
        let kind = adw::ComboRow::builder().title(tr!("Formato")).model(&gtk::StringList::new(&labels)).build();
        let password = adw::PasswordEntryRow::builder().title(tr!("Contraseña (opcional)")).activates_default(true).build();
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("boxed-list");
        list.append(&name);
        list.append(&kind);
        list.append(&password);
        let error = gtk::Label::builder().xalign(0.0).wrap(true).build();
        error.add_css_class("error");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.append(&list);
        content.append(&error);
        let dialog = adw::AlertDialog::builder().heading(tr!("Comprimir")).extra_child(&content).build();
        dialog.add_responses(&[("cancel", tr!("Cancelar")), ("ok", tr!("Comprimir"))]);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("cancel");
        dialog.set_focus(Some(&name));

        let (name_row, password_row, kind_row) = (name.clone(), password.clone(), kind.clone());
        let read = move || {
            let format = formats[kind_row.selected() as usize].0;
            let secret = if format.has_password() { password_row.text().into() } else { String::new() };
            (format!("{}{}", name_row.text().trim(), format.extension()), format, secret)
        };
        let (weak, current, name_row, password_row) =
            (dialog.downgrade(), read.clone(), name.clone(), password.clone());
        let check = Rc::new(move || {
            let (full, format, secret) = current();
            suffix.set_label(format.extension());
            password_row.set_visible(format.has_password());
            let result = if name_row.text().trim().is_empty() { ops::check_name("") } else { ops::check_name(&full) }
                .and_then(|()| format.check_password(&secret));
            error.set_label(result.err().unwrap_or(""));
            error.set_visible(result.is_err());
            if let Some(dialog) = weak.upgrade() {
                dialog.set_response_enabled("ok", result.is_ok());
            }
        });
        check();
        let rows = [name.clone().upcast::<gtk::Editable>(), password.upcast()];
        let handlers = rows.each_ref().map(|row| {
            let check = check.clone();
            row.connect_changed(move |_| check())
        });
        // GZIP conserva el nombre entero: «notas.txt.gz».
        let (base, single) = (base.to_owned(), single.map(str::to_owned));
        let current = read.clone();
        let kind_handler = kind.connect_selected_notify(move |_| {
            if let Some(full) = &single {
                let (from, to) = if current().1 == Format::Gzip { (&base, full) } else { (full, &base) };
                if name.text() == *from {
                    name.set_text(to);
                }
            }
            check();
        });
        let answer = (dialog.choose_future(Some(&self.win)).await == "ok").then(read);
        // Los campos se referencian entre sí: sin esto no se liberarían, ni la contraseña escrita.
        for (row, handler) in rows.iter().zip(handlers) {
            row.disconnect(handler);
        }
        kind.disconnect(kind_handler);
        answer
    }

    // --- Crear y renombrar ---

    async fn ask_name(self: &Rc<Self>, title: &str, accept: &str, initial: &str, is_dir: bool) -> Option<String> {
        let entry = gtk::Entry::builder().text(initial).activates_default(true).build();
        let error = gtk::Label::builder().xalign(0.0).wrap(true).build();
        error.add_css_class("error");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.append(&entry);
        content.append(&error);
        let dialog = adw::AlertDialog::builder().heading(title).extra_child(&content).build();
        dialog.add_responses(&[("cancel", tr!("Cancelar")), ("ok", accept)]);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("cancel");
        dialog.set_focus(Some(&entry));
        entry.connect_changed(glib::clone!(
            #[weak]
            dialog,
            move |entry| {
                let check = ops::check_name(&entry.text());
                error.set_label(check.err().unwrap_or(""));
                dialog.set_response_enabled("ok", check.is_ok());
            }
        ));
        let end = ops::stem_chars(initial, is_dir);
        // El foco selecciona todo el texto; justo después se deja fuera la extensión.
        entry.connect_map(move |entry| {
            let entry = entry.clone();
            glib::idle_add_local_once(move || {
                entry.grab_focus();
                entry.select_region(0, end);
            });
        });
        let answer = dialog.choose_future(Some(&self.win)).await;
        (answer == "ok").then(|| entry.text().into())
    }

    fn rename_selected(self: &Rc<Self>) {
        let selected = self.pane().selected();
        let [entry] = selected.as_slice() else { return self.rename_many(selected) };
        let (entry, this) = (entry.clone(), self.clone());
        glib::spawn_future_local(async move {
            let Some(name) = this.ask_name(tr!("Cambiar nombre"), tr!("Cambiar"), &entry.name, entry.is_dir).await else {
                return;
            };
            if name == entry.name {
                return;
            }
            let target = entry.path.with_file_name(&name);
            match ops::rename_noreplace(&entry.path, &target) {
                Ok(()) => {
                    this.followed(&[(entry.path.clone(), target.clone())]);
                    this.undo.borrow_mut().push(Undo::Move(vec![(target.clone(), entry.path)]));
                    this.pane().reveal(vec![target]);
                }
                Err(e) => this.toast(&ops::describe(&target, &e)),
            }
        });
    }

    fn rename_many(self: &Rc<Self>, selected: Vec<Entry>) {
        if selected.is_empty() || self.pane().path() == ops::trash_files_dir() {
            return;
        }
        // Una carpeta y algo de dentro (en una búsqueda) no pueden cambiar a la vez.
        let outer = paths(&selected);
        let items: Vec<rename::Item> = selected
            .into_iter()
            .filter(|e| outer.contains(&e.path))
            .map(|e| rename::Item { path: e.path, name: e.name, is_dir: e.is_dir })
            .collect();
        let this = self.clone();
        glib::spawn_future_local(async move {
            if let Some(pairs) = rename_dialog::ask(&this.win, items).await {
                this.apply_names(pairs, true);
            }
        });
    }

    /// Cambia los nombres. Con `remember`, se podrá deshacer.
    fn apply_names(self: &Rc<Self>, pairs: Vec<(PathBuf, PathBuf)>, remember: bool) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            let title = if remember { tr!("Cambiando nombres") } else { tr!("Deshaciendo") };
            let outcome = this.run(title, Arc::default(), move || rename::apply(&pairs)).await;
            // Paso a paso, o un intercambio de nombres confundiría las carpetas ancladas.
            for step in &outcome.moved {
                this.followed(std::slice::from_ref(step));
            }
            if remember && !outcome.renamed.is_empty() {
                let back = outcome.renamed.iter().map(|(from, to)| (to.clone(), from.clone())).collect();
                this.undo.borrow_mut().push(Undo::Rename(back));
            }
            this.finish(&outcome);
        });
    }

    fn create_from(self: &Rc<Self>, template: &Entry) {
        let (this, template) = (self.clone(), template.clone());
        let dir = self.pane().path();
        glib::spawn_future_local(async move {
            let free = ops::unique_path(&dir.join(&template.name), false, false);
            let initial = free.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let Some(name) = this.ask_name(tr!("Nuevo documento"), tr!("Crear"), &initial, false).await else {
                return;
            };
            let target = dir.join(&name);
            let progress = Arc::new(Progress::default());
            let shared = progress.clone();
            let title = tr!("Creando «{name}»", name = entry::visible_name(&name));
            let outcome = this
                .run(&title, progress, move || {
                    let mut out = Outcome::default();
                    match templates::create(&template.path, &target, &shared) {
                        Ok(()) => out.created.push(target),
                        Err(_) if shared.cancel.load(Relaxed) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            out.errors.push(ops::describe(&target, &e));
                        }
                        Err(e) => out.errors.push(ops::describe(&template.path, &e)),
                    }
                    out
                })
                .await;
            this.finish(&outcome);
        });
    }

    /// Si la carpeta aún no existe, se crea: es donde hay que dejar las plantillas.
    fn open_templates(self: &Rc<Self>) {
        let folder = templates::folder();
        match std::fs::create_dir_all(&folder) {
            Ok(()) => self.pane().navigate(folder),
            Err(e) => self.toast(&ops::describe(&folder, &e)),
        }
    }

    fn create(self: &Rc<Self>, folder: bool) {
        if self.pane().is_home() {
            return self.toast(tr!("Abre la carpeta donde quieres crearlo"));
        }
        let this = self.clone();
        let dir = self.pane().path();
        glib::spawn_future_local(async move {
            let (title, base) =
                if folder { (tr!("Nueva carpeta"), tr!("Nueva carpeta")) } else { (tr!("Nuevo documento"), tr!("Documento de texto.txt")) };
            let free = ops::unique_path(&dir.join(base), folder, false);
            let initial = free.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let Some(name) = this.ask_name(title, tr!("Crear"), &initial, folder).await else { return };
            let target = dir.join(name);
            let result = if folder {
                std::fs::create_dir(&target)
            } else {
                std::fs::File::create_new(&target).map(drop)
            };
            match result {
                Ok(()) => this.pane().reveal(vec![target]),
                Err(e) => this.toast(&ops::describe(&target, &e)),
            }
        });
    }
}

/// Interpreta «cut|copy\nuri…» o una lista `text/uri-list`.
fn parse_clipboard(text: &str) -> (Kind, Vec<PathBuf>) {
    let kind = if text.lines().next() == Some("cut") { Kind::Move } else { Kind::Copy };
    let files = text
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("file://"))
        .filter_map(|uri| gio::File::for_uri(uri).path())
        .collect();
    (kind, files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_formats() {
        let (kind, files) = parse_clipboard("cut\nfile:///tmp/a%20b\nfile:///tmp/c");
        assert!(kind == Kind::Move && files == [Path::new("/tmp/a b"), Path::new("/tmp/c")]);
        let (kind, files) = parse_clipboard("# nota\r\nfile:///tmp/a\r\n");
        assert!(kind == Kind::Copy && files == [Path::new("/tmp/a")]);
        assert!(parse_clipboard("hola").1.is_empty());
    }
}
