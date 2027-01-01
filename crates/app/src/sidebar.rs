use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use offload_core::{DetectedCamera, DeviceInfo, DeviceKind, detect_cameras_native};

/// Entry displayed in the sidebar for a connected volume, USB camera, or folder.
#[derive(Debug, Clone)]
pub struct SidebarDevice {
    pub info: DeviceInfo,
    pub mount: Option<gio::Mount>,
    pub camera_port: Option<String>,
}

/// Callback invoked when the user selects, ejects/disconnects, or removes a device.
pub struct SidebarCallbacks {
    pub on_select: Box<dyn Fn(SidebarDevice)>,
    pub on_eject: Box<dyn Fn(SidebarDevice)>,
    pub on_removed: Box<dyn Fn(String)>,
    /// A row was clicked or activated, even if it was already selected.
    pub on_activate: Box<dyn Fn()>,
    /// The lists were rebuilt. The argument tells whether any device or folder is listed.
    pub on_devices_changed: Box<dyn Fn(bool)>,
}

/// Manages the grouped sidebar lists and live `gio::VolumeMonitor` watching.
pub struct SidebarController {
    pub root: gtk::Widget,
    cameras_label: gtk::Label,
    cameras_list: gtk::ListBox,
    storage_label: gtk::Label,
    storage_list: gtk::ListBox,
    folders_label: gtk::Label,
    folders_list: gtk::ListBox,
    monitor: gio::VolumeMonitor,
    manual_folders: RefCell<Vec<SidebarDevice>>,
    cameras: RefCell<Vec<SidebarDevice>>,
    detect_in_flight: Cell<bool>,
    camera_poll_paused: Cell<bool>,
    callbacks: Rc<SidebarCallbacks>,
}

impl SidebarController {
    pub fn new(callbacks: SidebarCallbacks) -> Rc<Self> {
        let builder = gtk::Builder::from_resource("/io/github/ranjandas/Offload/ui/sidebar.ui");
        let root: gtk::Widget = builder
            .object("sidebar_root")
            .expect("sidebar_root missing");
        let cameras_label: gtk::Label = builder
            .object("cameras_label")
            .expect("cameras_label missing");
        let cameras_list: gtk::ListBox = builder
            .object("cameras_list")
            .expect("cameras_list missing");
        let storage_label: gtk::Label = builder
            .object("storage_label")
            .expect("storage_label missing");
        let storage_list: gtk::ListBox = builder
            .object("storage_list")
            .expect("storage_list missing");
        let folders_label: gtk::Label = builder
            .object("folders_label")
            .expect("folders_label missing");
        let folders_list: gtk::ListBox = builder
            .object("folders_list")
            .expect("folders_list missing");

        let controller = Rc::new(Self {
            root,
            cameras_label,
            cameras_list,
            storage_label,
            storage_list,
            folders_label,
            folders_list,
            monitor: gio::VolumeMonitor::get(),
            manual_folders: RefCell::new(Vec::new()),
            cameras: RefCell::new(Vec::new()),
            detect_in_flight: Cell::new(false),
            camera_poll_paused: Cell::new(false),
            callbacks: Rc::new(callbacks),
        });

        controller.wire_list_selection(&controller.cameras_list, "cameras");
        controller.wire_list_selection(&controller.storage_list, "storage");
        controller.wire_list_selection(&controller.folders_list, "folders");
        controller.connect_volume_monitor();
        controller.refresh();
        controller.refresh_cameras();
        controller.start_camera_polling();
        controller
    }

    fn wire_list_selection(self: &Rc<Self>, list: &gtk::ListBox, active_group: &'static str) {
        let callbacks = Rc::clone(&self.callbacks);
        list.connect_row_activated(move |_, _| (callbacks.on_activate)());

        let this = Rc::clone(self);
        list.connect_row_selected(move |_, row| {
            let Some(row) = row else {
                return;
            };
            // Keep single selection across all three grouped lists.
            if active_group != "cameras" {
                this.cameras_list.unselect_all();
            }
            if active_group != "storage" {
                this.storage_list.unselect_all();
            }
            if active_group != "folders" {
                this.folders_list.unselect_all();
            }
            if let Some(dev) = this.device_for_row(row) {
                (this.callbacks.on_select)(dev);
            }
        });
    }

    fn device_for_row(&self, row: &gtk::ListBoxRow) -> Option<SidebarDevice> {
        let id = row.widget_name();
        let id = id.as_str();
        self.cameras
            .borrow()
            .iter()
            .chain(self.manual_folders.borrow().iter())
            .find(|d| d.info.id == id)
            .cloned()
            .or_else(|| {
                self.discover_removable_mounts()
                    .into_iter()
                    .find(|d| d.info.id == id)
            })
    }

    fn connect_volume_monitor(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.monitor.connect_mount_added(move |_, mount| {
            if let Some(ctrl) = weak.upgrade() {
                ctrl.refresh();
                let uri = mount.root().uri();
                if uri.starts_with("gphoto2://") || uri.starts_with("mtp://") {
                    ctrl.refresh_cameras();
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.monitor.connect_mount_removed(move |_, mount| {
            if let Some(ctrl) = weak.upgrade() {
                if let Some(root) = mount.root().path() {
                    let id = root.to_string_lossy().into_owned();
                    (ctrl.callbacks.on_removed)(id);
                }
                ctrl.refresh();
                let uri = mount.root().uri();
                if uri.starts_with("gphoto2://") || uri.starts_with("mtp://") {
                    ctrl.refresh_cameras();
                }
            }
        });
    }

    fn start_camera_polling(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_secs(4), move || {
            let Some(ctrl) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            ctrl.refresh_cameras();
            glib::ControlFlow::Continue
        });
    }

    pub fn set_camera_polling_paused(&self, paused: bool) {
        self.camera_poll_paused.set(paused);
    }

    pub fn refresh_cameras(self: &Rc<Self>) {
        if self.detect_in_flight.get() || self.camera_poll_paused.get() {
            return;
        }
        self.detect_in_flight.set(true);
        let (tx, rx) = mpsc::channel::<Vec<DetectedCamera>>();

        thread::spawn(move || {
            let detected = match detect_cameras_native() {
                Ok(cams) => cams,
                Err(err) => {
                    tracing::debug!("libgphoto2 auto-detect failed: {err}");
                    Vec::new()
                }
            };
            let _ = tx.send(detected);
        });

        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(ctrl) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            match rx.try_recv() {
                Ok(detected) => {
                    ctrl.detect_in_flight.set(false);
                    let devices: Vec<SidebarDevice> = detected
                        .into_iter()
                        .map(|cam| SidebarDevice {
                            info: DeviceInfo {
                                id: format!("gphoto2:{}", cam.port),
                                name: cam.model.clone(),
                                model: Some(cam.model),
                                kind: DeviceKind::UsbCamera,
                                root_path: None,
                                total_bytes: None,
                                available_bytes: None,
                            },
                            mount: None,
                            camera_port: Some(cam.port),
                        })
                        .collect();
                    let changed = {
                        let prev = ctrl.cameras.borrow();
                        prev.len() != devices.len()
                            || prev
                                .iter()
                                .zip(devices.iter())
                                .any(|(a, b)| a.info.id != b.info.id || a.info.name != b.info.name)
                    };
                    if changed {
                        ctrl.set_cameras(devices);
                    }
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    ctrl.detect_in_flight.set(false);
                    glib::ControlFlow::Break
                }
            }
        });
    }

    pub fn add_local_folder(self: &Rc<Self>, path: PathBuf) -> SidebarDevice {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Folder")
            .to_string();
        let id = path.to_string_lossy().into_owned();

        let existing = self
            .manual_folders
            .borrow()
            .iter()
            .find(|d| d.info.id == id)
            .cloned();
        let dev = existing.unwrap_or_else(|| {
            let entry = SidebarDevice {
                info: DeviceInfo {
                    id: id.clone(),
                    name,
                    model: None,
                    kind: DeviceKind::LocalFolder,
                    root_path: Some(path),
                    total_bytes: None,
                    available_bytes: None,
                },
                mount: None,
                camera_port: None,
            };
            self.manual_folders.borrow_mut().push(entry.clone());
            entry
        });

        self.refresh();
        (self.callbacks.on_select)(dev.clone());
        dev
    }

    pub fn set_cameras(self: &Rc<Self>, cameras: Vec<SidebarDevice>) {
        let removed_ids: Vec<String> = {
            let prev = self.cameras.borrow();
            prev.iter()
                .filter(|old| !cameras.iter().any(|c| c.info.id == old.info.id))
                .map(|old| old.info.id.clone())
                .collect()
        };
        *self.cameras.borrow_mut() = cameras;
        self.refresh();
        for id in removed_ids {
            (self.callbacks.on_removed)(id);
        }
    }

    /// Return any active `gvfs-gphoto2` or `mtp` mounts holding a USB camera lock.
    pub fn gvfs_camera_mounts(&self) -> Vec<gio::Mount> {
        self.monitor
            .mounts()
            .into_iter()
            .filter(|m| {
                let uri = m.root().uri();
                uri.starts_with("gphoto2://") || uri.starts_with("mtp://")
            })
            .collect()
    }

    pub fn refresh(self: &Rc<Self>) {
        let cameras = self.cameras.borrow().clone();
        let mounts = self.discover_removable_mounts();
        let folders = self.manual_folders.borrow().clone();

        self.rebuild_list(&self.cameras_list, &self.cameras_label, &cameras);
        self.rebuild_list(&self.storage_list, &self.storage_label, &mounts);
        self.rebuild_list(&self.folders_list, &self.folders_label, &folders);

        let has_devices = !(cameras.is_empty() && mounts.is_empty() && folders.is_empty());
        (self.callbacks.on_devices_changed)(has_devices);
    }

    fn discover_removable_mounts(&self) -> Vec<SidebarDevice> {
        let mut out = Vec::new();
        for mount in self.monitor.mounts() {
            if mount.is_shadowed() {
                continue;
            }
            let Some(root) = mount.root().path() else {
                continue;
            };
            // Skip standard GVFS camera mounts from removable storage list;
            // USB cameras are handled separately by the gphoto2 backend.
            let uri = mount.root().uri();
            if uri.starts_with("gphoto2://") || uri.starts_with("mtp://") {
                continue;
            }
            let is_removable = mount
                .volume()
                .and_then(|v| v.drive())
                .map(|d| d.is_removable() || d.is_media_removable())
                .unwrap_or(false)
                || root.starts_with("/run/media")
                || root.starts_with("/media");
            if !is_removable {
                continue;
            }

            let (total_bytes, available_bytes) = query_fs_space(&mount.root());
            let name = mount.name().to_string();
            let id = root.to_string_lossy().into_owned();
            out.push(SidebarDevice {
                info: DeviceInfo {
                    id,
                    name,
                    model: None,
                    kind: DeviceKind::SdCard,
                    root_path: Some(root),
                    total_bytes,
                    available_bytes,
                },
                mount: Some(mount),
                camera_port: None,
            });
        }
        out.sort_by(|a, b| a.info.name.cmp(&b.info.name));
        out
    }

    fn rebuild_list(
        self: &Rc<Self>,
        list: &gtk::ListBox,
        header: &gtk::Label,
        items: &[SidebarDevice],
    ) {
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }

        let visible = !items.is_empty();
        header.set_visible(visible);
        list.set_visible(visible);

        for dev in items {
            let row = self.build_row(dev);
            list.append(&row);
        }
    }

    fn build_row(&self, dev: &SidebarDevice) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&dev.info.id);

        let hbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(4)
            .build();

        let icon_name = match dev.info.kind {
            DeviceKind::UsbCamera => "camera-photo-symbolic",
            DeviceKind::SdCard => "media-flash-sd-mmc-symbolic",
            DeviceKind::LocalFolder => "folder-symbolic",
        };
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_valign(gtk::Align::Center);
        hbox.append(&icon);

        let meta_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .build();

        let name_label = gtk::Label::builder()
            .label(&dev.info.name)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        meta_box.append(&name_label);

        let subtitle = format_device_subtitle(&dev.info);
        let sub_label = gtk::Label::builder()
            .label(&subtitle)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label"])
            .build();
        meta_box.append(&sub_label);

        if let (Some(total), Some(avail)) = (dev.info.total_bytes, dev.info.available_bytes)
            && total > 0
        {
            let used_fraction = (total.saturating_sub(avail) as f64 / total as f64).clamp(0.0, 1.0);
            let bar = gtk::ProgressBar::builder()
                .fraction(used_fraction)
                .margin_top(2)
                .css_classes(["capacity-bar"])
                .build();
            meta_box.append(&bar);
        }

        hbox.append(&meta_box);

        if dev.mount.is_some() || dev.info.kind == DeviceKind::UsbCamera {
            let is_camera = dev.info.kind == DeviceKind::UsbCamera;
            let tooltip = if is_camera { "Disconnect" } else { "Eject" };
            let a11y_label = if is_camera {
                format!("Disconnect {}", dev.info.name)
            } else {
                format!("Eject {}", dev.info.name)
            };
            let eject_btn = gtk::Button::builder()
                .icon_name("media-eject-symbolic")
                .tooltip_text(tooltip)
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            eject_btn.update_property(&[gtk::accessible::Property::Label(&a11y_label)]);

            let callbacks = Rc::clone(&self.callbacks);
            let dev_clone = dev.clone();
            eject_btn.connect_clicked(move |_| {
                (callbacks.on_eject)(dev_clone.clone());
            });
            hbox.append(&eject_btn);
        }

        row.set_child(Some(&hbox));
        row
    }
}

fn query_fs_space(root: &gio::File) -> (Option<u64>, Option<u64>) {
    let attrs = "filesystem::size,filesystem::free";
    match root.query_filesystem_info(attrs, gio::Cancellable::NONE) {
        Ok(info) => {
            let total = if info.has_attribute("filesystem::size") {
                Some(info.attribute_uint64("filesystem::size"))
            } else {
                None
            };
            let free = if info.has_attribute("filesystem::free") {
                Some(info.attribute_uint64("filesystem::free"))
            } else {
                None
            };
            (total, free)
        }
        Err(_) => (None, None),
    }
}

fn format_device_subtitle(info: &DeviceInfo) -> String {
    match info.kind {
        DeviceKind::UsbCamera => "Connected by USB".to_string(),
        DeviceKind::LocalFolder => info
            .root_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Local folder".to_string()),
        DeviceKind::SdCard => {
            if let (Some(total), Some(avail)) = (info.total_bytes, info.available_bytes) {
                let used = total.saturating_sub(avail);
                format!("{} of {} used", format_bytes(used), format_bytes(total))
            } else {
                "Removable storage".to_string()
            }
        }
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}
