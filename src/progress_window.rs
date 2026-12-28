//! Ventana flotante con las operaciones en curso. Se queda encima de su ventana sin bloquearla.

use crate::tr;
use adw::prelude::*;
use gtk::glib;

pub struct ProgressWindow {
    pub win: adw::Window,
    list: gtk::Box,
}

impl ProgressWindow {
    pub fn new(parent: &adw::ApplicationWindow) -> Self {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&list));
        // Sin botón de cerrar: escondida, no habría forma de volver a ella ni de cancelar.
        let win = adw::Window::builder()
            .title(tr!("Progreso"))
            .content(&view)
            .transient_for(parent)
            .destroy_with_parent(true)
            .deletable(false)
            .resizable(false)
            .default_width(440)
            .build();
        win.add_css_class("ventanal");
        // Alt+F4 tampoco la cierra.
        win.connect_close_request(|_| glib::Propagation::Stop);
        Self { win, list }
    }

    pub fn add(&self, row: &gtk::Box) {
        self.list.append(row);
    }

    /// Se llama cuando una operación ya lleva rato: las rápidas no llegan a abrir la ventana.
    pub fn reveal(&self) {
        if !self.win.is_visible() {
            self.win.present();
        }
    }

    pub fn remove(&self, row: &gtk::Box) {
        self.list.remove(row);
        let mut child = self.list.first_child();
        while let Some(other) = child {
            if other.get_visible() {
                return;
            }
            child = other.next_sibling();
        }
        self.win.set_visible(false);
    }
}
