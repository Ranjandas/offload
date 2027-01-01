use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::gio;
use offload_core::{
    CameraPreset, DuplicateMode, ImportOptions, ImportProgress, SubfolderTemplate,
    preview_destination_path,
};

use crate::media_grid::SelectionCounts;

pub struct ImportBarCallbacks {
    pub on_import_requested: Box<dyn Fn(ImportOptions)>,
    pub on_cancel_requested: Box<dyn Fn()>,
    pub on_destination_changed: Box<dyn Fn(PathBuf, SubfolderTemplate)>,
}

pub struct ImportBar {
    pub root: gtk::ActionBar,
    stack: gtk::Stack,
    dest_label: gtk::Label,
    dest_popover: gtk::Popover,
    presets_box: gtk::Box,
    options_dialog: adw::Dialog,
    folders_group: adw::PreferencesGroup,
    template_row: adw::ComboRow,
    delete_row: adw::SwitchRow,
    delete_notice: gtk::Box,
    delete_notice_label: gtk::Label,
    options_btn: gtk::Button,
    import_btn: gtk::Button,
    progress_label: gtk::Label,
    time_left_label: gtk::Label,
    progress_bar: gtk::ProgressBar,
    dest_root: RefCell<PathBuf>,
    template: Cell<SubfolderTemplate>,
    duplicate_mode: Cell<DuplicateMode>,
    delete_after: Cell<bool>,
    last_counts: Cell<SelectionCounts>,
    device_name: RefCell<String>,
    callbacks: Rc<ImportBarCallbacks>,
}

impl ImportBar {
    pub fn new(
        parent_window: &adw::ApplicationWindow,
        default_dest: PathBuf,
        callbacks: ImportBarCallbacks,
    ) -> Rc<Self> {
        let callbacks = Rc::new(callbacks);
        let root = gtk::ActionBar::new();
        root.set_visible(false);

        let stack = gtk::Stack::builder()
            .hexpand(true)
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();

        // --- Controls page ---
        let controls = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .margin_top(4)
            .margin_bottom(4)
            .build();

        // Destination button + presets popover
        let dest_btn_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        let dest_label = gtk::Label::builder()
            .label(format_short_path(&default_dest))
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .max_width_chars(28)
            .build();
        dest_btn_box.append(&dest_label);
        dest_btn_box.append(&gtk::Image::from_icon_name("pan-down-symbolic"));

        let dest_popover = gtk::Popover::new();
        let dest_pop_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .width_request(250)
            .build();

        let presets_header = gtk::Label::builder()
            .label("Import To")
            .xalign(0.0)
            .margin_start(8)
            .margin_bottom(2)
            .css_classes(["caption", "dim-label"])
            .build();
        dest_pop_box.append(&presets_header);

        let presets_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        dest_pop_box.append(&presets_box);

        dest_pop_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let choose_folder_btn = gtk::Button::builder()
            .label("Choose Folder…")
            .css_classes(["flat"])
            .build();
        if let Some(child) = choose_folder_btn
            .child()
            .and_then(|c| c.downcast::<gtk::Label>().ok())
        {
            child.set_xalign(0.0);
        }
        dest_pop_box.append(&choose_folder_btn);
        dest_popover.set_child(Some(&dest_pop_box));

        let dest_btn = gtk::MenuButton::builder()
            .child(&dest_btn_box)
            .popover(&dest_popover)
            .tooltip_text("Choose the import folder")
            .build();
        controls.append(&dest_btn);

        let options_btn = gtk::Button::with_mnemonic("Import _Options…");
        controls.append(&options_btn);

        controls.append(&gtk::Box::builder().hexpand(true).build());

        let delete_notice = gtk::Box::builder()
            .spacing(6)
            .margin_end(6)
            .visible(false)
            .css_classes(["error"])
            .build();
        delete_notice.append(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        delete_notice.set_tooltip_text(Some("Originals will be deleted"));
        let delete_notice_label = gtk::Label::builder()
            .label("Originals will be deleted")
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        delete_notice.append(&delete_notice_label);
        controls.append(&delete_notice);

        // Options dialog, kept for the lifetime of the bar so choices persist.
        let builder =
            gtk::Builder::from_resource("/io/github/ranjandas/Offload/ui/import_options.ui");
        let options_dialog: adw::Dialog = builder
            .object("import_options_dialog")
            .expect("import_options_dialog missing");
        let folders_group: adw::PreferencesGroup = builder
            .object("folders_group")
            .expect("folders_group missing");
        let template_row: adw::ComboRow = builder
            .object("template_row")
            .expect("template_row missing");
        let duplicate_row: adw::ComboRow = builder
            .object("duplicate_row")
            .expect("duplicate_row missing");
        let delete_row: adw::SwitchRow = builder.object("delete_row").expect("delete_row missing");
        template_row.set_model(Some(&template_model()));
        template_row.set_selected(SubfolderTemplate::default().index());

        let import_btn = gtk::Button::builder()
            .label("Import All")
            .sensitive(false)
            .css_classes(["suggested-action"])
            .build();
        controls.append(&import_btn);

        // --- Progress page ---
        let progress_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .hexpand(true)
            .margin_top(4)
            .margin_bottom(4)
            .build();

        let progress_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .build();

        let progress_top = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        let progress_label = gtk::Label::builder()
            .label("Preparing import…")
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption-heading"])
            .build();
        let time_left_label = gtk::Label::builder()
            .xalign(1.0)
            .css_classes(["caption", "dim-label"])
            .build();
        progress_top.append(&progress_label);
        progress_top.append(&time_left_label);

        let progress_bar = gtk::ProgressBar::builder().hexpand(true).build();
        progress_col.append(&progress_top);
        progress_col.append(&progress_bar);

        let cancel_btn = gtk::Button::builder()
            .label("Cancel")
            .valign(gtk::Align::Center)
            .build();

        progress_box.append(&progress_col);
        progress_box.append(&cancel_btn);

        stack.add_named(&controls, Some("controls"));
        stack.add_named(&progress_box, Some("progress"));
        stack.set_visible_child_name("controls");

        root.set_center_widget(Some(&stack));
        stack.set_hexpand(true);

        let bar = Rc::new(Self {
            root,
            stack,
            dest_label,
            dest_popover: dest_popover.clone(),
            presets_box,
            options_dialog,
            folders_group,
            template_row,
            delete_row,
            delete_notice,
            delete_notice_label,
            options_btn: options_btn.clone(),
            import_btn,
            progress_label,
            time_left_label,
            progress_bar,
            dest_root: RefCell::new(default_dest.clone()),
            template: Cell::new(SubfolderTemplate::YearMonthDay),
            duplicate_mode: Cell::new(DuplicateMode::Skip),
            delete_after: Cell::new(false),
            last_counts: Cell::new(SelectionCounts::default()),
            device_name: RefCell::new(String::from("Camera")),
            callbacks,
        });

        bar.set_presets(&[], &default_dest);
        bar.update_preview();

        // Custom folder chooser
        {
            let this = Rc::clone(&bar);
            let win = parent_window.clone();
            let pop = dest_popover.clone();
            choose_folder_btn.connect_clicked(move |_| {
                pop.popdown();
                let dialog = gtk::FileDialog::builder()
                    .title("Choose Import Destination")
                    .modal(true)
                    .build();
                let this2 = Rc::clone(&this);
                dialog.select_folder(Some(&win), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res
                        && let Some(path) = file.path()
                    {
                        this2.set_destination(path);
                    }
                });
            });
        }

        // Options dialog
        {
            let this = Rc::clone(&bar);
            let win = parent_window.clone();
            options_btn.connect_clicked(move |_| {
                this.options_dialog.present(Some(&win));
            });
        }

        // Subfolder template
        {
            let this = Rc::clone(&bar);
            bar.template_row.connect_selected_notify(move |row| {
                let idx = row.selected() as usize;
                let tmpl = SubfolderTemplate::ALL
                    .get(idx)
                    .copied()
                    .unwrap_or(SubfolderTemplate::YearMonthDay);
                this.template.set(tmpl);
                this.update_preview();
                let dest = this.dest_root.borrow().clone();
                (this.callbacks.on_destination_changed)(dest, tmpl);
            });
        }

        // Duplicate mode dropdown
        {
            let this = Rc::clone(&bar);
            duplicate_row.connect_selected_notify(move |row| {
                let mode = if row.selected() == 1 {
                    DuplicateMode::Rename
                } else {
                    DuplicateMode::Skip
                };
                this.duplicate_mode.set(mode);
                this.apply_counts();
            });
        }

        // Delete-after-import switch
        {
            let this = Rc::clone(&bar);
            bar.delete_row.connect_active_notify(move |row| {
                this.delete_after.set(row.is_active());
                this.delete_notice.set_visible(row.is_active());
            });
        }

        // Import button
        {
            let this = Rc::clone(&bar);
            bar.import_btn.connect_clicked(move |_| {
                let opts = this.current_options();
                (this.callbacks.on_import_requested)(opts);
            });
        }

        // Cancel button
        {
            let this = Rc::clone(&bar);
            cancel_btn.connect_clicked(move |_| {
                (this.callbacks.on_cancel_requested)();
            });
        }

        bar
    }

    /// Shorten labels so the bar fits a narrow window.
    pub fn set_compact(&self, compact: bool) {
        self.options_btn.set_label(if compact {
            "_Options…"
        } else {
            "Import _Options…"
        });
        self.delete_notice_label.set_visible(!compact);
        self.dest_label
            .set_max_width_chars(if compact { 10 } else { 28 });
    }

    pub fn set_device_name(&self, name: &str) {
        *self.device_name.borrow_mut() = name.to_string();
        // Safety invariant: always reset delete-after-import to OFF on device switch.
        self.reset_delete_after_import();
        self.update_preview();
    }

    pub fn reset_delete_after_import(&self) {
        self.delete_after.set(false);
        self.delete_row.set_active(false);
        self.delete_notice.set_visible(false);
    }

    pub fn set_presets(self: &Rc<Self>, presets: &[CameraPreset], default_dest: &std::path::Path) {
        while let Some(child) = self.presets_box.first_child() {
            self.presets_box.remove(&child);
        }

        for preset in presets {
            self.append_preset_button(
                &format_short_path(&preset.destination),
                &preset.name,
                preset.destination.clone(),
            );
        }

        self.append_preset_button(
            &format_short_path(default_dest),
            "Default",
            default_dest.to_path_buf(),
        );
    }

    fn append_preset_button(self: &Rc<Self>, path_label: &str, name_label: &str, path: PathBuf) {
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        let path_w = gtk::Label::builder()
            .label(path_label)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        let name_w = gtk::Label::builder()
            .label(name_label)
            .xalign(1.0)
            .valign(gtk::Align::Center)
            .css_classes(["caption", "dim-label"])
            .build();
        row.append(&path_w);
        row.append(&name_w);

        let btn = gtk::Button::builder()
            .child(&row)
            .halign(gtk::Align::Fill)
            .css_classes(["flat"])
            .build();

        let this = Rc::clone(self);
        let pop = self.dest_popover.clone();
        btn.connect_clicked(move |_| {
            this.set_destination(path.clone());
            pop.popdown();
        });
        self.presets_box.append(&btn);
    }

    pub fn set_destination(&self, path: PathBuf) {
        self.dest_label.set_label(&format_short_path(&path));
        *self.dest_root.borrow_mut() = path.clone();
        self.update_preview();
        (self.callbacks.on_destination_changed)(path, self.template.get());
    }

    pub fn set_template(&self, template: SubfolderTemplate) {
        self.template_row.set_selected(template.index());
    }

    pub fn current_options(&self) -> ImportOptions {
        ImportOptions {
            dest_root: self.dest_root.borrow().clone(),
            template: self.template.get(),
            duplicate_mode: self.duplicate_mode.get(),
            delete_after_import: self.delete_after.get(),
        }
    }

    pub fn update_counts(&self, counts: SelectionCounts) {
        self.last_counts.set(counts);
        self.apply_counts();
    }

    fn apply_counts(&self) {
        let (label, sensitive) =
            import_action_state(self.last_counts.get(), self.duplicate_mode.get());
        self.import_btn.set_label(&label);
        self.import_btn.set_sensitive(sensitive);
    }

    pub fn set_importing(&self, importing: bool) {
        self.stack
            .set_visible_child_name(if importing { "progress" } else { "controls" });
        if importing {
            self.progress_bar.set_fraction(0.0);
            self.progress_label.set_label("Preparing import…");
            self.time_left_label.set_label("");
        }
    }

    pub fn update_progress(&self, progress: &ImportProgress) {
        self.progress_bar
            .set_fraction(progress.fraction.clamp(0.0, 1.0));
        self.progress_label.set_label(&format!(
            "{} of {} done",
            progress.completed_items,
            count_label(progress.total_items, "item", "items")
        ));
        self.time_left_label
            .set_label(&progress.time_left.map(time_left_label).unwrap_or_default());
    }

    fn update_preview(&self) {
        let dest = self.dest_root.borrow();
        let tmpl = self.template.get();
        let dev_name = self.device_name.borrow();
        let sample = preview_destination_path(
            &dest,
            tmpl,
            Some("2026:12:31 07:14:22"),
            None,
            None,
            &dev_name,
            "DSC_0404.NEF",
        );
        let example = format!("Example: {}", format_short_path(&sample));
        // Group descriptions are parsed as markup.
        self.folders_group
            .set_description(Some(&gtk::glib::markup_escape_text(&example)));
    }
}

/// Describe an estimated time left, rounded so that it does not jump around.
fn time_left_label(left: Duration) -> String {
    let minutes = (left.as_secs() + 30) / 60;
    match minutes {
        0 => "Less than a minute left".to_string(),
        1..60 => format!(
            "About {} left",
            count_label(minutes as usize, "minute", "minutes")
        ),
        _ => format!(
            "About {} left",
            count_label(((minutes + 30) / 60) as usize, "hour", "hours")
        ),
    }
}

/// Names of the subfolder templates, in `SubfolderTemplate::ALL` order.
pub fn template_model() -> gtk::StringList {
    let labels: Vec<&str> = SubfolderTemplate::ALL.iter().map(|t| t.label()).collect();
    gtk::StringList::new(&labels)
}

/// Shorten a path for display. Paths inside the home folder are shown relative to it.
pub fn format_short_path(path: &std::path::Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(rel) = path.strip_prefix(&home)
    {
        if rel.as_os_str().is_empty() {
            return "Home".to_string();
        }
        return rel.to_string_lossy().into_owned();
    }
    path.to_string_lossy().into_owned()
}

/// Show the mandatory confirmation dialog before running a delete-after-import job.
pub fn confirm_delete_after_import<F>(
    parent: &adw::ApplicationWindow,
    item_count: usize,
    device_name: &str,
    dest_path: &std::path::Path,
    on_confirm: F,
) where
    F: Fn() + 'static,
{
    let dest_display = format_short_path(dest_path);
    let body = format!(
        "{} will be copied to {dest_display} and checked. The originals will then be permanently deleted from {device_name}.",
        count_label(item_count, "item", "items")
    );
    let dialog = adw::AlertDialog::builder()
        .heading("Delete Originals After Import?")
        .body(body)
        .default_response("cancel")
        .close_response("cancel")
        .build();

    dialog.add_response("cancel", "Cancel");
    dialog.add_response("confirm", "Import and Delete");
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);

    dialog.connect_response(None, move |_, response| {
        if response == "confirm" {
            on_confirm();
        }
    });
    dialog.present(Some(parent));
}

/// Helper to collect failed IDs from an `ImportReport`.
pub fn failed_id_set(report: &offload_core::ImportReport) -> HashSet<String> {
    report.failed.iter().map(|f| f.item_id.clone()).collect()
}

/// Format a count with the matching singular or plural noun, such as "1 item".
pub fn count_label(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn import_action_state(counts: SelectionCounts, duplicate_mode: DuplicateMode) -> (String, bool) {
    let (total, imported) = if counts.selected > 0 {
        (counts.selected, counts.selected_imported)
    } else {
        (counts.shown, counts.shown_imported)
    };
    let count = match duplicate_mode {
        DuplicateMode::Skip => total.saturating_sub(imported),
        DuplicateMode::Rename => total,
    };
    let label = if count == 0 || (counts.selected == 0 && count == counts.shown) {
        "Import All".to_string()
    } else {
        format!("Import {}", count_label(count, "Item", "Items"))
    };
    (label, count > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_selected_skips_already_imported_in_skip_mode() {
        let counts = SelectionCounts {
            selected: 1,
            selected_imported: 1,
            shown: 166,
            shown_imported: 166,
        };
        assert_eq!(
            import_action_state(counts, DuplicateMode::Skip),
            ("Import All".to_string(), false)
        );

        let all_selected = SelectionCounts {
            selected: 166,
            selected_imported: 166,
            shown: 166,
            shown_imported: 166,
        };
        assert_eq!(
            import_action_state(all_selected, DuplicateMode::Skip),
            ("Import All".to_string(), false)
        );

        let mixed = SelectionCounts {
            selected: 5,
            selected_imported: 3,
            shown: 10,
            shown_imported: 4,
        };
        assert_eq!(
            import_action_state(mixed, DuplicateMode::Skip),
            ("Import 2 Items".to_string(), true)
        );
    }

    #[test]
    fn import_selected_includes_already_imported_in_rename_mode() {
        let counts = SelectionCounts {
            selected: 3,
            selected_imported: 3,
            shown: 10,
            shown_imported: 5,
        };
        assert_eq!(
            import_action_state(counts, DuplicateMode::Rename),
            ("Import 3 Items".to_string(), true)
        );
    }

    #[test]
    fn time_left_is_rounded() {
        let label = |secs| time_left_label(Duration::from_secs(secs));
        assert_eq!(label(20), "Less than a minute left");
        assert_eq!(label(70), "About 1 minute left");
        assert_eq!(label(150), "About 3 minutes left");
        assert_eq!(label(59 * 60 + 40), "About 1 hour left");
        assert_eq!(label(7000), "About 2 hours left");
    }

    #[test]
    fn import_label_counts_only_new_items() {
        let counts = SelectionCounts {
            selected: 0,
            selected_imported: 0,
            shown: 10,
            shown_imported: 9,
        };
        assert_eq!(
            import_action_state(counts, DuplicateMode::Skip),
            ("Import 1 Item".to_string(), true)
        );
    }

    #[test]
    fn import_all_respects_duplicate_mode() {
        let counts = SelectionCounts {
            selected: 0,
            selected_imported: 0,
            shown: 10,
            shown_imported: 10,
        };
        assert_eq!(
            import_action_state(counts, DuplicateMode::Skip),
            ("Import All".to_string(), false)
        );
        assert_eq!(
            import_action_state(counts, DuplicateMode::Rename),
            ("Import All".to_string(), true)
        );
    }
}
