use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;
use offload_core::{APP_ID, SubfolderTemplate};

use crate::import_bar::format_short_path;
use crate::sidebar::format_bytes;

const CACHE_LIMIT_OPTIONS_MB: [u32; 4] = [128, 256, 512, 1024];

/// Look up the app's `GSettings` safely (returns `None` when running uninstalled
/// without compiled schemas on `GSETTINGS_SCHEMA_DIR`).
pub fn load_settings() -> Option<gio::Settings> {
    let source = gio::SettingsSchemaSource::default()?;
    source.lookup(APP_ID, true)?;
    Some(gio::Settings::new(APP_ID))
}

pub struct PreferencesCallbacks {
    pub on_group_raw_changed: Box<dyn Fn(bool)>,
    pub on_clear_cache: Box<dyn Fn() -> offload_core::Result<()>>,
    pub on_cache_limit_changed: Box<dyn Fn(u64)>,
    pub on_default_folder_changed: Box<dyn Fn(PathBuf)>,
    pub on_default_template_changed: Box<dyn Fn(SubfolderTemplate)>,
}

pub fn present_preferences(
    parent: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    current_dest: PathBuf,
    current_template: SubfolderTemplate,
    group_raw_jpeg: bool,
    cache_stats: offload_core::CacheStats,
    callbacks: PreferencesCallbacks,
) {
    let builder = gtk::Builder::from_resource("/io/github/ranjandas/Offload/ui/preferences.ui");
    let dialog: adw::PreferencesDialog = builder
        .object("preferences_dialog")
        .expect("preferences_dialog missing");
    let default_folder_btn: gtk::Button = builder
        .object("default_folder_btn")
        .expect("default_folder_btn missing");
    let default_template_row: adw::ComboRow = builder
        .object("default_template_row")
        .expect("default_template_row missing");
    let group_raw_row: adw::SwitchRow = builder
        .object("group_raw_row")
        .expect("group_raw_row missing");
    let cache_limit_row: adw::ComboRow = builder
        .object("cache_limit_row")
        .expect("cache_limit_row missing");
    let cache_usage_row: adw::ActionRow = builder
        .object("cache_usage_row")
        .expect("cache_usage_row missing");
    let clear_cache_btn: gtk::Button = builder
        .object("clear_cache_btn")
        .expect("clear_cache_btn missing");

    let settings = load_settings();
    let callbacks = Rc::new(callbacks);

    default_folder_btn.set_label(&format_short_path(&current_dest));
    let tmpl_idx = SubfolderTemplate::ALL
        .iter()
        .position(|&t| t == current_template)
        .unwrap_or(2) as u32;
    default_template_row.set_selected(tmpl_idx);
    group_raw_row.set_active(group_raw_jpeg);

    let current_limit_mb = settings
        .as_ref()
        .map(|s| s.uint("thumbnail-cache-limit-mb"))
        .unwrap_or(256);
    let limit_idx = CACHE_LIMIT_OPTIONS_MB
        .iter()
        .position(|&m| m == current_limit_mb)
        .unwrap_or(1) as u32;
    cache_limit_row.set_selected(limit_idx);

    cache_usage_row.set_subtitle(&format!(
        "{} used across {} thumbnail(s)",
        format_bytes(cache_stats.bytes_used),
        cache_stats.item_count
    ));

    // Default import folder picker
    {
        let win = parent.clone();
        let btn = default_folder_btn.clone();
        let cbs = Rc::clone(&callbacks);
        let settings = settings.clone();
        default_folder_btn.connect_clicked(move |_| {
            let chooser = gtk::FileDialog::builder()
                .title("Select Default Import Folder")
                .modal(true)
                .build();
            let btn = btn.clone();
            let cbs = Rc::clone(&cbs);
            let settings = settings.clone();
            chooser.select_folder(Some(&win), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    btn.set_label(&format_short_path(&path));
                    if let Some(s) = &settings {
                        let _ = s.set_string("default-import-folder", &path.to_string_lossy());
                    }
                    (cbs.on_default_folder_changed)(path);
                }
            });
        });
    }

    // Default template
    {
        let cbs = Rc::clone(&callbacks);
        let settings = settings.clone();
        default_template_row.connect_selected_notify(move |row| {
            let tmpl = SubfolderTemplate::ALL
                .get(row.selected() as usize)
                .copied()
                .unwrap_or(SubfolderTemplate::YearMonthDay);
            if let Some(s) = &settings {
                let _ = s.set_string("subfolder-template", tmpl.as_id());
            }
            (cbs.on_default_template_changed)(tmpl);
        });
    }

    // Group RAW+JPEG toggle
    {
        let cbs = Rc::clone(&callbacks);
        let settings = settings.clone();
        group_raw_row.connect_active_notify(move |row| {
            let active = row.is_active();
            if let Some(s) = &settings {
                let _ = s.set_boolean("group-raw-jpeg", active);
            }
            (cbs.on_group_raw_changed)(active);
        });
    }

    // Disk cache limit
    {
        let cbs = Rc::clone(&callbacks);
        let settings = settings.clone();
        cache_limit_row.connect_selected_notify(move |row| {
            let mb = CACHE_LIMIT_OPTIONS_MB
                .get(row.selected() as usize)
                .copied()
                .unwrap_or(256);
            if let Some(s) = &settings {
                let _ = s.set_uint("thumbnail-cache-limit-mb", mb);
            }
            (cbs.on_cache_limit_changed)(mb as u64 * 1024 * 1024);
        });
    }

    // Clear cache button
    {
        let cbs = Rc::clone(&callbacks);
        let usage = cache_usage_row.clone();
        let toasts = toast_overlay.clone();
        clear_cache_btn.connect_clicked(move |_| match (cbs.on_clear_cache)() {
            Ok(()) => {
                usage.set_subtitle("0 B used across 0 thumbnail(s)");
                toasts.add_toast(adw::Toast::new("Thumbnail cache cleared"));
            }
            Err(err) => {
                toasts.add_toast(adw::Toast::new(&format!("Failed to clear cache: {err}")));
            }
        });
    }

    dialog.present(Some(parent));
}
