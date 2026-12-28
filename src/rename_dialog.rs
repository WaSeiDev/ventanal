//! Diálogo para renombrar varios elementos, con la vista previa de cómo quedará cada uno.

use crate::entry::visible_name;
use crate::rename::{self, Item, Rule};
use crate::{tr, trn};
use adw::prelude::*;
use gtk::{glib, pango};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// Más filas no se leen y harían lento escribir. Se comprueban todos igualmente.
const PREVIEW_ROWS: usize = 200;

/// Devuelve los cambios aceptados, como (ruta actual, ruta nueva).
pub async fn ask(parent: &impl IsA<gtk::Widget>, items: Vec<Item>) -> Option<Vec<(PathBuf, PathBuf)>> {
    let modes = [tr!("Buscar y reemplazar"), tr!("Numerar")];
    let mode = adw::ComboRow::builder().title(tr!("Cómo")).model(&gtk::StringList::new(&modes)).build();
    let field = |title: &str| adw::EntryRow::builder().title(title).activates_default(true).build();
    let find = field(tr!("Buscar (distingue mayúsculas)"));
    let with = field(tr!("Reemplazar por"));
    let extension = adw::SwitchRow::builder().title(tr!("Cambiar también las extensiones")).build();
    let base = field(tr!("Nombre común"));
    let form = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    form.add_css_class("boxed-list");
    for row in [mode.upcast_ref::<gtk::Widget>(), find.upcast_ref(), with.upcast_ref(), extension.upcast_ref(), base.upcast_ref()] {
        form.append(row);
    }

    let rows = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&rows)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(220)
        .vexpand(true)
        .build();
    let summary = gtk::Label::builder().xalign(0.0).wrap(true).build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&form);
    content.append(&scroll);
    content.append(&summary);

    let title = trn!("Cambiar el nombre de {n} elemento", "Cambiar el nombre de {n} elementos", items.len());
    let dialog = adw::AlertDialog::builder().heading(title).extra_child(&content).content_width(560).build();
    dialog.add_responses(&[("cancel", tr!("Cancelar")), ("ok", tr!("Cambiar"))]);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    dialog.set_focus(Some(&find));

    let changes = Rc::new(RefCell::new(Vec::new()));
    let update = {
        let (mode, find, with, extension, base) =
            (mode.downgrade(), find.downgrade(), with.downgrade(), extension.downgrade(), base.downgrade());
        let (dialog, changes) = (dialog.downgrade(), changes.clone());
        Rc::new(move || {
            let (Some(mode), Some(find), Some(with), Some(extension), Some(base), Some(dialog)) = (
                mode.upgrade(),
                find.upgrade(),
                with.upgrade(),
                extension.upgrade(),
                base.upgrade(),
                dialog.upgrade(),
            ) else {
                return;
            };
            let numbering = mode.selected() == 1;
            find.set_visible(!numbering);
            with.set_visible(!numbering);
            extension.set_visible(!numbering);
            base.set_visible(numbering);
            let rule = if numbering {
                Rule::Number { base: base.text().into() }
            } else {
                Rule::Replace { find: find.text().into(), with: with.text().into(), extension: extension.is_active() }
            };
            let names = rename::names(&items, &rule);
            let problems = rename::problems(&items, &names);
            let pairs: Vec<(PathBuf, PathBuf)> = items
                .iter()
                .zip(&names)
                .filter(|(item, name)| item.name != **name)
                .map(|(item, name)| (item.path.clone(), item.path.with_file_name(name)))
                .collect();
            let bad = problems.iter().filter(|p| p.is_some()).count();

            while let Some(child) = rows.first_child() {
                rows.remove(&child);
            }
            // Primero los que dan problemas, para que no queden fuera de la lista.
            let mut order: Vec<usize> = (0..items.len()).collect();
            order.sort_by_key(|i| problems[*i].is_none());
            for i in order.into_iter().take(PREVIEW_ROWS) {
                rows.append(&preview_row(&items[i].name, &names[i], problems[i]));
            }
            summary.set_label(&if bad > 0 {
                trn!("{n} nombre no se puede usar.", "{n} nombres no se pueden usar.", bad)
            } else {
                trn!("Cambiará {n} nombre.", "Cambiarán {n} nombres.", pairs.len())
            });
            if bad > 0 { summary.add_css_class("error") } else { summary.remove_css_class("error") }
            dialog.set_response_enabled("ok", bad == 0 && !pairs.is_empty());
            changes.replace(pairs);
        })
    };
    update();
    let rows_text = [find.clone().upcast::<gtk::Editable>(), with.upcast(), base.upcast()];
    let handlers = rows_text.each_ref().map(|row| {
        let update = update.clone();
        row.connect_changed(move |_| update())
    });
    let again = update.clone();
    let mode_handler = mode.connect_selected_notify(move |_| again());
    let switch_handler = extension.connect_active_notify(move |_| update());

    // El diálogo selecciona el texto al abrirse; el foco va al primer campo.
    let focus = find.clone();
    glib::idle_add_local_once(move || {
        focus.grab_focus();
    });
    let accepted = dialog.choose_future(Some(parent)).await == "ok";
    // Los campos se referencian entre sí: sin esto no se liberarían.
    for (row, handler) in rows_text.iter().zip(handlers) {
        row.disconnect(handler);
    }
    mode.disconnect(mode_handler);
    extension.disconnect(switch_handler);
    accepted.then(|| changes.take())
}

fn preview_row(old: &str, new: &str, problem: Option<&str>) -> gtk::Box {
    let line = gtk::Box::builder().spacing(8).homogeneous(true).build();
    let label = |text: &str| {
        let text = visible_name(text);
        gtk::Label::builder()
            .label(&text)
            .tooltip_text(&text)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::Middle)
            .build()
    };
    let before = label(old);
    before.add_css_class("dim-label");
    line.append(&before);
    line.append(&label(new));
    let row = gtk::Box::new(gtk::Orientation::Vertical, 0);
    row.append(&line);
    if let Some(problem) = problem {
        let note = gtk::Label::builder().label(problem).xalign(1.0).wrap(true).build();
        note.add_css_class("error");
        note.add_css_class("caption");
        row.append(&note);
    }
    row
}
