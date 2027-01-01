use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use offload_core::{
    CameraPreset, CancelToken, Device, DeviceKind, ImportOptions, ImportProgress, ImportReport,
    LibgphotoCamera, LocalDevice, MediaItem, ScanOptions, find_matching_preset, run_import,
};

use crate::import_bar::{
    ImportBar, ImportBarCallbacks, confirm_delete_after_import, count_label, failed_id_set,
    format_short_path,
};
use crate::media_grid::MediaBrowser;
use crate::preferences::{self, PreferencesCallbacks, PreferencesState};
use crate::sidebar::{SidebarCallbacks, SidebarController, SidebarDevice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BannerAction {
    RetryFailed,
    RetryDevice,
}

pub struct WindowState {
    pub window: adw::ApplicationWindow,
    pub toast_overlay: adw::ToastOverlay,
    pub header_title: adw::WindowTitle,
    pub status_banner: adw::Banner,
    pub scanning_page: adw::StatusPage,
    pub main_stack: gtk::Stack,
    pub no_items_page: adw::StatusPage,
    pub split_view: adw::NavigationSplitView,
    pub filter_btn: gtk::MenuButton,
    pub filter_types_box: gtk::Box,
    pub hide_imported_switch: gtk::Switch,
    pub reset_filters_btn: gtk::Button,
    pub sidebar: Rc<SidebarController>,
    pub browser: Rc<MediaBrowser>,
    pub import_bar: Rc<ImportBar>,
    active_device: RefCell<Option<SidebarDevice>>,
    active_camera: RefCell<Option<Arc<LibgphotoCamera>>>,
    import_cancel: RefCell<Option<CancelToken>>,
    last_failed_items: RefCell<Vec<MediaItem>>,
    last_import_options: RefCell<Option<ImportOptions>>,
    banner_action: Cell<BannerAction>,
    group_raw_jpeg: Cell<bool>,
    default_import_folder: RefCell<PathBuf>,
    camera_presets: RefCell<Vec<CameraPreset>>,
}

const IMPORT_NOTIFICATION_ID: &str = "import-finished";

enum ImportEvent {
    Progress(ImportProgress),
    Finished(ImportReport),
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
    let content_root: gtk::Box = builder
        .object("content_root")
        .expect("content_root missing");
    let header_title: adw::WindowTitle = builder
        .object("header_title")
        .expect("header_title missing");
    let status_banner: adw::Banner = builder
        .object("status_banner")
        .expect("status_banner missing");
    let scanning_page: adw::StatusPage = builder
        .object("scanning_page")
        .expect("scanning_page missing");
    let main_stack: gtk::Stack = builder.object("main_stack").expect("main_stack missing");
    let open_folder_sidebar_btn: gtk::Button = builder
        .object("open_folder_sidebar_btn")
        .expect("open_folder_sidebar_btn missing");
    let view_mode_btn: gtk::Button = builder
        .object("view_mode_btn")
        .expect("view_mode_btn missing");
    let filter_btn: gtk::MenuButton = builder.object("filter_btn").expect("filter_btn missing");
    let filter_types_box: gtk::Box = builder
        .object("filter_types_box")
        .expect("filter_types_box missing");
    let hide_imported_switch: gtk::Switch = builder
        .object("hide_imported_switch")
        .expect("hide_imported_switch missing");
    let reset_filters_btn: gtk::Button = builder
        .object("reset_filters_btn")
        .expect("reset_filters_btn missing");

    window.set_application(Some(app));

    let empty_builder =
        gtk::Builder::from_resource("/io/github/ranjandas/Offload/ui/empty_state.ui");
    let no_device_page: adw::StatusPage = empty_builder
        .object("no_device_page")
        .expect("no_device_page missing");
    let no_items_page: adw::StatusPage = empty_builder
        .object("no_items_page")
        .expect("no_items_page missing");
    let window_stack: gtk::Stack = builder
        .object("window_stack")
        .expect("window_stack missing");
    let split_view: adw::NavigationSplitView =
        builder.object("split_view").expect("split_view missing");
    let narrow_breakpoint: adw::Breakpoint = builder
        .object("narrow_breakpoint")
        .expect("narrow_breakpoint missing");
    let view_menu_btn: gtk::MenuButton = builder
        .object("view_menu_btn")
        .expect("view_menu_btn missing");

    let default_dest =
        preferences::load_default_import_folder().unwrap_or_else(default_pictures_dir);
    let initial_presets = preferences::load_camera_presets();
    let browser = MediaBrowser::new(default_dest.clone());

    // View controls only make sense while photos, or an empty result, are shown.
    {
        let view_mode_btn = view_mode_btn.clone();
        let filter_btn = filter_btn.clone();
        main_stack.connect_visible_child_name_notify(move |stack| {
            let browsing = is_browsing(stack);
            view_mode_btn.set_visible(browsing);
            filter_btn.set_visible(browsing);
            view_menu_btn.set_visible(browsing);
        });
    }
    main_stack.add_named(&no_device_page, Some("empty"));
    main_stack.add_named(&no_items_page, Some("no-items"));
    main_stack.add_named(&browser.root, Some("device"));
    main_stack.set_visible_child_name("empty");

    let state_slot: Rc<std::cell::OnceCell<Rc<WindowState>>> = Rc::new(std::cell::OnceCell::new());

    let slot_select = Rc::clone(&state_slot);
    let slot_eject = Rc::clone(&state_slot);
    let slot_removed = Rc::clone(&state_slot);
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
        on_removed: Box::new(move |device_id| {
            if let Some(state) = slot_removed.get() {
                on_device_removed(state, &device_id);
            }
        }),
        on_activate: {
            let split_view = split_view.clone();
            Box::new(move || split_view.set_show_content(true))
        },
        on_devices_changed: Box::new(move |has_devices| {
            window_stack.set_visible_child_name(if has_devices { "browser" } else { "welcome" });
        }),
    });

    sidebar_container.append(&sidebar.root);

    let slot_import = Rc::clone(&state_slot);
    let slot_cancel = Rc::clone(&state_slot);
    let slot_dest = Rc::clone(&state_slot);
    let import_bar = ImportBar::new(
        &window,
        default_dest.clone(),
        ImportBarCallbacks {
            on_import_requested: Box::new(move |opts| {
                if let Some(state) = slot_import.get() {
                    request_import(state, opts);
                }
            }),
            on_cancel_requested: Box::new(move || {
                if let Some(state) = slot_cancel.get()
                    && let Some(token) = state.import_cancel.borrow().as_ref()
                {
                    token.cancel();
                }
            }),
            on_destination_changed: Box::new(move |path, tmpl| {
                if let Some(state) = slot_dest.get() {
                    state.browser.set_destination(path, tmpl);
                }
            }),
        },
    );
    import_bar.set_presets(&initial_presets, &default_dest);
    content_root.append(&import_bar.root);

    {
        let bar = Rc::clone(&import_bar);
        narrow_breakpoint.connect_apply(move |_| bar.set_compact(true));
        let bar = Rc::clone(&import_bar);
        narrow_breakpoint.connect_unapply(move |_| bar.set_compact(false));
    }

    let state = Rc::new(WindowState {
        window: window.clone(),
        toast_overlay,
        header_title,
        status_banner: status_banner.clone(),
        scanning_page,
        main_stack,
        no_items_page,
        split_view,
        filter_btn,
        filter_types_box,
        hide_imported_switch: hide_imported_switch.clone(),
        reset_filters_btn: reset_filters_btn.clone(),
        sidebar,
        browser,
        import_bar,
        active_device: RefCell::new(None),
        active_camera: RefCell::new(None),
        import_cancel: RefCell::new(None),
        last_failed_items: RefCell::new(Vec::new()),
        last_import_options: RefCell::new(None),
        banner_action: Cell::new(BannerAction::RetryFailed),
        group_raw_jpeg: Cell::new(
            preferences::load_settings()
                .map(|s| s.boolean("group-raw-jpeg"))
                .unwrap_or(true),
        ),
        default_import_folder: RefCell::new(default_dest),
        camera_presets: RefCell::new(initial_presets),
    });
    let _ = state_slot.set(Rc::clone(&state));

    // Apply saved preferences now that bar callbacks can reach the window state.
    state
        .import_bar
        .set_template(preferences::load_default_template());
    if let Some(limit) = preferences::load_cache_limit_bytes() {
        state.browser.set_disk_cache_limit(limit);
    }

    let state_retry = Rc::clone(&state);
    status_banner.connect_button_clicked(move |_| match state_retry.banner_action.get() {
        BannerAction::RetryFailed => retry_failed_items(&state_retry),
        BannerAction::RetryDevice => rescan_active_device(&state_retry),
    });

    let select_all_action = gio::SimpleAction::new("select-all", None);
    let select_none_action = gio::SimpleAction::new("select-none", None);
    select_all_action.set_enabled(false);
    select_none_action.set_enabled(false);

    let browser_clone = Rc::clone(&state.browser);
    select_all_action.connect_activate(move |_, _| {
        browser_clone.select_all();
    });
    state.window.add_action(&select_all_action);

    let browser_clone = Rc::clone(&state.browser);
    select_none_action.connect_activate(move |_, _| {
        browser_clone.select_none();
    });
    state.window.add_action(&select_none_action);

    let state_counts = Rc::clone(&state);
    let select_all_counts = select_all_action.clone();
    let select_none_counts = select_none_action.clone();
    state.browser.set_on_selection_changed(move |counts| {
        let browsing = is_browsing(&state_counts.main_stack);
        select_all_counts.set_enabled(browsing && counts.selected < counts.shown);
        select_none_counts.set_enabled(browsing && counts.selected > 0);

        let subtitle = if counts.selected > 0 {
            format!("{} of {} selected", counts.selected, counts.shown)
        } else if counts.shown_imported > 0 {
            format!(
                "{} · {} already imported",
                count_label(counts.shown, "item", "items"),
                counts.shown_imported
            )
        } else {
            count_label(counts.shown, "item", "items")
        };
        let filter = state_counts.browser.type_filter();
        let hide = state_counts.browser.hide_imported();
        let subtitle = if filter.is_empty() && !hide {
            subtitle
        } else {
            format!("{subtitle} · {}", filter.button_label(hide))
        };
        state_counts.header_title.set_subtitle(&subtitle);
        show_items_or_placeholder(&state_counts, counts.shown == 0);
        state_counts.import_bar.update_counts(counts);
    });

    // While scanning or after a failed scan, the browser still holds the items
    // of the previous device, so there is nothing visible to select.
    state
        .main_stack
        .connect_visible_child_name_notify(move |stack| {
            if !is_browsing(stack) {
                select_all_action.set_enabled(false);
                select_none_action.set_enabled(false);
            }
        });

    let browser_view = Rc::clone(&state.browser);
    let showing_grid = Cell::new(true);
    view_mode_btn.connect_clicked(move |btn| {
        let grid = !showing_grid.get();
        showing_grid.set(grid);
        browser_view.set_view_mode(grid);
        // The button always offers the view that is not showing.
        let (icon, tooltip, label) = if grid {
            ("view-list-symbolic", "List View", "List view")
        } else {
            ("view-grid-symbolic", "Grid View", "Grid view")
        };
        btn.set_icon_name(icon);
        btn.set_tooltip_text(Some(tooltip));
        btn.update_property(&[gtk::accessible::Property::Label(label)]);
    });

    let state_filter_switch = Rc::clone(&state);
    hide_imported_switch.connect_state_set(move |_, active| {
        state_filter_switch.browser.set_hide_imported(active);
        update_filter_indicator(&state_filter_switch);
        glib::Propagation::Proceed
    });

    let state_reset = Rc::clone(&state);
    reset_filters_btn.connect_clicked(move |_| {
        state_reset.browser.reset_filters();
        state_reset.hide_imported_switch.set_active(false);
        rebuild_filter_popover(&state_reset);
    });

    wire_actions(&state);

    let state_open = Rc::clone(&state);
    open_folder_sidebar_btn.connect_clicked(move |_| {
        open_folder_dialog(&state_open);
    });

    // The window shows the same result, so drop the notification once it is seen.
    window.connect_is_active_notify(|win| {
        if win.is_active()
            && let Some(app) = win.application()
        {
            app.withdraw_notification(IMPORT_NOTIFICATION_ID);
        }
    });

    let state_close = Rc::clone(&state);
    window.connect_close_request(move |_| {
        state_close.browser.cancel_pending();
        if let Some(token) = state_close.import_cancel.borrow().as_ref() {
            token.cancel();
        }
        if let Some(cam) = state_close.active_camera.borrow_mut().take() {
            cam.close();
        }
        glib::Propagation::Proceed
    });

    window.present();
}

fn is_browsing(stack: &gtk::Stack) -> bool {
    matches!(
        stack.visible_child_name().as_deref(),
        Some("device" | "no-items")
    )
}

/// Swap the photo view for a placeholder when a scanned device has nothing to show.
fn show_items_or_placeholder(state: &Rc<WindowState>, is_empty: bool) {
    if !is_browsing(&state.main_stack) {
        return;
    }
    if !is_empty {
        state.main_stack.set_visible_child_name("device");
        return;
    }
    let (title, description) = if state.browser.has_items() {
        (
            "No Matching Photos",
            "Change or reset the filter to see more",
        )
    } else {
        (
            "No Photos Found",
            "This device has no photos or videos to import",
        )
    };
    state.no_items_page.set_title(title);
    state.no_items_page.set_description(Some(description));
    state.main_stack.set_visible_child_name("no-items");
}

fn wire_actions(state: &Rc<WindowState>) {
    let open_action = gio::SimpleAction::new("open-folder", None);
    let state_clone = Rc::clone(state);
    open_action.connect_activate(move |_, _| {
        open_folder_dialog(&state_clone);
    });
    state.window.add_action(&open_action);

    let import_action = gio::SimpleAction::new("import", None);
    let state_import = Rc::clone(state);
    import_action.connect_activate(move |_, _| {
        if state_import.active_device.borrow().is_some()
            && state_import.import_cancel.borrow().is_none()
        {
            let opts = state_import.import_bar.current_options();
            request_import(&state_import, opts);
        }
    });
    state.window.add_action(&import_action);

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
    let state_prefs = Rc::clone(state);
    prefs_action.connect_activate(move |_, _| {
        let cache_stats = state_prefs.browser.cache_stats();
        let group_raw = state_prefs.group_raw_jpeg.get();
        let default_folder = state_prefs.default_import_folder.borrow().clone();
        let presets = state_prefs.camera_presets.borrow().clone();
        let s1 = Rc::clone(&state_prefs);
        let s2 = Rc::clone(&state_prefs);
        let s3 = Rc::clone(&state_prefs);
        let s4 = Rc::clone(&state_prefs);
        let s5 = Rc::clone(&state_prefs);
        let s6 = Rc::clone(&state_prefs);
        preferences::present_preferences(
            &state_prefs.window,
            PreferencesState {
                default_folder,
                current_template: preferences::load_default_template(),
                group_raw_jpeg: group_raw,
                presets,
                cache_stats,
            },
            PreferencesCallbacks {
                on_group_raw_changed: Box::new(move |enabled| {
                    s1.group_raw_jpeg.set(enabled);
                    rescan_active_device(&s1);
                }),
                on_clear_cache: Box::new(move || s2.browser.clear_cache()),
                on_cache_limit_changed: Box::new(move |bytes| {
                    s3.browser.set_disk_cache_limit(bytes);
                }),
                on_default_folder_changed: Box::new(move |path| {
                    *s4.default_import_folder.borrow_mut() = path.clone();
                    let presets = s4.camera_presets.borrow();
                    s4.import_bar.set_presets(&presets, &path);
                    s4.import_bar.set_destination(path);
                }),
                on_default_template_changed: Box::new(move |template| {
                    s6.import_bar.set_template(template);
                }),
                on_presets_changed: Box::new(move |updated| {
                    let default_folder = s5.default_import_folder.borrow().clone();
                    s5.import_bar.set_presets(&updated, &default_folder);
                    *s5.camera_presets.borrow_mut() = updated;
                }),
            },
        );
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
                    state_clone.split_view.set_show_content(true);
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

/// Tell the person that an import ended while they were using another app.
fn notify_import_finished(window: &adw::ApplicationWindow, title: &str, body: &str) {
    if window.is_active() {
        return;
    }
    if let Some(app) = window.application() {
        let notification = gio::Notification::new(title);
        notification.set_body(Some(body));
        app.send_notification(Some(IMPORT_NOTIFICATION_ID), &notification);
    }
}

fn rescan_active_device(state: &Rc<WindowState>) {
    // Bind first so the borrow ends before `on_device_selected` borrows mutably.
    let active = state.active_device.borrow().clone();
    if let Some(dev) = active {
        on_device_selected(state, dev);
    }
}

fn on_device_selected(state: &Rc<WindowState>, dev: SidebarDevice) {
    tracing::debug!(device = %dev.info.name, kind = ?dev.info.kind, "Device selected");
    state.status_banner.set_revealed(false);
    state.header_title.set_title(&dev.info.name);
    state.header_title.set_subtitle("Scanning…");
    state
        .scanning_page
        .set_title(&format!("Scanning {}…", dev.info.name));
    state.main_stack.set_visible_child_name("scanning");
    state.import_bar.root.set_visible(true);
    state.import_bar.set_device_name(&dev.info.name);
    state.last_failed_items.borrow_mut().clear();
    let device_changed = state
        .active_device
        .borrow()
        .as_ref()
        .is_none_or(|prev| prev.info.id != dev.info.id);
    *state.active_device.borrow_mut() = Some(dev.clone());

    let dev_name = dev.info.name.clone();
    let dev_model = dev.info.model.clone();
    let dev_kind = dev.info.kind;
    let group_raw = state.group_raw_jpeg.get();
    // Auto-apply matching per-camera preset destination only when switching devices,
    // so re-scanning (e.g. toggling RAW+JPEG grouping) preserves a manual choice.
    if device_changed {
        let presets = state.camera_presets.borrow();
        let target = find_matching_preset(&presets, &dev_name, dev_model.as_deref())
            .map(|p| p.destination.clone())
            .unwrap_or_else(|| state.default_import_folder.borrow().clone());
        state.import_bar.set_destination(target);
    }

    if dev_kind == DeviceKind::UsbCamera {
        let Some(port) = dev.camera_port.clone() else {
            state.header_title.set_subtitle("Camera not found");
            state.main_stack.set_visible_child_name("empty");
            return;
        };
        let camera = ensure_active_camera(state, &dev_name, &port);
        state.sidebar.set_camera_polling_paused(true);
        let state_after_unmount = Rc::clone(state);
        unmount_gvfs_cameras_then(state, move |unmount_res| {
            if let Err(err_msg) = unmount_res {
                state_after_unmount.sidebar.set_camera_polling_paused(false);
                state_after_unmount.header_title.set_subtitle("Camera busy");
                state_after_unmount
                    .main_stack
                    .set_visible_child_name("empty");
                state_after_unmount
                    .banner_action
                    .set(BannerAction::RetryDevice);
                state_after_unmount
                    .status_banner
                    .set_button_label(Some("Retry"));
                state_after_unmount.status_banner.set_title(&err_msg);
                state_after_unmount.status_banner.set_revealed(true);
                return;
            }
            scan_usb_camera(state_after_unmount, dev_name.clone(), camera, group_raw);
        });
        return;
    }

    if let Some(prev) = state.active_camera.borrow_mut().take() {
        prev.close();
    }
    let Some(root_path) = dev.info.root_path.clone() else {
        state.header_title.set_subtitle("No path available");
        return;
    };

    let dev_name_for_ui = dev_name.clone();
    let (tx, rx) = mpsc::channel::<offload_core::Result<Vec<MediaItem>>>();

    thread::spawn(move || {
        let local = match dev_kind {
            DeviceKind::SdCard => LocalDevice::new_sd_card(dev_name, root_path),
            _ => LocalDevice::new_folder(dev_name, root_path),
        };
        let res = local.list_media(&ScanOptions {
            group_raw_jpeg: group_raw,
            scan_full_volume: false,
        });
        let _ = tx.send(res);
    });

    poll_scan_result(state, dev_name_for_ui, rx, None);
}

fn ensure_active_camera(state: &Rc<WindowState>, name: &str, port: &str) -> Arc<LibgphotoCamera> {
    if let Some(existing) = state.active_camera.borrow().as_ref()
        && existing.port() == port
    {
        return Arc::clone(existing);
    }
    if let Some(prev) = state.active_camera.borrow_mut().take() {
        prev.close();
    }
    let camera = Arc::new(LibgphotoCamera::new(name.to_string(), port.to_string()));
    *state.active_camera.borrow_mut() = Some(Arc::clone(&camera));
    camera
}

fn unmount_gvfs_cameras_then<F>(state: &Rc<WindowState>, on_done: F)
where
    F: FnOnce(std::result::Result<(), String>) + 'static,
{
    let mounts = state.sidebar.gvfs_camera_mounts();
    if mounts.is_empty() {
        on_done(Ok(()));
        return;
    }

    let remaining = Rc::new(Cell::new(mounts.len()));
    let first_error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let on_done = Rc::new(RefCell::new(Some(on_done)));

    for mount in mounts {
        let rem = Rc::clone(&remaining);
        let err_slot = Rc::clone(&first_error);
        let cb = Rc::clone(&on_done);
        let mount_name = mount.name().to_string();
        mount.unmount_with_operation(
            gio::MountUnmountFlags::NONE,
            gio::MountOperation::NONE,
            gio::Cancellable::NONE,
            move |res| {
                if let Err(err) = res
                    && err_slot.borrow().is_none()
                {
                    *err_slot.borrow_mut() =
                        Some(format!("Could not get access to {mount_name}: {err}"));
                }
                let left = rem.get().saturating_sub(1);
                rem.set(left);
                if left == 0
                    && let Some(done) = cb.borrow_mut().take()
                {
                    match err_slot.borrow_mut().take() {
                        Some(msg) => done(Err(msg)),
                        None => done(Ok(())),
                    }
                }
            },
        );
    }
}

fn scan_usb_camera(
    state: Rc<WindowState>,
    dev_name: String,
    camera: Arc<LibgphotoCamera>,
    group_raw: bool,
) {
    let dev_name_for_ui = dev_name.clone();
    let cam_for_ui = Arc::clone(&camera);
    let (tx, rx) = mpsc::channel::<offload_core::Result<Vec<MediaItem>>>();

    thread::spawn(move || {
        let res = camera.list_media(&ScanOptions {
            group_raw_jpeg: group_raw,
            scan_full_volume: false,
        });
        let _ = tx.send(res);
    });

    poll_scan_result(&state, dev_name_for_ui, rx, Some(cam_for_ui));
}

fn poll_scan_result(
    state: &Rc<WindowState>,
    dev_name_for_ui: String,
    rx: mpsc::Receiver<offload_core::Result<Vec<MediaItem>>>,
    camera: Option<Arc<LibgphotoCamera>>,
) {
    let is_usb_camera = camera.is_some();
    let state_clone = Rc::clone(state);
    glib::timeout_add_local(Duration::from_millis(16), move || match rx.try_recv() {
        Ok(Ok(items)) => {
            if is_usb_camera {
                state_clone.sidebar.set_camera_polling_paused(false);
            }
            tracing::debug!(device = %dev_name_for_ui, count = items.len(), "Device scan complete");
            state_clone.main_stack.set_visible_child_name("device");
            state_clone
                .browser
                .set_items(dev_name_for_ui.clone(), items, camera.clone());
            rebuild_filter_popover(&state_clone);
            glib::ControlFlow::Break
        }
        Ok(Err(err)) => {
            if is_usb_camera {
                state_clone.sidebar.set_camera_polling_paused(false);
            }
            state_clone.header_title.set_subtitle("Scan failed");
            state_clone.main_stack.set_visible_child_name("empty");
            state_clone.banner_action.set(BannerAction::RetryDevice);
            state_clone.status_banner.set_button_label(Some("Retry"));
            state_clone.status_banner.set_title(&err.to_string());
            state_clone.status_banner.set_revealed(true);
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(mpsc::TryRecvError::Disconnected) => {
            if is_usb_camera {
                state_clone.sidebar.set_camera_polling_paused(false);
            }
            glib::ControlFlow::Break
        }
    });
}

fn request_import(state: &Rc<WindowState>, options: ImportOptions) {
    let selected = state.browser.selected_items();
    let targets = if selected.is_empty() {
        state.browser.all_shown_items()
    } else {
        selected
    };
    if targets.is_empty() {
        return;
    }

    let device_name = state
        .active_device
        .borrow()
        .as_ref()
        .map(|d| d.info.name.clone())
        .unwrap_or_else(|| "device".to_string());

    if options.delete_after_import {
        let state_confirm = Rc::clone(state);
        let opts_confirm = options.clone();
        let targets_confirm = targets.clone();
        confirm_delete_after_import(
            &state.window,
            targets.len(),
            &device_name,
            &options.dest_root,
            move || {
                start_import(
                    &state_confirm,
                    targets_confirm.clone(),
                    opts_confirm.clone(),
                );
            },
        );
    } else {
        start_import(state, targets, options);
    }
}

fn retry_failed_items(state: &Rc<WindowState>) {
    let failed = state.last_failed_items.borrow().clone();
    let opts = state.last_import_options.borrow().clone();
    if let (false, Some(options)) = (failed.is_empty(), opts) {
        state.status_banner.set_revealed(false);
        state.browser.clear_failed_ids();
        start_import(state, failed, options);
    }
}

fn start_import(state: &Rc<WindowState>, targets: Vec<MediaItem>, options: ImportOptions) {
    let Some(dev) = state.active_device.borrow().clone() else {
        return;
    };
    let is_usb_camera = dev.info.kind == DeviceKind::UsbCamera;
    let camera = if is_usb_camera {
        let Some(port) = dev.camera_port.clone() else {
            return;
        };
        Some(ensure_active_camera(state, &dev.info.name, &port))
    } else {
        None
    };
    let root_path = if is_usb_camera {
        None
    } else {
        let Some(path) = dev.info.root_path.clone() else {
            return;
        };
        Some(path)
    };

    let cancel = CancelToken::new();
    *state.import_cancel.borrow_mut() = Some(cancel.clone());
    *state.last_import_options.borrow_mut() = Some(options.clone());
    state.status_banner.set_revealed(false);
    state.import_bar.set_importing(true);
    if is_usb_camera {
        state.browser.cancel_pending();
        state.sidebar.set_camera_polling_paused(true);
    }

    tracing::debug!(
        device = %dev.info.name,
        items = targets.len(),
        template = ?options.template,
        duplicate_mode = ?options.duplicate_mode,
        delete_after = options.delete_after_import,
        "Starting import job"
    );
    let dest_for_toast = options.dest_root.clone();
    let targets_for_retry = targets.clone();
    let (tx, rx) = mpsc::channel::<ImportEvent>();

    thread::spawn(move || {
        let report = if let Some(cam) = camera {
            run_import(&*cam, &targets, &options, &cancel, |prog| {
                let _ = tx.send(ImportEvent::Progress(prog.clone()));
            })
        } else {
            let local = match dev.info.kind {
                DeviceKind::SdCard => LocalDevice::new_sd_card(dev.info.name, root_path.unwrap()),
                _ => LocalDevice::new_folder(dev.info.name, root_path.unwrap()),
            };
            run_import(&local, &targets, &options, &cancel, |prog| {
                let _ = tx.send(ImportEvent::Progress(prog.clone()));
            })
        };
        let _ = tx.send(ImportEvent::Finished(report));
    });

    let state_clone = Rc::clone(state);
    glib::timeout_add_local(Duration::from_millis(16), move || {
        loop {
            match rx.try_recv() {
                Ok(ImportEvent::Progress(prog)) => {
                    state_clone.import_bar.update_progress(&prog);
                }
                Ok(ImportEvent::Finished(report)) => {
                    if is_usb_camera {
                        state_clone.sidebar.set_camera_polling_paused(false);
                    }
                    state_clone.import_bar.set_importing(false);
                    *state_clone.import_cancel.borrow_mut() = None;

                    if report.cancelled {
                        state_clone
                            .toast_overlay
                            .add_toast(adw::Toast::new("Import cancelled"));
                    } else if !report.failed.is_empty() {
                        let failed_ids = failed_id_set(&report);
                        let retry_list: Vec<MediaItem> = targets_for_retry
                            .iter()
                            .filter(|i| failed_ids.contains(&i.id))
                            .cloned()
                            .collect();
                        *state_clone.last_failed_items.borrow_mut() = retry_list;
                        state_clone.browser.set_failed_ids(failed_ids);
                        state_clone.banner_action.set(BannerAction::RetryFailed);
                        state_clone.status_banner.set_button_label(Some(&format!(
                            "Retry Failed ({})",
                            report.failed.len()
                        )));
                        let msg = format!(
                            "{} could not be imported",
                            count_label(report.failed.len(), "file", "files")
                        );
                        state_clone.status_banner.set_title(&msg);
                        notify_import_finished(&state_clone.window, "Import Incomplete", &msg);
                        state_clone.status_banner.set_revealed(true);
                    } else {
                        let mut msg = format!(
                            "{} imported to {}",
                            count_label(report.imported_items, "item", "items"),
                            format_short_path(&dest_for_toast)
                        );
                        if report.skipped_items > 0 {
                            msg.push_str(&format!(
                                ", {} skipped",
                                count_label(report.skipped_items, "duplicate", "duplicates")
                            ));
                        }
                        if report.deleted_files > 0 {
                            msg.push_str(&format!(
                                ", {} deleted",
                                count_label(report.deleted_files, "original", "originals")
                            ));
                        }
                        notify_import_finished(&state_clone.window, "Import Complete", &msg);
                        let toast = adw::Toast::builder()
                            .title(msg)
                            .use_markup(false)
                            .button_label("Open Folder")
                            .build();
                        let dest_uri = format!("file://{}", dest_for_toast.to_string_lossy());
                        toast.connect_button_clicked(move |_| {
                            let _ = gio::AppInfo::launch_default_for_uri(
                                &dest_uri,
                                gio::AppLaunchContext::NONE,
                            );
                        });
                        state_clone.toast_overlay.add_toast(toast);
                    }

                    state_clone.browser.refresh_status();
                    return glib::ControlFlow::Break;
                }
                Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => return glib::ControlFlow::Break,
            }
        }
    });
}

fn update_filter_indicator(state: &Rc<WindowState>) {
    let filter = state.browser.type_filter();
    let hide = state.browser.hide_imported();
    let active = !filter.is_empty() || hide;
    if active {
        state.filter_btn.add_css_class("accent");
        state
            .filter_btn
            .set_tooltip_text(Some(&format!("Filter: {}", filter.button_label(hide))));
    } else {
        state.filter_btn.remove_css_class("accent");
        state.filter_btn.set_tooltip_text(Some("Filter"));
    }
    state.reset_filters_btn.set_sensitive(active);
}

fn rebuild_filter_popover(state: &Rc<WindowState>) {
    while let Some(child) = state.filter_types_box.first_child() {
        state.filter_types_box.remove(&child);
    }

    let current = state.browser.type_filter();
    let categories = state.browser.available_categories();
    if categories.is_empty() {
        state.filter_types_box.append(
            &gtk::Label::builder()
                .label("No media files found")
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .build(),
        );
    } else {
        for summary in categories {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .build();

            let check = gtk::CheckButton::builder()
                .label(summary.category.label())
                .active(current.contains(summary.category))
                .hexpand(true)
                .build();

            let hint = gtk::Label::builder()
                .label(format!(
                    "{} · {}",
                    summary.extensions.join(", "),
                    summary.count
                ))
                .xalign(1.0)
                .valign(gtk::Align::Center)
                .css_classes(["caption", "dim-label"])
                .build();

            let cat = summary.category;
            let state_cb = Rc::clone(state);
            check.connect_toggled(move |btn| {
                state_cb.browser.set_type_enabled(cat, btn.is_active());
                update_filter_indicator(&state_cb);
            });

            row.append(&check);
            row.append(&hint);
            state.filter_types_box.append(&row);
        }
    }

    update_filter_indicator(state);
}

/// A toast whose text may hold a device name, which must not be parsed as markup.
fn text_toast(text: &str) -> adw::Toast {
    adw::Toast::builder().title(text).use_markup(false).build()
}

fn clear_active_device(state: &Rc<WindowState>) {
    state.browser.cancel_pending();
    if let Some(token) = state.import_cancel.borrow().as_ref() {
        token.cancel();
    }
    if let Some(cam) = state.active_camera.borrow_mut().take() {
        cam.close();
    }
    *state.active_device.borrow_mut() = None;
    state.last_failed_items.borrow_mut().clear();
    state.browser.set_items(String::new(), Vec::new(), None);
    state.import_bar.root.set_visible(false);
    state.status_banner.set_revealed(false);
    state.header_title.set_title(offload_core::APP_NAME);
    state.header_title.set_subtitle("");
    state.split_view.set_show_content(false);
    state.main_stack.set_visible_child_name("empty");
    state.sidebar.set_camera_polling_paused(false);
}

fn on_device_removed(state: &Rc<WindowState>, device_id: &str) {
    let removed_name = state
        .active_device
        .borrow()
        .as_ref()
        .filter(|d| d.info.id == device_id)
        .map(|d| d.info.name.clone());
    if let Some(name) = removed_name {
        clear_active_device(state);
        state
            .toast_overlay
            .add_toast(text_toast(&format!("{name} disconnected")));
    }
}

fn on_device_eject(state: &Rc<WindowState>, dev: SidebarDevice) {
    let name = dev.info.name.clone();
    let is_active = state
        .active_device
        .borrow()
        .as_ref()
        .is_some_and(|active| active.info.id == dev.info.id);

    if dev.info.kind == DeviceKind::UsbCamera {
        if is_active {
            clear_active_device(state);
        }
        state
            .toast_overlay
            .add_toast(text_toast(&format!("{name} can be unplugged")));
        return;
    }

    let Some(mount) = dev.mount else {
        return;
    };
    let toast_overlay = state.toast_overlay.clone();
    let banner = state.status_banner.clone();
    let browser = Rc::clone(&state.browser);
    let state_clone = Rc::clone(state);

    browser.cancel_pending();
    mount.unmount_with_operation(
        gio::MountUnmountFlags::NONE,
        gio::MountOperation::NONE,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(()) => {
                if is_active {
                    clear_active_device(&state_clone);
                }
                toast_overlay.add_toast(text_toast(&format!("{name} can be removed")));
            }
            Err(err) => {
                banner.set_title(&format!("Could not eject {name}: {err}"));
                banner.set_revealed(true);
            }
        },
    );
}
