//! Menús emergentes al estilo de Windows 11: fila de iconos arriba y lista debajo.

use gtk::{gdk, gio, glib, pango, prelude::*};

pub struct Menu {
    popover: gtk::Popover,
    list: gtk::Box,
}

impl Menu {
    pub fn new(parent: &impl IsA<gtk::Widget>) -> Self {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&list).has_arrow(false).build();
        popover.add_css_class("w11-menu");
        popover.set_parent(parent);
        // Al cerrarse se desengancha, pero después de que termine la acción pulsada.
        popover.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        Self { popover, list }
    }

    fn wire(&self, button: &gtk::Button, enabled: bool, action: impl Fn() + 'static) {
        button.set_sensitive(enabled);
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = popover)]
            self.popover,
            move |_| {
                popover.popdown();
                action();
            }
        ));
    }

    /// Fila superior de iconos.
    pub fn quick_row(&self) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.add_css_class("quick-row");
        self.list.append(&row);
        row
    }

    pub fn quick(&self, row: &gtk::Box, icon: &str, tip: &str, enabled: bool, action: impl Fn() + 'static) {
        let button = gtk::Button::builder().icon_name(icon).tooltip_text(tip).build();
        button.add_css_class("flat");
        self.wire(&button, enabled, action);
        row.append(&button);
    }

    pub fn item(&self, icon: &str, label: &str, shortcut: &str, enabled: bool, action: impl Fn() + 'static) {
        self.entry(&gtk::Image::from_icon_name(icon), label, shortcut, enabled, action);
    }

    /// Un archivo, con el icono de su tipo.
    pub fn file(&self, icon: &gio::Icon, label: &str, action: impl Fn() + 'static) {
        self.entry(&gtk::Image::from_gicon(icon), label, "", true, action);
    }

    fn entry(&self, image: &gtk::Image, label: &str, shortcut: &str, enabled: bool, action: impl Fn() + 'static) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        image.set_pixel_size(16);
        row.append(image);
        let text = gtk::Label::builder().label(label).xalign(0.0).hexpand(true).build();
        text.set_ellipsize(pango::EllipsizeMode::Middle);
        text.set_max_width_chars(48);
        row.append(&text);
        if !shortcut.is_empty() {
            let hint = gtk::Label::new(Some(shortcut));
            hint.add_css_class("shortcut");
            row.append(&hint);
        }
        let button = gtk::Button::builder().child(&row).build();
        button.add_css_class("flat");
        button.add_css_class("menu-item");
        self.wire(&button, enabled, action);
        self.list.append(&button);
    }

    /// Opción con marca, para vistas y orden.
    pub fn choice(&self, label: &str, active: bool, action: impl Fn() + 'static) {
        self.item(if active { "object-select-symbolic" } else { "" }, label, "", true, action);
    }

    /// Parte del menú con su propio desplazamiento, para listas que pueden ser largas.
    pub fn scrolled(&self) -> Menu {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .propagate_natural_width(true)
            .max_content_height(320)
            .build();
        self.list.append(&scroll);
        Menu { popover: self.popover.clone(), list }
    }

    pub fn separator(&self) {
        self.list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    }

    pub fn popup_at(self, x: f64, y: f64) {
        self.popover.set_halign(gtk::Align::Start);
        self.popover.set_position(gtk::PositionType::Bottom);
        self.popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        self.popover.popup();
    }

    pub fn popup(self) {
        self.popover.set_position(gtk::PositionType::Bottom);
        self.popover.popup();
    }
}
