use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{OffloadError, Result};

/// Kind of media source connected to Offload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    SdCard,
    UsbCamera,
    LocalFolder,
}

/// Metadata describing a connected storage volume, USB camera, or local folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Stable identifier within the session (e.g., mount path or USB port).
    pub id: String,
    /// Human-readable display name (volume label, camera model, or folder name).
    pub name: String,
    /// Optional camera model (e.g., `"Nikon Zf"`, `"Fujifilm X-T4"`).
    pub model: Option<String>,
    pub kind: DeviceKind,
    /// Root filesystem path for `SdCard` / `LocalFolder` devices.
    pub root_path: Option<PathBuf>,
    pub total_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

/// Classification of a single media item displayed in the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    Raw,
    Jpeg,
    RawPlusJpeg,
    Video,
    Other,
}

/// A concrete file residing on a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFile {
    /// Device-local identifier (absolute path for local devices, camera path for `gphoto2`).
    pub id: String,
    /// Relative parent directory on the device (used for pairing & display).
    pub parent_dir: String,
    /// Filename including extension (e.g., `"DSC_0001.NEF"`).
    pub name: String,
    /// Size in bytes.
    pub size: u64,
    /// Last modification time, if known.
    pub modified: Option<SystemTime>,
    /// Filesystem path when backed by local storage.
    pub path: Option<PathBuf>,
}

impl MediaFile {
    pub fn extension_lower(&self) -> Option<String> {
        Path::new(&self.name)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
    }

    pub fn stem(&self) -> String {
        Path::new(&self.name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&self.name)
            .to_string()
    }
}

/// A logical media unit displayed as one tile/row and imported/deleted together.
///
/// When RAW+JPEG grouping is enabled, matching stems in the same directory
/// (e.g., `DSC_0001.NEF` + `DSC_0001.JPG`) are combined into one `MediaItem`
/// along with any matching sidecar files (`.XMP`, `.WAV`, `.THM`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaItem {
    pub id: String,
    pub stem: String,
    pub kind: FileKind,
    pub primary: MediaFile,
    pub paired_jpeg: Option<MediaFile>,
    pub sidecars: Vec<MediaFile>,
    pub modified: Option<SystemTime>,
}

impl MediaItem {
    /// Total byte size across primary, paired JPEG, and attached sidecars.
    pub fn total_size(&self) -> u64 {
        self.primary.size
            + self.paired_jpeg.as_ref().map_or(0, |f| f.size)
            + self.sidecars.iter().map(|f| f.size).sum::<u64>()
    }

    /// Iterate over every underlying `MediaFile` belonging to this item.
    pub fn all_files(&self) -> impl Iterator<Item = &MediaFile> {
        std::iter::once(&self.primary)
            .chain(self.paired_jpeg.iter())
            .chain(self.sidecars.iter())
    }
}

/// Controls how a device scans and groups media files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanOptions {
    /// Group matching RAW+JPEG stems in the same directory into one item.
    pub group_raw_jpeg: bool,
    /// On removable volumes with a `DCIM/` directory, scan the entire volume
    /// instead of restricting the scan to `DCIM/`.
    pub scan_full_volume: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            group_raw_jpeg: true,
            scan_full_volume: false,
        }
    }
}

/// Abstract media source implemented by local/SD-card storage and USB cameras.
pub trait Device: Send + Sync {
    fn info(&self) -> &DeviceInfo;
    fn list_media(&self, options: &ScanOptions) -> Result<Vec<MediaItem>>;
    fn open_read(&self, file: &MediaFile) -> Result<Box<dyn Read + Send>>;
    fn delete_file(&self, file: &MediaFile) -> Result<()>;
}

const RAW_EXTENSIONS: &[&str] = &[
    "nef", "nrw", "raf", "arw", "srf", "sr2", "cr2", "cr3", "crw", "dng", "orf", "rw2", "pef",
    "srw", "3fr", "fff", "iiq", "erf", "mef", "mos", "x3f",
];
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "heic", "heif", "webp", "tif", "tiff"];
const JPEG_EXTENSIONS: &[&str] = &["jpg", "jpeg"];
const VIDEO_EXTENSIONS: &[&str] = &["mov", "mp4", "m4v", "mts", "m2ts", "avi", "mkv", "insv"];
const SIDECAR_EXTENSIONS: &[&str] = &["xmp", "wav", "thm"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawFileRole {
    Raw,
    Jpeg,
    OtherImage,
    Video,
    Sidecar,
}

fn classify_extension(ext: &str) -> Option<RawFileRole> {
    if RAW_EXTENSIONS.contains(&ext) {
        Some(RawFileRole::Raw)
    } else if JPEG_EXTENSIONS.contains(&ext) {
        Some(RawFileRole::Jpeg)
    } else if IMAGE_EXTENSIONS.contains(&ext) {
        Some(RawFileRole::OtherImage)
    } else if VIDEO_EXTENSIONS.contains(&ext) {
        Some(RawFileRole::Video)
    } else if SIDECAR_EXTENSIONS.contains(&ext) {
        Some(RawFileRole::Sidecar)
    } else {
        None
    }
}

fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("System Volume Information")
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
}

/// Group flat files into `MediaItem`s with optional RAW+JPEG pairing and sidecars.
pub fn group_media_files(files: Vec<MediaFile>, group_raw_jpeg: bool) -> Vec<MediaItem> {
    // Group by (parent_dir, lowercase stem) so pairing only happens within the same folder.
    let mut by_stem: BTreeMap<(String, String), Vec<(RawFileRole, MediaFile)>> = BTreeMap::new();

    for file in files {
        let Some(ext) = file.extension_lower() else {
            continue;
        };
        let Some(role) = classify_extension(&ext) else {
            continue;
        };
        let key = (file.parent_dir.clone(), file.stem().to_ascii_lowercase());
        by_stem.entry(key).or_default().push((role, file));
    }

    let mut items = Vec::new();

    for (_key, mut entries) in by_stem {
        entries.sort_by(|a, b| a.1.name.cmp(&b.1.name));

        let mut raws = Vec::new();
        let mut jpegs = Vec::new();
        let mut other_images = Vec::new();
        let mut videos = Vec::new();
        let mut sidecars = Vec::new();

        for (role, file) in entries {
            match role {
                RawFileRole::Raw => raws.push(file),
                RawFileRole::Jpeg => jpegs.push(file),
                RawFileRole::OtherImage => other_images.push(file),
                RawFileRole::Video => videos.push(file),
                RawFileRole::Sidecar => sidecars.push(file),
            }
        }

        if group_raw_jpeg && !raws.is_empty() && !jpegs.is_empty() {
            let mut jpeg_iter = jpegs.into_iter();
            let mut sidecars_slot = Some(sidecars);
            for raw in raws {
                let paired = jpeg_iter.next();
                let attached_sidecars = sidecars_slot.take().unwrap_or_default();
                let stem = raw.stem();
                let modified = raw
                    .modified
                    .or_else(|| paired.as_ref().and_then(|p| p.modified));
                let kind = if paired.is_some() {
                    FileKind::RawPlusJpeg
                } else {
                    FileKind::Raw
                };
                items.push(MediaItem {
                    id: raw.id.clone(),
                    stem,
                    kind,
                    primary: raw,
                    paired_jpeg: paired,
                    sidecars: attached_sidecars,
                    modified,
                });
            }
            for extra_jpg in jpeg_iter {
                let stem = extra_jpg.stem();
                let modified = extra_jpg.modified;
                items.push(MediaItem {
                    id: extra_jpg.id.clone(),
                    stem,
                    kind: FileKind::Jpeg,
                    primary: extra_jpg,
                    paired_jpeg: None,
                    sidecars: Vec::new(),
                    modified,
                });
            }
        } else {
            let mut sidecars_slot = Some(sidecars);
            for raw in raws {
                let stem = raw.stem();
                let modified = raw.modified;
                let attached_sidecars = sidecars_slot.take().unwrap_or_default();
                items.push(MediaItem {
                    id: raw.id.clone(),
                    stem,
                    kind: FileKind::Raw,
                    primary: raw,
                    paired_jpeg: None,
                    sidecars: attached_sidecars,
                    modified,
                });
            }
            for jpg in jpegs {
                let stem = jpg.stem();
                let modified = jpg.modified;
                let attached_sidecars = sidecars_slot.take().unwrap_or_default();
                items.push(MediaItem {
                    id: jpg.id.clone(),
                    stem,
                    kind: FileKind::Jpeg,
                    primary: jpg,
                    paired_jpeg: None,
                    sidecars: attached_sidecars,
                    modified,
                });
            }
            for img in other_images {
                let stem = img.stem();
                let modified = img.modified;
                let attached_sidecars = sidecars_slot.take().unwrap_or_default();
                items.push(MediaItem {
                    id: img.id.clone(),
                    stem,
                    kind: FileKind::Other,
                    primary: img,
                    paired_jpeg: None,
                    sidecars: attached_sidecars,
                    modified,
                });
            }
            for video in videos {
                let stem = video.stem();
                let modified = video.modified;
                let attached_sidecars = sidecars_slot.take().unwrap_or_default();
                items.push(MediaItem {
                    id: video.id.clone(),
                    stem,
                    kind: FileKind::Video,
                    primary: video,
                    paired_jpeg: None,
                    sidecars: attached_sidecars,
                    modified,
                });
            }
        }
    }

    items.sort_by(|a, b| a.primary.name.cmp(&b.primary.name).then(a.id.cmp(&b.id)));
    items
}

/// Local filesystem device backing both mounted SD cards and "Open Folder…".
#[derive(Debug, Clone)]
pub struct LocalDevice {
    info: DeviceInfo,
    root: PathBuf,
}

impl LocalDevice {
    pub fn new(info: DeviceInfo, root: impl Into<PathBuf>) -> Self {
        Self {
            info,
            root: root.into(),
        }
    }

    pub fn new_sd_card(name: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let name = name.into();
        Self {
            info: DeviceInfo {
                id: root.to_string_lossy().into_owned(),
                name,
                model: None,
                kind: DeviceKind::SdCard,
                root_path: Some(root.clone()),
                total_bytes: None,
                available_bytes: None,
            },
            root,
        }
    }

    pub fn new_folder(name: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let name = name.into();
        Self {
            info: DeviceInfo {
                id: root.to_string_lossy().into_owned(),
                name,
                model: None,
                kind: DeviceKind::LocalFolder,
                root_path: Some(root.clone()),
                total_bytes: None,
                available_bytes: None,
            },
            root,
        }
    }

    fn scan_root(&self, options: &ScanOptions) -> PathBuf {
        if self.info.kind == DeviceKind::SdCard && !options.scan_full_volume {
            let dcim = self.root.join("DCIM");
            if dcim.is_dir() {
                return dcim;
            }
        }
        self.root.clone()
    }

    fn walk_dir(&self, dir: &Path, base: &Path, out: &mut Vec<MediaFile>) -> Result<()> {
        let entries = fs::read_dir(dir).map_err(|e| OffloadError::io(dir, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| OffloadError::io(dir, e))?;
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().into_owned();

            let file_type = entry.file_type().map_err(|e| OffloadError::io(&path, e))?;
            if file_type.is_dir() {
                if should_skip_dir(&file_name) {
                    continue;
                }
                self.walk_dir(&path, base, out)?;
            } else if file_type.is_file() {
                if file_name.starts_with('.') {
                    continue;
                }
                let meta = entry.metadata().map_err(|e| OffloadError::io(&path, e))?;
                let parent_rel = path
                    .parent()
                    .and_then(|p| p.strip_prefix(base).ok())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                out.push(MediaFile {
                    id: path.to_string_lossy().into_owned(),
                    parent_dir: parent_rel,
                    name: file_name,
                    size: meta.len(),
                    modified: meta.modified().ok(),
                    path: Some(path),
                });
            }
        }
        Ok(())
    }
}

impl Device for LocalDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn list_media(&self, options: &ScanOptions) -> Result<Vec<MediaItem>> {
        let start = self.scan_root(options);
        if !start.exists() {
            return Err(OffloadError::DeviceNotFound(
                start.to_string_lossy().into_owned(),
            ));
        }
        let mut files = Vec::new();
        self.walk_dir(&start, &self.root, &mut files)?;
        Ok(group_media_files(files, options.group_raw_jpeg))
    }

    fn open_read(&self, file: &MediaFile) -> Result<Box<dyn Read + Send>> {
        let path = file
            .path
            .as_ref()
            .ok_or_else(|| OffloadError::MediaNotFound(file.id.clone()))?;
        let handle = File::open(path).map_err(|e| OffloadError::io(path, e))?;
        Ok(Box::new(handle))
    }

    fn delete_file(&self, file: &MediaFile) -> Result<()> {
        let path = file
            .path
            .as_ref()
            .ok_or_else(|| OffloadError::MediaNotFound(file.id.clone()))?;
        fs::remove_file(path).map_err(|e| OffloadError::io(path, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = File::create(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn sd_card_defaults_to_dcim_and_supports_full_volume() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        write_file(&root.join("DCIM/100NZF/DSC_0001.NEF"), b"nef");
        write_file(&root.join("OTHER/EXTRA.JPG"), b"jpg");
        write_file(&root.join(".Trash-1000/DELETED.JPG"), b"trash");
        write_file(&root.join("System Volume Information/SYS.JPG"), b"sys");

        let dev = LocalDevice::new_sd_card("NIKON_ZF", root);

        let dcim_only = dev.list_media(&ScanOptions::default()).unwrap();
        assert_eq!(dcim_only.len(), 1);
        assert_eq!(dcim_only[0].primary.name, "DSC_0001.NEF");

        let full = dev
            .list_media(&ScanOptions {
                group_raw_jpeg: true,
                scan_full_volume: true,
            })
            .unwrap();
        let names: Vec<_> = full.iter().map(|i| i.primary.name.as_str()).collect();
        assert_eq!(names, vec!["DSC_0001.NEF", "EXTRA.JPG"]);
    }

    #[test]
    fn local_folder_scans_recursively_and_skips_hidden() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        write_file(&root.join("a/DSCF0001.RAF"), b"raf");
        write_file(&root.join("a/b/CLIP.MOV"), b"mov");
        write_file(&root.join(".Spotlight-V100/HIDDEN.JPG"), b"hidden");
        write_file(&root.join("a/.hidden.JPG"), b"dotfile");

        let dev = LocalDevice::new_folder("Import", root);
        let items = dev.list_media(&ScanOptions::default()).unwrap();
        let names: Vec<_> = items.iter().map(|i| i.primary.name.as_str()).collect();
        assert_eq!(names, vec!["CLIP.MOV", "DSCF0001.RAF"]);
    }

    #[test]
    fn pairs_raw_jpeg_and_attaches_sidecars() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        write_file(&root.join("DCIM/100NZF/DSC_0001.NEF"), b"123456");
        write_file(&root.join("DCIM/100NZF/DSC_0001.JPG"), b"1234");
        write_file(&root.join("DCIM/100NZF/DSC_0001.xmp"), b"xmp");
        write_file(&root.join("DCIM/100NZF/DSC_0001.WAV"), b"wav");
        // Same stem in a different directory must NOT pair together.
        write_file(&root.join("DCIM/101NZF/DSC_0001.JPG"), b"other");

        let dev = LocalDevice::new_sd_card("NIKON_ZF", root);

        let grouped = dev
            .list_media(&ScanOptions {
                group_raw_jpeg: true,
                scan_full_volume: false,
            })
            .unwrap();
        assert_eq!(grouped.len(), 2);

        let pair = grouped
            .iter()
            .find(|i| i.kind == FileKind::RawPlusJpeg)
            .unwrap();
        assert_eq!(pair.primary.name, "DSC_0001.NEF");
        assert_eq!(pair.paired_jpeg.as_ref().unwrap().name, "DSC_0001.JPG");
        let sidecar_names: Vec<_> = pair.sidecars.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(sidecar_names, vec!["DSC_0001.WAV", "DSC_0001.xmp"]);
        assert_eq!(pair.total_size(), 6 + 4 + 3 + 3);

        let ungrouped = dev
            .list_media(&ScanOptions {
                group_raw_jpeg: false,
                scan_full_volume: false,
            })
            .unwrap();
        assert_eq!(ungrouped.len(), 3);
        assert!(ungrouped.iter().all(|i| i.kind != FileKind::RawPlusJpeg));
    }

    #[test]
    fn open_read_and_delete_file_work() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        write_file(&root.join("DCIM/DSC_0002.JPG"), b"hello-offload");

        let dev = LocalDevice::new_sd_card("CARD", root);
        let items = dev.list_media(&ScanOptions::default()).unwrap();
        assert_eq!(items.len(), 1);

        let mut buf = Vec::new();
        dev.open_read(&items[0].primary)
            .unwrap()
            .read_to_end(&mut buf)
            .unwrap();
        assert_eq!(buf, b"hello-offload");

        dev.delete_file(&items[0].primary).unwrap();
        assert!(dev.list_media(&ScanOptions::default()).unwrap().is_empty());
    }
}
