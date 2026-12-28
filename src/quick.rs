//! Vista rápida: el archivo seleccionado en grande, sin abrirlo. Usa la misma vista previa que el
//! panel, así que los archivos se leen en el mismo proceso aislado.

use crate::entry::Entry;
use crate::preview::Preview;
use crate::tr;
use adw::prelude::*;
use gtk::{gdk, glib};
use std::rc::Rc;

pub struct QuickLook {
    dialog: adw::Dialog,
    preview: Rc<Preview>,
}

impl QuickLook {
    /// `step` pasa al archivo anterior o siguiente.
    pub fn open(
        parent: &adw::ApplicationWindow,
        selected: Vec<Entry>,
        step: impl Fn(i32) + 'static,
        closed: impl Fn() + 'static,
    ) -> Self {
        let preview = Preview::new();
        preview.root.set_vexpand(true);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&preview.root));
        // Casi toda la ventana.
        let dialog = adw::Dialog::builder()
            .title(tr!("Vista rápida"))
            .child(&view)
            .content_width((parent.width() - 80).max(360))
            .content_height((parent.height() - 80).max(320))
            .focus_widget(&view)
            .build();
        view.set_focusable(true);

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = dialog.downgrade();
        keys.connect_key_pressed(move |_, key, _, state| {
            use gdk::ModifierType as M;
            if state.intersects(M::CONTROL_MASK | M::ALT_MASK | M::SHIFT_MASK) {
                return glib::Propagation::Proceed;
            }
            match key {
                gdk::Key::space | gdk::Key::Escape => {
                    if let Some(dialog) = weak.upgrade() {
                        dialog.close();
                    }
                }
                gdk::Key::Left | gdk::Key::Up => step(-1),
                gdk::Key::Right | gdk::Key::Down => step(1),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        dialog.add_controller(keys);
        let shown = preview.clone();
        dialog.connect_closed(move |_| {
            shown.clear();
            closed();
        });
        dialog.present(Some(parent));
        preview.show(selected);
        Self { dialog, preview }
    }

    pub fn show(&self, selected: Vec<Entry>) {
        self.preview.show(selected);
    }

    pub fn close(&self) {
        self.dialog.force_close();
    }
}
