mod archive;
mod conflict;
mod entry;
mod filemanager;
mod filters;
mod group;
mod home;
mod i18n;
mod menu;
mod ops;
mod pane;
mod pins;
mod preview;
mod progress_window;
mod quick;
mod rename;
mod rename_dialog;
mod sandbox;
mod search;
mod session;
mod settings;
mod sidebar;
mod speed;
mod suggest;
mod templates;
mod thumbs;
mod window;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

fn main() -> glib::ExitCode {
    // Antes que nada: dentro del encierro no hay escritorio al que conectarse.
    if sandbox::worker() {
        return glib::ExitCode::SUCCESS;
    }
    i18n::init();
    let app = adw::Application::builder()
        .application_id("dev.waseidel.Ventanal")
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    app.connect_startup(|app| {
        filemanager::register(app);
        let css = gtk::CssProvider::new();
        css.load_from_string(include_str!("style.css"));
        if let Some(display) = gdk::Display::default() {
            // Por encima de ~/.config/gtk-4.0/gtk.css, del que solo se toma el color de acento.
            gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
        }
    });
    app.connect_activate(|app| window::Window::open(app, Vec::new()));
    app.connect_open(|app, files, _| {
        let paths: Vec<_> = files.iter().filter_map(|f| f.path()).collect();
        window::Window::open(app, paths);
    });
    app.run()
}
