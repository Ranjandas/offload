use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use offload_core::{Device, DeviceKind, LocalDevice, MediaItem, ScanOptions};

use crate::media_grid::MediaBrowser;
use crate::sidebar::{SidebarCallbacks, SidebarController, SidebarDevice};

pub struct WindowState {
    pub window: adw::ApplicationWindow,
    pub toast_overlay: adw::ToastOverlay,
    pub header_title: adw::WindowTitle,
    pub status_banner: adw::Banner,
    pub status_hint_label: gtk::Label,
    pub main_stack: gtk::Stack,
    pub select_all_btn: gtk::Button,
    pub sidebar: Rc<SidebarController>,
    pub browser: Rc<MediaBrowser>,
}

fn default_pictures_dir() -> PathBuf {
    glib::user_special_dir(glib::UserDirectory::Pictures)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Pictures")))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn build_and_present(app: &adw::Application) {
    let builder = gtk::Builder::from_resource("/io/github/ranjandas/Offload/ui/window.ui");
    let window: adw::ApplicationWindow = builder.object("window").expect("window missing");
    let toast_overlay: adw::ToastOverlay = builder
        .object("toast_overlay")
        .expect("toast_overlay missing");
    let sidebar_container: gtk::Box = builder
        .object("sidebar_container")
        .expect("sidebar_container missing");
    let header_title: adw::WindowTitle = builder
        .object("header_title")
        .expect("header_title missing");
    let status_banner: adw::Banner = builder
        .object("status_banner")
        .expect("status_banner missing");
    let status_hint_label: gtk::Label = builder
        .object("status_hint_label")
        .expect("status_hint_label missing");
    let main_stack: gtk::Stack = builder.object("main_stack").expect("main_stack missing");
    let open_folder_sidebar_btn: gtk::Button = builder
        .object("open_folder_sidebar_btn")
        .expect("open_folder_sidebar_btn missing");
    let grid_view_btn: gtk::ToggleButton = builder
        .object("grid_view_btn")
        .expect("grid_view_btn missing");
    let list_view_btn: gtk::ToggleButton = builder
        .object("list_view_btn")
        .expect("list_view_btn missing");
    let select_all_btn: gtk::Button = builder
        .object("select_all_btn")
        .expect("select_all_btn missing");
    let hide_imported_btn: gtk::ToggleButton = builder
        .object("hide_imported_btn")
        .expect("hide_imported_btn missing");

    window.set_application(Some(app));

    let empty_builder =
        gtk::Builder::from_resource("/io/github/ranjandas/Offload/ui/empty_state.ui");
    let empty_state_page: adw::StatusPage = empty_builder
        .object("empty_state_page")
        .expect("empty_state_page missing");
    let empty_open_folder_btn: gtk::Button = empty_builder
        .object("empty_open_folder_btn")
        .expect("empty_open_folder_btn missing");

    let browser = MediaBrowser::new(default_pictures_dir());

    main_stack.add_named(&empty_state_page, Some("empty"));
    main_stack.add_named(&browser.root, Some("device"));
    main_stack.set_visible_child_name("empty");

    let state_slot: Rc<std::cell::OnceCell<Rc<WindowState>>> = Rc::new(std::cell::OnceCell::new());

    let slot_select = Rc::clone(&state_slot);
    let slot_eject = Rc::clone(&state_slot);
    let sidebar = SidebarController::new(SidebarCallbacks {
        on_select: Box::new(move |dev| {
            if let Some(state) = slot_select.get() {
                on_device_selected(state, dev);
            }
        }),
        on_eject: Box::new(move |dev| {
            if let Some(state) = slot_eject.get() {
                on_device_eject(state, dev);
            }
        }),
    });

    sidebar_container.append(&sidebar.root);

    let state = Rc::new(WindowState {
        window: window.clone(),
        toast_overlay,
        header_title,
        status_banner,
        status_hint_label,
        main_stack,
        select_all_btn: select_all_btn.clone(),
        sidebar,
        browser,
    });
    let _ = state_slot.set(Rc::clone(&state));

    let state_counts = Rc::clone(&state);
    state
        .browser
        .set_on_selection_changed(move |selected, shown, imported| {
            let subtitle = if selected > 0 {
                format!("{selected} selected · {shown} shown")
            } else if imported > 0 {
                format!("{shown} items · {imported} already imported")
            } else {
                format!("{shown} items")
            };
            state_counts.header_title.set_subtitle(&subtitle);
            state_counts
                .select_all_btn
                .set_label(if shown > 0 && selected == shown {
                    "Select None"
                } else {
                    "Select All"
                });
        });

    let browser_view = Rc::clone(&state.browser);
    grid_view_btn.connect_toggled(move |btn| {
        if btn.is_active() {
            browser_view.set_view_mode(true);
        }
    });
    let browser_list = Rc::clone(&state.browser);
    list_view_btn.connect_toggled(move |btn| {
        if btn.is_active() {
            browser_list.set_view_mode(false);
        }
    });

    let browser_sel = Rc::clone(&state.browser);
    select_all_btn.connect_clicked(move |_| {
        browser_sel.select_all_or_none();
    });

    let browser_filter = Rc::clone(&state.browser);
    hide_imported_btn.connect_toggled(move |btn| {
        let hide = btn.is_active();
        btn.set_label(if hide {
            "Showing New Only"
        } else {
            "Hide Imported"
        });
        browser_filter.set_hide_imported(hide);
    });

    wire_actions(&state);

    let state_open = Rc::clone(&state);
    open_folder_sidebar_btn.connect_clicked(move |_| {
        open_folder_dialog(&state_open);
    });

    let state_empty_open = Rc::clone(&state);
    empty_open_folder_btn.connect_clicked(move |_| {
        open_folder_dialog(&state_empty_open);
    });

    let browser_close = Rc::clone(&state.browser);
    window.connect_close_request(move |_| {
        browser_close.cancel_pending();
        glib::Propagation::Proceed
    });

    window.present();
}

fn wire_actions(state: &Rc<WindowState>) {
    let open_action = gio::SimpleAction::new("open-folder", None);
    let state_clone = Rc::clone(state);
    open_action.connect_activate(move |_, _| {
        open_folder_dialog(&state_clone);
    });
    state.window.add_action(&open_action);

    let select_all_action = gio::SimpleAction::new("select-all", None);
    let browser_clone = Rc::clone(&state.browser);
    select_all_action.connect_activate(move |_, _| {
        browser_clone.select_all_or_none();
    });
    state.window.add_action(&select_all_action);

    let about_action = gio::SimpleAction::new("about", None);
    let win_clone = state.window.clone();
    about_action.connect_activate(move |_, _| {
        let about = adw::AboutDialog::builder()
            .application_name(offload_core::APP_NAME)
            .application_icon(offload_core::APP_ID)
            .version(env!("CARGO_PKG_VERSION"))
            .developer_name("Ranjandas")
            .website("https://github.com/Ranjandas/offload")
            .issue_url("https://github.com/Ranjandas/offload/issues")
            .license_type(gtk::License::Gpl30)
            .build();
        about.present(Some(&win_clone));
    });
    state.window.add_action(&about_action);

    let prefs_action = gio::SimpleAction::new("preferences", None);
    let toast_overlay = state.toast_overlay.clone();
    prefs_action.connect_activate(move |_, _| {
        toast_overlay.add_toast(adw::Toast::new("Preferences dialog coming in Milestone 4"));
    });
    state.window.add_action(&prefs_action);
}

fn open_folder_dialog(state: &Rc<WindowState>) {
    let dialog = gtk::FileDialog::builder()
        .title("Open Folder to Import From")
        .modal(true)
        .build();

    let state_clone = Rc::clone(state);
    dialog.select_folder(
        Some(&state.window),
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(file) => {
                if let Some(path) = file.path() {
                    state_clone.sidebar.add_local_folder(path);
                }
            }
            Err(err) => {
                if !err.matches(gtk::DialogError::Dismissed) {
                    tracing::warn!("Open folder failed: {err}");
                }
            }
        },
    );
}

fn on_device_selected(state: &Rc<WindowState>, dev: SidebarDevice) {
    state.status_banner.set_revealed(false);
    state.header_title.set_title(&dev.info.name);
    state.header_title.set_subtitle("Scanning…");
    state.status_hint_label.set_label("Scanning…");
    state.main_stack.set_visible_child_name("device");

    let Some(root_path) = dev.info.root_path.clone() else {
        state
            .header_title
            .set_subtitle("USB camera backend pending");
        return;
    };

    let dev_name = dev.info.name.clone();
    let dev_name_for_ui = dev_name.clone();
    let dev_kind = dev.info.kind;
    let (tx, rx) = mpsc::channel::<offload_core::Result<Vec<MediaItem>>>();

    thread::spawn(move || {
        let local = match dev_kind {
            DeviceKind::SdCard => LocalDevice::new_sd_card(dev_name, root_path),
            _ => LocalDevice::new_folder(dev_name, root_path),
        };
        let res = local.list_media(&ScanOptions::default());
        let _ = tx.send(res);
    });

    let state_clone = Rc::clone(state);
    glib::timeout_add_local(Duration::from_millis(16), move || match rx.try_recv() {
        Ok(Ok(items)) => {
            state_clone.status_hint_label.set_label("Ready");
            state_clone
                .browser
                .set_items(dev_name_for_ui.clone(), items);
            glib::ControlFlow::Break
        }
        Ok(Err(err)) => {
            state_clone.header_title.set_subtitle("Scan failed");
            state_clone.status_hint_label.set_label("Error");
            state_clone.status_banner.set_title(&err.to_string());
            state_clone.status_banner.set_revealed(true);
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
    });
}

fn on_device_eject(state: &Rc<WindowState>, dev: SidebarDevice) {
    let Some(mount) = dev.mount else {
        return;
    };
    let name = dev.info.name.clone();
    let toast_overlay = state.toast_overlay.clone();
    let banner = state.status_banner.clone();
    let browser = Rc::clone(&state.browser);

    browser.cancel_pending();
    mount.unmount_with_operation(
        gio::MountUnmountFlags::NONE,
        gio::MountOperation::NONE,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(()) => {
                toast_overlay.add_toast(adw::Toast::new(&format!("Safely ejected {name}")));
            }
            Err(err) => {
                banner.set_title(&format!("Could not eject {name}: {err}"));
                banner.set_revealed(true);
            }
        },
    );
}
