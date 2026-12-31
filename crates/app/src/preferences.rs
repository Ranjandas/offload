use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use offload_core::{APP_ID, CameraPreset, SubfolderTemplate};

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

/// Load persisted per-camera presets from GSettings (`a(sss)`).
pub fn load_camera_presets() -> Vec<CameraPreset> {
    let Some(settings) = load_settings() else {
        return Vec::new();
    };
    if !settings
        .settings_schema()
        .is_some_and(|schema| schema.has_key("camera-presets"))
    {
        return Vec::new();
    }
    let raw: Vec<(String, String, String)> = settings.get("camera-presets");
    raw.into_iter()
        .map(|(name, pattern, dest)| CameraPreset::new(name, pattern, PathBuf::from(dest)))
        .filter(CameraPreset::is_valid)
        .collect()
}

/// Persist per-camera presets to GSettings (`a(sss)`).
pub fn save_camera_presets(settings: &gio::Settings, presets: &[CameraPreset]) {
    if !settings
        .settings_schema()
        .is_some_and(|schema| schema.has_key("camera-presets"))
    {
        return;
    }
    let encoded: Vec<(String, String, String)> = presets
        .iter()
        .map(|p| {
            (
                p.name.clone(),
                p.pattern.clone(),
                p.destination.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let _ = settings.set_value("camera-presets", &encoded.to_variant());
}

/// Load the configured default import folder, if non-empty.
pub fn load_default_import_folder() -> Option<PathBuf> {
    let settings = load_settings()?;
    let raw = settings.string("default-import-folder");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

pub struct PreferencesState {
    pub default_folder: PathBuf,
    pub current_template: SubfolderTemplate,
    pub group_raw_jpeg: bool,
    pub presets: Vec<CameraPreset>,
    pub cache_stats: offload_core::CacheStats,
}

pub struct PreferencesCallbacks {
    pub on_group_raw_changed: Box<dyn Fn(bool)>,
    pub on_clear_cache: Box<dyn Fn() -> offload_core::Result<()>>,
    pub on_cache_limit_changed: Box<dyn Fn(u64)>,
    pub on_default_folder_changed: Box<dyn Fn(PathBuf)>,
    pub on_default_template_changed: Box<dyn Fn(SubfolderTemplate)>,
    pub on_presets_changed: Box<dyn Fn(Vec<CameraPreset>)>,
}

pub fn present_preferences(
    parent: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    initial: PreferencesState,
    callbacks: PreferencesCallbacks,
) {
    let PreferencesState {
        default_folder,
        current_template,
        group_raw_jpeg,
        presets,
        cache_stats,
    } = initial;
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
    let presets_group: adw::PreferencesGroup = builder
        .object("presets_group")
        .expect("presets_group missing");
    let add_preset_btn: gtk::Button = builder
        .object("add_preset_btn")
        .expect("add_preset_btn missing");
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
    let presets_state = Rc::new(RefCell::new(presets));
    let preset_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));

    default_folder_btn.set_label(&format_short_path(&default_folder));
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

    // Initial preset list render
    rebuild_preset_rows(
        &dialog,
        &presets_group,
        &preset_rows,
        &presets_state,
        &settings,
        &callbacks,
    );

    // Add preset button
    {
        let dlg = dialog.clone();
        let group = presets_group.clone();
        let rows = Rc::clone(&preset_rows);
        let state = Rc::clone(&presets_state);
        let settings = settings.clone();
        let cbs = Rc::clone(&callbacks);
        add_preset_btn.connect_clicked(move |_| {
            let group = group.clone();
            let rows = Rc::clone(&rows);
            let state = Rc::clone(&state);
            let settings = settings.clone();
            let cbs = Rc::clone(&cbs);
            let dlg_for_rebuild = dlg.clone();
            present_preset_editor(&dlg, None, move |new_preset| {
                {
                    let mut list = state.borrow_mut();
                    list.push(new_preset);
                    if let Some(s) = &settings {
                        save_camera_presets(s, &list);
                    }
                    (cbs.on_presets_changed)(list.clone());
                }
                rebuild_preset_rows(&dlg_for_rebuild, &group, &rows, &state, &settings, &cbs);
            });
        });
    }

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

fn rebuild_preset_rows(
    dialog: &adw::PreferencesDialog,
    group: &adw::PreferencesGroup,
    rows: &Rc<RefCell<Vec<gtk::Widget>>>,
    presets_state: &Rc<RefCell<Vec<CameraPreset>>>,
    settings: &Option<gio::Settings>,
    callbacks: &Rc<PreferencesCallbacks>,
) {
    for widget in rows.borrow_mut().drain(..) {
        group.remove(&widget);
    }

    let snapshot = presets_state.borrow().clone();
    if snapshot.is_empty() {
        let empty_row = adw::ActionRow::builder()
            .title("No presets configured")
            .subtitle("Use + to auto-route matching cameras or SD cards to a folder")
            .build();
        group.add(&empty_row);
        rows.borrow_mut().push(empty_row.upcast());
        return;
    }

    for (idx, preset) in snapshot.into_iter().enumerate() {
        let dest_short = format_short_path(&preset.destination);
        let subtitle = format!("Matches \"{}\" → {}", preset.pattern, dest_short);

        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&preset.name))
            .subtitle(glib::markup_escape_text(&subtitle))
            .build();

        let actions = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .valign(gtk::Align::Center)
            .build();

        let edit_btn = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Edit Preset")
            .css_classes(["flat", "circular"])
            .build();
        edit_btn.update_property(&[gtk::accessible::Property::Label(&format!(
            "Edit {}",
            preset.name
        ))]);

        let delete_btn = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Remove Preset")
            .css_classes(["flat", "circular"])
            .build();
        delete_btn.update_property(&[gtk::accessible::Property::Label(&format!(
            "Remove {}",
            preset.name
        ))]);

        actions.append(&edit_btn);
        actions.append(&delete_btn);
        row.add_suffix(&actions);

        // Edit handler
        {
            let dlg = dialog.clone();
            let group = group.clone();
            let rows = Rc::clone(rows);
            let state = Rc::clone(presets_state);
            let settings = settings.clone();
            let cbs = Rc::clone(callbacks);
            let existing = preset.clone();
            edit_btn.connect_clicked(move |_| {
                let group = group.clone();
                let rows = Rc::clone(&rows);
                let state = Rc::clone(&state);
                let settings = settings.clone();
                let cbs = Rc::clone(&cbs);
                let dlg_for_rebuild = dlg.clone();
                present_preset_editor(&dlg, Some(&existing), move |updated| {
                    {
                        let mut list = state.borrow_mut();
                        if idx < list.len() {
                            list[idx] = updated;
                        }
                        if let Some(s) = &settings {
                            save_camera_presets(s, &list);
                        }
                        (cbs.on_presets_changed)(list.clone());
                    }
                    rebuild_preset_rows(&dlg_for_rebuild, &group, &rows, &state, &settings, &cbs);
                });
            });
        }

        // Delete handler
        {
            let dlg = dialog.clone();
            let group = group.clone();
            let rows = Rc::clone(rows);
            let state = Rc::clone(presets_state);
            let settings = settings.clone();
            let cbs = Rc::clone(callbacks);
            delete_btn.connect_clicked(move |_| {
                {
                    let mut list = state.borrow_mut();
                    if idx < list.len() {
                        list.remove(idx);
                    }
                    if let Some(s) = &settings {
                        save_camera_presets(s, &list);
                    }
                    (cbs.on_presets_changed)(list.clone());
                }
                rebuild_preset_rows(&dlg, &group, &rows, &state, &settings, &cbs);
            });
        }

        group.add(&row);
        rows.borrow_mut().push(row.upcast());
    }
}

fn present_preset_editor<F>(
    parent: &adw::PreferencesDialog,
    existing: Option<&CameraPreset>,
    on_save: F,
) where
    F: Fn(CameraPreset) + 'static,
{
    let is_edit = existing.is_some();
    let editor = adw::Dialog::builder()
        .title(if is_edit {
            "Edit Camera Preset"
        } else {
            "Add Camera Preset"
        })
        .content_width(420)
        .build();

    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    let cancel_btn = gtk::Button::builder().label("Cancel").build();
    let save_btn = gtk::Button::builder()
        .label(if is_edit { "Save" } else { "Add" })
        .sensitive(false)
        .css_classes(["suggested-action"])
        .build();
    header.pack_start(&cancel_btn);
    header.pack_end(&save_btn);

    let name_row = adw::EntryRow::builder()
        .title("Preset Name")
        .text(existing.map(|p| p.name.as_str()).unwrap_or(""))
        .build();

    let pattern_row = adw::EntryRow::builder()
        .title("Match Pattern (comma-separated)")
        .text(existing.map(|p| p.pattern.as_str()).unwrap_or(""))
        .build();

    let selected_dest: Rc<RefCell<Option<PathBuf>>> =
        Rc::new(RefCell::new(existing.map(|p| p.destination.clone())));

    let dest_btn = gtk::Button::builder()
        .label(
            existing
                .map(|p| format_short_path(&p.destination))
                .unwrap_or_else(|| "Choose Folder…".to_string()),
        )
        .valign(gtk::Align::Center)
        .build();

    let dest_row = adw::ActionRow::builder()
        .title("Destination Folder")
        .subtitle("Where matching imports are saved")
        .build();
    dest_row.add_suffix(&dest_btn);
    dest_row.set_activatable_widget(Some(&dest_btn));

    let group = adw::PreferencesGroup::builder()
        .description("Matches case-insensitively against a camera's USB model name or SD card volume label. Examples: \"Nikon Zf, NIKON_ZF\" or \"EOS R5, EOS_DIGITAL\".")
        .build();
    group.add(&name_row);
    group.add(&pattern_row);
    group.add(&dest_row);

    let page = adw::PreferencesPage::new();
    page.add(&group);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));
    editor.set_child(Some(&toolbar));

    let update_save_sensitive = {
        let name_row = name_row.clone();
        let pattern_row = pattern_row.clone();
        let selected_dest = Rc::clone(&selected_dest);
        let save_btn = save_btn.clone();
        Rc::new(move || {
            let candidate = CameraPreset::new(
                name_row.text().to_string(),
                pattern_row.text().to_string(),
                selected_dest.borrow().clone().unwrap_or_default(),
            );
            save_btn.set_sensitive(candidate.is_valid());
        })
    };
    update_save_sensitive();

    {
        let update = Rc::clone(&update_save_sensitive);
        name_row.connect_changed(move |_| update());
    }
    {
        let update = Rc::clone(&update_save_sensitive);
        pattern_row.connect_changed(move |_| update());
    }
    {
        let dlg = editor.clone();
        let btn = dest_btn.clone();
        let dest = Rc::clone(&selected_dest);
        let update = Rc::clone(&update_save_sensitive);
        dest_btn.connect_clicked(move |_| {
            let chooser = gtk::FileDialog::builder()
                .title("Select Preset Destination Folder")
                .modal(true)
                .build();
            let btn = btn.clone();
            let dest = Rc::clone(&dest);
            let update = Rc::clone(&update);
            let root_win = dlg.root().and_then(|r| r.downcast::<gtk::Window>().ok());
            chooser.select_folder(root_win.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    btn.set_label(&format_short_path(&path));
                    *dest.borrow_mut() = Some(path);
                    update();
                }
            });
        });
    }

    {
        let dlg = editor.clone();
        cancel_btn.connect_clicked(move |_| {
            dlg.close();
        });
    }

    {
        let dlg = editor.clone();
        let name_row = name_row.clone();
        let pattern_row = pattern_row.clone();
        let selected_dest = Rc::clone(&selected_dest);
        save_btn.connect_clicked(move |_| {
            let Some(dest) = selected_dest.borrow().clone() else {
                return;
            };
            let preset = CameraPreset::new(
                name_row.text().to_string(),
                pattern_row.text().to_string(),
                dest,
            );
            if preset.is_valid() {
                on_save(preset);
                dlg.close();
            }
        });
    }

    editor.present(Some(parent));
}
