use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use offload_core::{APP_ID, CameraPreset, SubfolderTemplate};

use crate::import_bar::{count_label, format_short_path, template_model};
use crate::sidebar::format_bytes;

const CACHE_LIMIT_OPTIONS_MB: [u32; 4] = [128, 256, 512, 1024];
const NOTHING_STORED: &str = "Nothing stored";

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

/// Load the configured default subfolder template.
pub fn load_default_template() -> SubfolderTemplate {
    load_settings()
        .map(|s| SubfolderTemplate::from_id(&s.string("subfolder-template")))
        .unwrap_or_default()
}

/// Load the configured thumbnail storage limit in bytes.
pub fn load_cache_limit_bytes() -> Option<u64> {
    let mb = load_settings()?.uint("thumbnail-cache-limit-mb");
    Some(u64::from(mb) * 1024 * 1024)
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
    let default_folder_row: adw::ActionRow = builder
        .object("default_folder_row")
        .expect("default_folder_row missing");
    let default_folder_label: gtk::Label = builder
        .object("default_folder_label")
        .expect("default_folder_label missing");
    let default_template_row: adw::ComboRow = builder
        .object("default_template_row")
        .expect("default_template_row missing");
    let presets_group: adw::PreferencesGroup = builder
        .object("presets_group")
        .expect("presets_group missing");
    let add_preset_row: adw::ButtonRow = builder
        .object("add_preset_row")
        .expect("add_preset_row missing");
    let group_raw_row: adw::SwitchRow = builder
        .object("group_raw_row")
        .expect("group_raw_row missing");
    let cache_limit_row: adw::ComboRow = builder
        .object("cache_limit_row")
        .expect("cache_limit_row missing");
    let clear_cache_row: adw::ButtonRow = builder
        .object("clear_cache_row")
        .expect("clear_cache_row missing");

    let settings = load_settings();
    let callbacks = Rc::new(callbacks);
    let presets_state = Rc::new(RefCell::new(presets));
    let preset_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));

    default_folder_label.set_label(&format_short_path(&default_folder));
    default_template_row.set_model(Some(&template_model()));
    default_template_row.set_selected(current_template.index());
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

    if cache_stats.item_count == 0 {
        cache_limit_row.set_subtitle(NOTHING_STORED);
    } else {
        cache_limit_row.set_subtitle(&format!(
            "{} used by {}",
            format_bytes(cache_stats.bytes_used),
            count_label(cache_stats.item_count, "thumbnail", "thumbnails")
        ));
    }
    clear_cache_row.set_sensitive(cache_stats.item_count > 0);

    // Initial preset list render
    rebuild_preset_rows(
        &dialog,
        &presets_group,
        &add_preset_row,
        &preset_rows,
        &presets_state,
        &settings,
        &callbacks,
    );

    // Add preset button
    {
        let dlg = dialog.clone();
        let group = presets_group.clone();
        let add_row = add_preset_row.clone();
        let rows = Rc::clone(&preset_rows);
        let state = Rc::clone(&presets_state);
        let settings = settings.clone();
        let cbs = Rc::clone(&callbacks);
        add_preset_row.connect_activated(move |_| {
            let group = group.clone();
            let add_row = add_row.clone();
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
                rebuild_preset_rows(
                    &dlg_for_rebuild,
                    &group,
                    &add_row,
                    &rows,
                    &state,
                    &settings,
                    &cbs,
                );
            });
        });
    }

    // Default import folder picker
    {
        let win = parent.clone();
        let label = default_folder_label.clone();
        let cbs = Rc::clone(&callbacks);
        let settings = settings.clone();
        default_folder_row.connect_activated(move |_| {
            let chooser = gtk::FileDialog::builder()
                .title("Choose Default Folder")
                .modal(true)
                .build();
            let label = label.clone();
            let cbs = Rc::clone(&cbs);
            let settings = settings.clone();
            chooser.select_folder(Some(&win), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    label.set_label(&format_short_path(&path));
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
        let usage = cache_limit_row.clone();
        let dlg = dialog.clone();
        clear_cache_row.connect_activated(move |row| match (cbs.on_clear_cache)() {
            Ok(()) => {
                usage.set_subtitle(NOTHING_STORED);
                row.set_sensitive(false);
                dlg.add_toast(adw::Toast::new("Thumbnails cleared"));
            }
            Err(err) => {
                tracing::warn!("Clearing thumbnails failed: {err}");
                dlg.add_toast(adw::Toast::new("Could not clear thumbnails"));
            }
        });
    }

    dialog.present(Some(parent));
}

fn rebuild_preset_rows(
    dialog: &adw::PreferencesDialog,
    group: &adw::PreferencesGroup,
    add_row: &adw::ButtonRow,
    rows: &Rc<RefCell<Vec<gtk::Widget>>>,
    presets_state: &Rc<RefCell<Vec<CameraPreset>>>,
    settings: &Option<gio::Settings>,
    callbacks: &Rc<PreferencesCallbacks>,
) {
    for widget in rows.borrow_mut().drain(..) {
        group.remove(&widget);
    }

    // Keep the add button as the last row.
    group.remove(add_row);

    let snapshot = presets_state.borrow().clone();
    for (idx, preset) in snapshot.into_iter().enumerate() {
        let subtitle = format_short_path(&preset.destination);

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
            .tooltip_text("Edit")
            .css_classes(["flat", "circular"])
            .build();
        edit_btn.update_property(&[gtk::accessible::Property::Label(&format!(
            "Edit {}",
            preset.name
        ))]);

        let delete_btn = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Remove")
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
            let add_row = add_row.clone();
            let rows = Rc::clone(rows);
            let state = Rc::clone(presets_state);
            let settings = settings.clone();
            let cbs = Rc::clone(callbacks);
            let existing = preset.clone();
            edit_btn.connect_clicked(move |_| {
                let group = group.clone();
                let add_row = add_row.clone();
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
                    rebuild_preset_rows(
                        &dlg_for_rebuild,
                        &group,
                        &add_row,
                        &rows,
                        &state,
                        &settings,
                        &cbs,
                    );
                });
            });
        }

        // Delete handler
        {
            let dlg = dialog.clone();
            let group = group.clone();
            let add_row = add_row.clone();
            let rows = Rc::clone(rows);
            let state = Rc::clone(presets_state);
            let settings = settings.clone();
            let cbs = Rc::clone(callbacks);
            delete_btn.connect_clicked(move |_| {
                let removed = {
                    let mut list = state.borrow_mut();
                    if idx >= list.len() {
                        return;
                    }
                    let removed = list.remove(idx);
                    if let Some(s) = &settings {
                        save_camera_presets(s, &list);
                    }
                    (cbs.on_presets_changed)(list.clone());
                    removed
                };

                let toast = adw::Toast::builder()
                    .title(glib::markup_escape_text(&format!(
                        "{} removed",
                        removed.name
                    )))
                    .button_label("_Undo")
                    .build();
                {
                    let dlg = dlg.clone();
                    let group = group.clone();
                    let add_row = add_row.clone();
                    let rows = Rc::clone(&rows);
                    let state = Rc::clone(&state);
                    let settings = settings.clone();
                    let cbs = Rc::clone(&cbs);
                    toast.connect_button_clicked(move |_| {
                        {
                            let mut list = state.borrow_mut();
                            let at = idx.min(list.len());
                            list.insert(at, removed.clone());
                            if let Some(s) = &settings {
                                save_camera_presets(s, &list);
                            }
                            (cbs.on_presets_changed)(list.clone());
                        }
                        rebuild_preset_rows(&dlg, &group, &add_row, &rows, &state, &settings, &cbs);
                    });
                }
                dlg.add_toast(toast);
                rebuild_preset_rows(&dlg, &group, &add_row, &rows, &state, &settings, &cbs);
            });
        }

        group.add(&row);
        rows.borrow_mut().push(row.upcast());
    }

    group.add(add_row);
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
        .title(if is_edit { "Edit Camera" } else { "Add Camera" })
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
        .title("Name")
        .text(existing.map(|p| p.name.as_str()).unwrap_or(""))
        .build();

    let pattern_row = adw::EntryRow::builder()
        .title("Camera or Card Names")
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

    let dest_row = adw::ActionRow::builder().title("Import Folder").build();
    dest_row.add_suffix(&dest_btn);
    dest_row.set_activatable_widget(Some(&dest_btn));

    let group = adw::PreferencesGroup::builder()
        .description("Used when the connected camera or memory card has one of these names. Separate names with commas, such as “Nikon Zf, NIKON_ZF”.")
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
                .title("Choose Import Folder")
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
