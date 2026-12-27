//! Panel lateral: carpetas del usuario, papelera y discos (con montaje y expulsión).

use crate::{entry, home, ops, pins, tr};
use gtk::{gio, glib, pango, prelude::*};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub enum Event {
    Open(PathBuf),
    OpenInNewTab(PathBuf),
    /// Clic derecho en una carpeta anclada, en coordenadas de `Sidebar::root`.
    PinMenu(PathBuf, f64, f64),
    Error(String),
}

pub struct Sidebar {
    pub root: gtk::ScrolledWindow,
    pinned: gtk::Box,
    drives: gtk::Box,
    monitor: gio::VolumeMonitor,
    rows: RefCell<Vec<(PathBuf, gtk::Button)>>,
    pin_rows: RefCell<Vec<(PathBuf, gtk::Button)>>,
    drive_rows: RefCell<Vec<(PathBuf, gtk::Button)>>,
    current: RefCell<PathBuf>,
    handler: Box<dyn Fn(Event)>,
}

fn row_button(icon: &gio::Icon, label: &str) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let image = gtk::Image::from_gicon(icon);
    image.set_pixel_size(18);
    content.append(&image);
    content.append(
        &gtk::Label::builder().label(label).xalign(0.0).hexpand(true).ellipsize(pango::EllipsizeMode::End).build(),
    );
    let button = gtk::Button::builder().child(&content).hexpand(true).tooltip_text(label).build();
    button.add_css_class("flat");
    button.add_css_class("side-row");
    button
}

impl Sidebar {
    pub fn new(handler: impl Fn(Event) + 'static) -> Rc<Self> {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.add_css_class("sidebar-list");
        let drives = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let root = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .width_request(230)
            .build();
        let this = Rc::new(Self {
            root,
            pinned: gtk::Box::new(gtk::Orientation::Vertical, 2),
            drives,
            monitor: gio::VolumeMonitor::get(),
            rows: RefCell::default(),
            pin_rows: RefCell::default(),
            drive_rows: RefCell::default(),
            current: RefCell::default(),
            handler: Box::new(handler),
        });

        list.append(&this.place(&gio::ThemedIcon::new("user-home").upcast(), tr!("Inicio"), home::page()));
        let personal = glib::home_dir();
        list.append(&this.place(&entry::folder_icon(&personal), &entry::folder_title(&personal), personal));
        list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        list.append(&this.pinned);
        list.append(&this.place(&gio::ThemedIcon::new("user-trash").upcast(), tr!("Papelera"), ops::trash_files_dir()));
        list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let title = gtk::Label::builder().label(tr!("Este equipo")).xalign(0.0).build();
        title.add_css_class("side-title");
        list.append(&title);
        list.append(&this.drives);

        this.fill_pins();
        let weak = Rc::downgrade(&this);
        pins::on_change(move || weak.upgrade().map(|this| this.fill_pins()).is_some());

        this.fill_drives();
        let weak = Rc::downgrade(&this);
        let refresh = move || {
            if let Some(this) = weak.upgrade() {
                this.fill_drives();
            }
        };
        let r = refresh.clone();
        this.monitor.connect_mount_added(move |_, _| r());
        let r = refresh.clone();
        this.monitor.connect_mount_removed(move |_, _| r());
        let r = refresh.clone();
        this.monitor.connect_volume_added(move |_, _| r());
        this.monitor.connect_volume_removed(move |_, _| refresh());
        this
    }

    fn place(self: &Rc<Self>, icon: &gio::Icon, label: &str, path: PathBuf) -> gtk::Button {
        let button = self.link(icon, label, &path);
        self.rows.borrow_mut().push((path, button.clone()));
        button
    }

    fn link(self: &Rc<Self>, icon: &gio::Icon, label: &str, path: &Path) -> gtk::Button {
        let button = row_button(icon, label);
        let (weak, target) = (Rc::downgrade(self), path.to_owned());
        button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                (this.handler)(Event::Open(target.clone()));
            }
        });
        let middle = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_MIDDLE).build();
        let (weak, target) = (Rc::downgrade(self), path.to_owned());
        middle.connect_released(move |_, _, _, _| {
            if let Some(this) = weak.upgrade() {
                (this.handler)(Event::OpenInNewTab(target.clone()));
            }
        });
        button.add_controller(middle);
        button
    }

    fn fill_pins(self: &Rc<Self>) {
        while let Some(child) = self.pinned.first_child() {
            self.pinned.remove(&child);
        }
        self.pin_rows.borrow_mut().clear();
        for path in pins::all() {
            let button = self.link(&entry::folder_icon(&path), &entry::folder_title(&path), &path);
            let right = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
            let (weak, target) = (Rc::downgrade(self), path.clone());
            right.connect_pressed(move |gesture, _, x, y| {
                let (Some(this), Some(row)) = (weak.upgrade(), gesture.widget()) else { return };
                let point = gtk::graphene::Point::new(x as f32, y as f32);
                if let Some(p) = row.compute_point(&this.root, &point) {
                    (this.handler)(Event::PinMenu(target.clone(), p.x().into(), p.y().into()));
                }
            });
            button.add_controller(right);
            self.pinned.append(&button);
            self.pin_rows.borrow_mut().push((path, button));
        }
        self.highlight();
    }

    fn fill_drives(self: &Rc<Self>) {
        while let Some(child) = self.drives.first_child() {
            self.drives.remove(&child);
        }
        self.drive_rows.borrow_mut().clear();
        let disk = gio::ThemedIcon::new("drive-harddisk").upcast();
        self.add_mounted(&disk, tr!("Disco local (/)"), Path::new("/"), None);
        for volume in self.monitor.volumes() {
            match volume.get_mount() {
                Some(mount) => self.add_mount(&mount),
                None => self.add_unmounted(&volume),
            }
        }
        for mount in self.monitor.mounts() {
            if mount.volume().is_none() && !mount.is_shadowed() {
                self.add_mount(&mount);
            }
        }
        self.highlight();
    }

    fn add_mount(self: &Rc<Self>, mount: &gio::Mount) {
        if let Some(path) = mount.root().path().filter(|p| p != Path::new("/")) {
            self.add_mounted(&mount.icon(), &mount.name(), &path, Some(mount));
        }
    }

    fn add_mounted(self: &Rc<Self>, icon: &gio::Icon, label: &str, path: &Path, mount: Option<&gio::Mount>) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        let button = self.link(icon, label, path);
        self.drive_rows.borrow_mut().push((path.to_owned(), button.clone()));
        row.append(&button);
        if let Some(mount) = mount.filter(|m| m.can_eject() || m.can_unmount()) {
            let eject = gtk::Button::builder()
                .icon_name("media-eject-symbolic")
                .tooltip_text(tr!("Expulsar"))
                .valign(gtk::Align::Center)
                .build();
            eject.add_css_class("flat");
            let (weak, mount) = (Rc::downgrade(self), mount.clone());
            eject.connect_clicked(move |_| {
                let (weak, mount) = (weak.clone(), mount.clone());
                glib::spawn_future_local(async move {
                    let (flags, op) = (gio::MountUnmountFlags::NONE, gtk::MountOperation::new(None::<&gtk::Window>));
                    let result = if mount.can_eject() {
                        mount.eject_with_operation_future(flags, Some(&op)).await
                    } else {
                        mount.unmount_with_operation_future(flags, Some(&op)).await
                    };
                    if let (Err(e), Some(this)) = (result, weak.upgrade()) {
                        (this.handler)(Event::Error(e.message().into()));
                    }
                });
            });
            row.append(&eject);
        }
        self.drives.append(&row);
    }

    fn add_unmounted(self: &Rc<Self>, volume: &gio::Volume) {
        if !volume.can_mount() {
            return;
        }
        let button = row_button(&volume.icon(), &volume.name());
        button.add_css_class("unmounted");
        button.set_tooltip_text(Some(tr!("Sin montar: pulsa para montarlo y abrirlo")));
        let (weak, volume) = (Rc::downgrade(self), volume.clone());
        button.connect_clicked(move |button| {
            button.set_sensitive(false);
            let (weak, volume, button) = (weak.clone(), volume.clone(), button.clone());
            glib::spawn_future_local(async move {
                let op = gtk::MountOperation::new(None::<&gtk::Window>);
                let result = volume.mount_future(gio::MountMountFlags::NONE, Some(&op)).await;
                button.set_sensitive(true);
                let Some(this) = weak.upgrade() else { return };
                match result {
                    Ok(()) => {
                        if let Some(path) = volume.get_mount().and_then(|m| m.root().path()) {
                            (this.handler)(Event::Open(path));
                        }
                    }
                    Err(e) => (this.handler)(Event::Error(e.message().into())),
                }
            });
        });
        self.drives.append(&button);
    }

    pub fn set_current(&self, path: &Path) {
        *self.current.borrow_mut() = path.to_owned();
        self.highlight();
    }

    fn highlight(&self) {
        let current = self.current.borrow();
        for (path, button) in self.rows.borrow().iter().chain(self.pin_rows.borrow().iter()).chain(self.drive_rows.borrow().iter()) {
            if *path == *current {
                button.add_css_class("active");
            } else {
                button.remove_css_class("active");
            }
        }
    }
}
