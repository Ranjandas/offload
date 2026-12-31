//! Dynamic file-type filtering and `RAW+JPEG` pair narrowing.
//!
//! File types offered in the UI are computed live from the scanned items on the
//! active device so users never see dead checkboxes for formats absent from a
//! card or camera.

use std::collections::{BTreeMap, BTreeSet};

use crate::device::{FileKind, MediaFile, MediaItem};

/// High-level media category shown in the `Filter` popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileCategory {
    Raw,
    Jpeg,
    Png,
    Heif,
    Video,
    Other,
}

impl FileCategory {
    pub const ORDER: &'static [FileCategory] = &[
        Self::Raw,
        Self::Jpeg,
        Self::Png,
        Self::Heif,
        Self::Video,
        Self::Other,
    ];

    pub fn from_extension(ext_lower: &str) -> Self {
        match ext_lower {
            "nef" | "nrw" | "raf" | "arw" | "srf" | "sr2" | "cr2" | "cr3" | "crw" | "dng"
            | "orf" | "rw2" | "pef" | "srw" | "3fr" | "fff" | "iiq" | "erf" | "mef" | "mos"
            | "x3f" => Self::Raw,
            "jpg" | "jpeg" => Self::Jpeg,
            "png" => Self::Png,
            "heic" | "heif" => Self::Heif,
            "mov" | "mp4" | "m4v" | "mts" | "m2ts" | "avi" | "mkv" | "insv" => Self::Video,
            _ => Self::Other,
        }
    }

    pub fn from_file(file: &MediaFile) -> Self {
        file.extension_lower()
            .as_deref()
            .map(Self::from_extension)
            .unwrap_or(Self::Other)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Raw => "RAW",
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Heif => "HEIF",
            Self::Video => "Video",
            Self::Other => "Other",
        }
    }
}

/// Summary of a file category present on the currently loaded device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategorySummary {
    pub category: FileCategory,
    pub count: usize,
    /// Uppercase extensions discovered for this category (e.g., `[".NEF"]`).
    pub extensions: Vec<String>,
}

/// Active set of selected file categories. An empty set means **All Types**.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileTypeFilter {
    selected: BTreeSet<FileCategory>,
}

impl FileTypeFilter {
    pub fn all() -> Self {
        Self::default()
    }

    pub fn only(category: FileCategory) -> Self {
        let mut selected = BTreeSet::new();
        selected.insert(category);
        Self { selected }
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn contains(&self, category: FileCategory) -> bool {
        self.selected.contains(&category)
    }

    pub fn matches(&self, category: FileCategory) -> bool {
        self.selected.is_empty() || self.selected.contains(&category)
    }

    pub fn set_enabled(&mut self, category: FileCategory, enabled: bool) {
        if enabled {
            self.selected.insert(category);
        } else {
            self.selected.remove(&category);
        }
    }

    pub fn clear(&mut self) {
        self.selected.clear();
    }

    /// Drop any selected categories not present on the newly loaded device.
    /// Returns `true` if any selection was removed.
    pub fn prune_to(&mut self, available: &[CategorySummary]) -> bool {
        let present: BTreeSet<FileCategory> = available.iter().map(|s| s.category).collect();
        let before = self.selected.len();
        self.selected.retain(|c| present.contains(c));
        self.selected.len() != before
    }

    /// Concise label for the `AdwHeaderBar` `Filter` menu button.
    pub fn button_label(&self, hide_imported: bool) -> String {
        let mut parts = Vec::new();
        match self.selected.len() {
            0 => {}
            1 => {
                if let Some(&only) = self.selected.iter().next() {
                    parts.push(only.label().to_string());
                }
            }
            n => parts.push(format!("{n} types")),
        }
        if hide_imported {
            parts.push("New".to_string());
        }
        if parts.is_empty() {
            "Filter".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

/// Compute available file categories and counts from a device's scanned items.
pub fn available_categories(items: &[MediaItem]) -> Vec<CategorySummary> {
    let mut counts: BTreeMap<FileCategory, usize> = BTreeMap::new();
    let mut exts: BTreeMap<FileCategory, BTreeSet<String>> = BTreeMap::new();

    let mut record = |file: &MediaFile| {
        let cat = FileCategory::from_file(file);
        *counts.entry(cat).or_insert(0) += 1;
        if let Some(ext) = file.extension_lower() {
            exts.entry(cat)
                .or_default()
                .insert(format!(".{}", ext.to_ascii_uppercase()));
        }
    };

    for item in items {
        record(&item.primary);
        if let Some(jpg) = &item.paired_jpeg {
            record(jpg);
        }
    }

    FileCategory::ORDER
        .iter()
        .filter_map(|&cat| {
            let count = counts.get(&cat).copied()?;
            let extensions = exts
                .remove(&cat)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default();
            Some(CategorySummary {
                category: cat,
                count,
                extensions,
            })
        })
        .collect()
}

/// Narrow a `MediaItem` to only the file(s) matching `filter`.
///
/// For `RAW+JPEG` pairs:
/// - Filtering to **RAW** keeps only the RAW file (+ matching sidecars).
/// - Filtering to **JPEG** keeps only the JPEG file (leaving RAW & sidecars untouched).
/// - Allowing both (or **All Types**) preserves the full pair intact.
///
/// Because narrowed items flow directly into `run_import`, delete-after-import
/// can never unlink a sibling excluded by the active filter.
pub fn narrow_item(item: &MediaItem, filter: &FileTypeFilter) -> Option<MediaItem> {
    if filter.is_empty() {
        return Some(item.clone());
    }

    if item.kind == FileKind::RawPlusJpeg
        && let Some(jpg) = &item.paired_jpeg
    {
        let keep_raw = filter.matches(FileCategory::from_file(&item.primary));
        let keep_jpg = filter.matches(FileCategory::from_file(jpg));

        return match (keep_raw, keep_jpg) {
            (true, true) => Some(item.clone()),
            (true, false) => Some(MediaItem {
                id: item.id.clone(),
                stem: item.stem.clone(),
                kind: FileKind::Raw,
                primary: item.primary.clone(),
                paired_jpeg: None,
                sidecars: item.sidecars.clone(),
                modified: item.modified,
            }),
            (false, true) => Some(MediaItem {
                id: jpg.id.clone(),
                stem: item.stem.clone(),
                kind: FileKind::Jpeg,
                primary: jpg.clone(),
                paired_jpeg: None,
                sidecars: Vec::new(),
                modified: jpg.modified.or(item.modified),
            }),
            (false, false) => None,
        };
    }

    let primary_cat = FileCategory::from_file(&item.primary);
    filter.matches(primary_cat).then(|| item.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> MediaFile {
        MediaFile {
            id: format!("id/{name}"),
            parent_dir: "DCIM".to_string(),
            name: name.to_string(),
            size,
            modified: None,
            path: None,
        }
    }

    #[test]
    fn computes_dynamic_categories_with_counts_and_extensions() {
        let items = vec![
            MediaItem {
                id: "1".into(),
                stem: "DSC_0001".into(),
                kind: FileKind::RawPlusJpeg,
                primary: file("DSC_0001.NEF", 100),
                paired_jpeg: Some(file("DSC_0001.JPG", 40)),
                sidecars: vec![file("DSC_0001.xmp", 5)],
                modified: None,
            },
            MediaItem {
                id: "2".into(),
                stem: "DSCF0002".into(),
                kind: FileKind::Raw,
                primary: file("DSCF0002.RAF", 120),
                paired_jpeg: None,
                sidecars: Vec::new(),
                modified: None,
            },
            MediaItem {
                id: "3".into(),
                stem: "SHOT".into(),
                kind: FileKind::Other,
                primary: file("SHOT.PNG", 20),
                paired_jpeg: None,
                sidecars: Vec::new(),
                modified: None,
            },
            MediaItem {
                id: "4".into(),
                stem: "CLIP".into(),
                kind: FileKind::Video,
                primary: file("CLIP.MOV", 500),
                paired_jpeg: None,
                sidecars: Vec::new(),
                modified: None,
            },
        ];

        let cats = available_categories(&items);
        let labels: Vec<_> = cats.iter().map(|c| (c.category, c.count)).collect();
        assert_eq!(
            labels,
            vec![
                (FileCategory::Raw, 2),
                (FileCategory::Jpeg, 1),
                (FileCategory::Png, 1),
                (FileCategory::Video, 1),
            ]
        );
        assert_eq!(cats[0].extensions, vec![".NEF", ".RAF"]);
        // HEIF is not present so it must not appear.
        assert!(cats.iter().all(|c| c.category != FileCategory::Heif));
    }

    #[test]
    fn narrows_raw_plus_jpeg_pairs_and_preserves_sidecars_only_for_raw() {
        let pair = MediaItem {
            id: "1".into(),
            stem: "DSC_0001".into(),
            kind: FileKind::RawPlusJpeg,
            primary: file("DSC_0001.NEF", 100),
            paired_jpeg: Some(file("DSC_0001.JPG", 40)),
            sidecars: vec![file("DSC_0001.xmp", 5)],
            modified: None,
        };

        // All types keeps pair intact.
        let all = narrow_item(&pair, &FileTypeFilter::all()).unwrap();
        assert_eq!(all.kind, FileKind::RawPlusJpeg);
        assert_eq!(all.all_files().count(), 3);

        // RAW only drops JPEG, keeps sidecars.
        let raw_only = narrow_item(&pair, &FileTypeFilter::only(FileCategory::Raw)).unwrap();
        assert_eq!(raw_only.kind, FileKind::Raw);
        assert_eq!(raw_only.primary.name, "DSC_0001.NEF");
        assert!(raw_only.paired_jpeg.is_none());
        assert_eq!(raw_only.sidecars.len(), 1);
        assert_eq!(raw_only.total_size(), 105);

        // JPEG only drops RAW & sidecars.
        let jpg_only = narrow_item(&pair, &FileTypeFilter::only(FileCategory::Jpeg)).unwrap();
        assert_eq!(jpg_only.kind, FileKind::Jpeg);
        assert_eq!(jpg_only.primary.name, "DSC_0001.JPG");
        assert!(jpg_only.paired_jpeg.is_none());
        assert!(jpg_only.sidecars.is_empty());
        assert_eq!(jpg_only.total_size(), 40);

        // PNG filter drops the pair entirely.
        assert!(narrow_item(&pair, &FileTypeFilter::only(FileCategory::Png)).is_none());
    }

    #[test]
    fn prunes_unavailable_filters_and_formats_button_label() {
        let mut f = FileTypeFilter::only(FileCategory::Png);
        assert_eq!(f.button_label(false), "PNG");
        assert_eq!(f.button_label(true), "PNG · New");

        f.set_enabled(FileCategory::Raw, true);
        assert_eq!(f.button_label(false), "2 types");

        let only_raw = vec![CategorySummary {
            category: FileCategory::Raw,
            count: 5,
            extensions: vec![".RAF".into()],
        }];
        assert!(f.prune_to(&only_raw));
        assert_eq!(f.button_label(false), "RAW");
    }
}
