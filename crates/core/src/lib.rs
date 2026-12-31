//! Core library for Offload.
//!
//! This crate contains zero GTK/GLib dependencies so it can be built, tested,
//! and reused independently of the GUI frontend.

pub mod cache;
pub mod camera_gphoto;
pub mod camera_libgphoto;
pub mod device;
pub mod error;
pub mod filter;
pub mod importer;
pub mod presets;
pub mod preview;
pub mod templates;

pub use cache::{
    CacheKey, CacheStats, CancelToken, DEFAULT_DISK_CACHE_LIMIT_BYTES,
    DEFAULT_MEMORY_CACHE_LIMIT_BYTES, ExtractionPool, MAX_EXTRACTION_WORKERS, ThumbnailCache,
    default_cache_dir, default_worker_count,
};
pub use camera_gphoto::{
    CommandOutput, CommandRunner, DetectedCamera, GphotoCamera, SystemCommandRunner,
    detect_cameras, is_camera_busy_error, parse_auto_detect, parse_list_files,
};
pub use camera_libgphoto::{LibgphotoCamera, detect_cameras_native};
pub use device::{
    Device, DeviceInfo, DeviceKind, FileKind, LocalDevice, MediaFile, MediaItem, ScanOptions,
    group_media_files,
};
pub use error::{OffloadError, Result};
pub use filter::{
    CategorySummary, FileCategory, FileTypeFilter, available_categories, narrow_item,
};
pub use importer::{
    DuplicateMode, FailedItem, ImportOptions, ImportProgress, ImportReport, hash_local_file,
    run_import,
};
pub use presets::{CameraPreset, find_matching_preset};
pub use preview::{
    ImageMetadata, Preview, extract_metadata, extract_metadata_from_reader, extract_preview,
    extract_preview_from_reader,
};
pub use templates::{
    DateParts, SubfolderTemplate, is_already_imported, preview_destination_path,
    resolve_destination_dir, resolve_renamed_paths, sanitize_segment,
};

pub const APP_NAME: &str = "Offload";
pub const APP_ID: &str = "io.github.ranjandas.Offload";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_gnome_convention() {
        assert_eq!(APP_NAME, "Offload");
        assert_eq!(APP_ID, "io.github.ranjandas.Offload");
    }
}
