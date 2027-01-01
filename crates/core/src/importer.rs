//! Atomic, cancellable file importer with BLAKE3 verification.
//!
//! Copies run sequentially (SD cards degrade under heavy random parallel reads)
//! using a strict atomic protocol:
//! 1. Stream source bytes into a hidden `*.part` file in the destination dir
//!    while computing the `BLAKE3` hash in-flight.
//! 2. Call `sync_data()`.
//! 3. Preserve source `mtime` via `File::set_modified`.
//! 4. Atomically `rename()` the temp file to the final destination path.
//!
//! When `delete_after_import` is explicitly opted in for a job, a source file
//! is unlinked only after the synced destination file exists, matches byte size,
//! and matches the in-flight `BLAKE3` hash on re-read.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::cache::CancelToken;
use crate::device::{Device, MediaFile, MediaItem};
use crate::error::{OffloadError, Result};
use crate::preview::extract_metadata;
use crate::templates::{SubfolderTemplate, resolve_destination_dir, resolve_renamed_paths};

const COPY_BUF_SIZE: usize = 64 * 1024;

/// How to handle collisions when a destination file already exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum DuplicateMode {
    #[default]
    Skip,
    Rename,
}

/// Per-job import configuration.
///
/// `delete_after_import` is deliberately never persisted across sessions.
#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub dest_root: PathBuf,
    pub template: SubfolderTemplate,
    pub duplicate_mode: DuplicateMode,
    pub delete_after_import: bool,
}

impl ImportOptions {
    pub fn new(dest_root: impl Into<PathBuf>) -> Self {
        Self {
            dest_root: dest_root.into(),
            template: SubfolderTemplate::default(),
            duplicate_mode: DuplicateMode::default(),
            delete_after_import: false,
        }
    }
}

/// Structured progress event emitted during an import job.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportProgress {
    pub current_file: String,
    pub completed_items: usize,
    pub total_items: usize,
    pub bytes_copied: u64,
    pub bytes_per_sec: f64,
    /// Share of the job's bytes already handled, from 0 to 1. Skipped and failed items count.
    pub fraction: f64,
    /// Estimated time left, once enough has been handled to make a guess.
    pub time_left: Option<Duration>,
    pub skipped_items: usize,
    pub failed_items: usize,
}

/// Record of an item that failed to import (used for **Retry Failed**).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedItem {
    pub item_id: String,
    pub file_name: String,
    pub reason: String,
}

/// Summary returned when an import job completes or is cancelled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub imported_items: usize,
    pub imported_files: usize,
    pub skipped_items: usize,
    pub deleted_files: usize,
    pub failed: Vec<FailedItem>,
    pub cancelled: bool,
}

/// Estimate the time left from how long the handled share of the bytes took.
/// Returns `None` in the first seconds, when a guess would be too rough to show.
fn estimate_time_left(elapsed: Duration, fraction: f64) -> Option<Duration> {
    if elapsed < Duration::from_secs(3) || fraction <= 0.0 || fraction >= 1.0 {
        return None;
    }
    Duration::try_from_secs_f64(elapsed.as_secs_f64() * (1.0 - fraction) / fraction).ok()
}

/// Compute the BLAKE3 digest of a local file on disk.
pub fn hash_local_file(path: &Path) -> Result<blake3::Hash> {
    let mut file = File::open(path).map_err(|e| OffloadError::io(path, e))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; COPY_BUF_SIZE];
    loop {
        let n = file.read(&mut buf).map_err(|e| OffloadError::io(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

fn hash_device_file(
    device: &dyn Device,
    file: &MediaFile,
    cancel: &CancelToken,
) -> Result<blake3::Hash> {
    let mut reader = device.open_read(file)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; COPY_BUF_SIZE];
    loop {
        if cancel.is_cancelled() {
            return Err(OffloadError::Cancelled);
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| OffloadError::io(&file.name, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

fn part_path_for(final_path: &Path) -> PathBuf {
    let file_name = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("offload");
    final_path.with_file_name(format!(".{file_name}.part"))
}

fn copy_file_atomic(
    device: &dyn Device,
    file: &MediaFile,
    dest_path: &Path,
    cancel: &CancelToken,
) -> Result<(u64, blake3::Hash)> {
    let part_path = part_path_for(dest_path);
    let mut reader = device.open_read(file)?;
    let mut out = File::create(&part_path).map_err(|e| OffloadError::io(&part_path, e))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; COPY_BUF_SIZE];
    let mut copied = 0u64;

    let copy_result: Result<()> = (|| {
        loop {
            if cancel.is_cancelled() {
                return Err(OffloadError::Cancelled);
            }
            let n = reader
                .read(&mut buf)
                .map_err(|e| OffloadError::io(&file.name, e))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| OffloadError::io(&part_path, e))?;
            hasher.update(&buf[..n]);
            copied += n as u64;
        }
        out.sync_data()
            .map_err(|e| OffloadError::io(&part_path, e))?;
        if let Some(mtime) = file.modified {
            let _ = out.set_modified(mtime);
        }
        Ok(())
    })();

    drop(out);

    if let Err(err) = copy_result {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&part_path, dest_path) {
        let _ = fs::remove_file(&part_path);
        return Err(OffloadError::io(dest_path, err));
    }

    Ok((copied, hasher.finalize()))
}

fn verify_destination(
    dest_path: &Path,
    expected_size: u64,
    expected_hash: blake3::Hash,
) -> Result<()> {
    let meta = fs::metadata(dest_path).map_err(|e| OffloadError::io(dest_path, e))?;
    if !meta.is_file() || meta.len() != expected_size {
        return Err(OffloadError::Verification {
            path: dest_path.to_path_buf(),
            reason: format!(
                "size mismatch (expected {expected_size}, got {})",
                meta.len()
            ),
        });
    }
    let actual = hash_local_file(dest_path)?;
    if actual != expected_hash {
        return Err(OffloadError::Verification {
            path: dest_path.to_path_buf(),
            reason: "BLAKE3 checksum mismatch after sync".into(),
        });
    }
    Ok(())
}

fn item_destination_dir(device: &dyn Device, item: &MediaItem, options: &ImportOptions) -> PathBuf {
    let meta = item
        .primary
        .path
        .as_deref()
        .and_then(|p| extract_metadata(p).ok())
        .unwrap_or_default();
    let mtime = item.modified.or(item.primary.modified);
    resolve_destination_dir(
        &options.dest_root,
        options.template,
        meta.date_time_original.as_deref(),
        mtime,
        meta.camera_model.as_deref(),
        &device.info().name,
    )
}

enum PlannedItem {
    Skip(Vec<(MediaFile, PathBuf, blake3::Hash)>),
    Copy(Vec<(MediaFile, PathBuf)>),
}

fn plan_item(
    device: &dyn Device,
    item: &MediaItem,
    dest_dir: &Path,
    mode: DuplicateMode,
    cancel: &CancelToken,
) -> Result<PlannedItem> {
    let files: Vec<MediaFile> = item.all_files().cloned().collect();

    match mode {
        DuplicateMode::Rename => {
            let paths = resolve_renamed_paths(dest_dir, item);
            Ok(PlannedItem::Copy(files.into_iter().zip(paths).collect()))
        }
        DuplicateMode::Skip => {
            let mut all_identical = true;
            let mut verified_existing = Vec::with_capacity(files.len());

            for file in &files {
                let target = dest_dir.join(&file.name);
                let size_matches = fs::metadata(&target)
                    .map(|m| m.is_file() && m.len() == file.size)
                    .unwrap_or(false);
                if !size_matches {
                    all_identical = false;
                    break;
                }
                let src_hash = hash_device_file(device, file, cancel)?;
                let dst_hash = hash_local_file(&target)?;
                if src_hash != dst_hash {
                    all_identical = false;
                    break;
                }
                verified_existing.push((file.clone(), target, dst_hash));
            }

            if all_identical {
                Ok(PlannedItem::Skip(verified_existing))
            } else {
                let paths = resolve_renamed_paths(dest_dir, item);
                Ok(PlannedItem::Copy(files.into_iter().zip(paths).collect()))
            }
        }
    }
}

/// Execute an import job sequentially with progress callbacks and cancellation.
pub fn run_import<F>(
    device: &dyn Device,
    items: &[MediaItem],
    options: &ImportOptions,
    cancel: &CancelToken,
    mut on_progress: F,
) -> ImportReport
where
    F: FnMut(&ImportProgress),
{
    let start = Instant::now();
    let total_items = items.len();
    let mut report = ImportReport::default();
    let mut bytes_copied = 0u64;
    let total_bytes: u64 = items.iter().map(MediaItem::total_size).sum();
    let mut bytes_handled = 0u64;

    for (idx, item) in items.iter().enumerate() {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }

        let elapsed = start.elapsed().as_secs_f64().max(0.001);
        let fraction = if total_bytes > 0 {
            bytes_handled as f64 / total_bytes as f64
        } else {
            idx as f64 / total_items as f64
        };
        bytes_handled += item.total_size();
        on_progress(&ImportProgress {
            current_file: item.primary.name.clone(),
            completed_items: idx,
            total_items,
            bytes_copied,
            bytes_per_sec: bytes_copied as f64 / elapsed,
            fraction,
            time_left: estimate_time_left(start.elapsed(), fraction),
            skipped_items: report.skipped_items,
            failed_items: report.failed.len(),
        });

        let dest_dir = item_destination_dir(device, item, options);
        if let Err(err) = fs::create_dir_all(&dest_dir) {
            report.failed.push(FailedItem {
                item_id: item.id.clone(),
                file_name: item.primary.name.clone(),
                reason: err.to_string(),
            });
            continue;
        }

        let plan = match plan_item(device, item, &dest_dir, options.duplicate_mode, cancel) {
            Ok(p) => p,
            Err(OffloadError::Cancelled) => {
                report.cancelled = true;
                break;
            }
            Err(err) => {
                report.failed.push(FailedItem {
                    item_id: item.id.clone(),
                    file_name: item.primary.name.clone(),
                    reason: err.to_string(),
                });
                continue;
            }
        };

        match plan {
            PlannedItem::Skip(verified_files) => {
                report.skipped_items += 1;
                if options.delete_after_import {
                    for (file, dest_path, expected_hash) in verified_files {
                        if verify_destination(&dest_path, file.size, expected_hash).is_ok()
                            && device.delete_file(&file).is_ok()
                        {
                            report.deleted_files += 1;
                        }
                    }
                }
            }
            PlannedItem::Copy(pairs) => {
                let mut copied_records: Vec<(MediaFile, PathBuf, blake3::Hash)> =
                    Vec::with_capacity(pairs.len());
                let mut item_err: Option<OffloadError> = None;

                for (file, dest_path) in pairs {
                    match copy_file_atomic(device, &file, &dest_path, cancel) {
                        Ok((n, hash)) => {
                            bytes_copied += n;
                            copied_records.push((file, dest_path, hash));
                        }
                        Err(err) => {
                            item_err = Some(err);
                            break;
                        }
                    }
                }

                match item_err {
                    Some(OffloadError::Cancelled) => {
                        report.cancelled = true;
                        break;
                    }
                    Some(err) => {
                        report.failed.push(FailedItem {
                            item_id: item.id.clone(),
                            file_name: item.primary.name.clone(),
                            reason: err.to_string(),
                        });
                    }
                    None => {
                        report.imported_items += 1;
                        report.imported_files += copied_records.len();

                        if options.delete_after_import {
                            let mut verify_ok = true;
                            for (file, dest_path, hash) in &copied_records {
                                if let Err(err) = verify_destination(dest_path, file.size, *hash) {
                                    verify_ok = false;
                                    report.failed.push(FailedItem {
                                        item_id: item.id.clone(),
                                        file_name: file.name.clone(),
                                        reason: err.to_string(),
                                    });
                                    break;
                                }
                            }
                            if verify_ok {
                                for (file, _, _) in copied_records {
                                    if device.delete_file(&file).is_ok() {
                                        report.deleted_files += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    on_progress(&ImportProgress {
        current_file: String::new(),
        completed_items: if report.cancelled {
            report.imported_items + report.skipped_items + report.failed.len()
        } else {
            total_items
        },
        total_items,
        bytes_copied,
        bytes_per_sec: bytes_copied as f64 / elapsed,
        fraction: 1.0,
        time_left: None,
        skipped_items: report.skipped_items,
        failed_items: report.failed.len(),
    });

    report
}

/// Convenience helper for setting a file's mtime in tests.
#[cfg(test)]
pub(crate) fn set_mtime(path: &Path, time: std::time::SystemTime) {
    let f = File::open(path).unwrap();
    let _ = f.set_modified(time);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{LocalDevice, ScanOptions};
    use std::io::Write;
    use std::time::SystemTime;
    use tempfile::TempDir;

    fn write_bytes(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = File::create(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn time_left_scales_with_handled_share() {
        let secs = Duration::from_secs;
        assert_eq!(estimate_time_left(secs(1), 0.5), None);
        assert_eq!(estimate_time_left(secs(10), 0.0), None);
        assert_eq!(estimate_time_left(secs(10), 1.0), None);
        assert_eq!(estimate_time_left(secs(10), 0.25), Some(secs(30)));
    }

    #[test]
    fn progress_fraction_follows_bytes_not_item_count() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        write_bytes(&src.path().join("DCIM/DSC_0001.JPG"), &[1; 900]);
        write_bytes(&src.path().join("DCIM/DSC_0002.JPG"), &[2; 100]);
        let dev = LocalDevice::new_sd_card("CARD", src.path());
        let mut items = dev.list_media(&ScanOptions::default()).unwrap();
        items.sort_by(|a, b| a.id.cmp(&b.id));

        let mut fractions = Vec::new();
        run_import(
            &dev,
            &items,
            &ImportOptions::new(dst.path()),
            &CancelToken::new(),
            |p| fractions.push(p.fraction),
        );
        assert_eq!(fractions, [0.0, 0.9, 1.0]);
    }

    #[test]
    fn atomic_copy_preserves_mtime_and_imports_pairs_and_sidecars() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();

        let nef = src.path().join("DCIM/100NZF/DSC_0001.NEF");
        let jpg = src.path().join("DCIM/100NZF/DSC_0001.JPG");
        let xmp = src.path().join("DCIM/100NZF/DSC_0001.xmp");
        write_bytes(&nef, b"raw-bytes");
        write_bytes(&jpg, b"jpg-bytes");
        write_bytes(&xmp, b"xmp-bytes");

        let fixed_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_mtime(&nef, fixed_time);

        let dev = LocalDevice::new_sd_card("NIKON_ZF", src.path());
        let items = dev.list_media(&ScanOptions::default()).unwrap();
        assert_eq!(items.len(), 1);

        let mut opts = ImportOptions::new(dst.path());
        opts.template = SubfolderTemplate::None;

        let report = run_import(&dev, &items, &opts, &CancelToken::new(), |_| {});
        assert_eq!(report.imported_items, 1);
        assert_eq!(report.imported_files, 3);
        assert!(report.failed.is_empty());
        assert!(!report.cancelled);

        assert_eq!(
            fs::read(dst.path().join("DSC_0001.NEF")).unwrap(),
            b"raw-bytes"
        );
        assert_eq!(
            fs::read(dst.path().join("DSC_0001.JPG")).unwrap(),
            b"jpg-bytes"
        );
        assert_eq!(
            fs::read(dst.path().join("DSC_0001.xmp")).unwrap(),
            b"xmp-bytes"
        );

        // No leftover .part files.
        let leftover: Vec<_> = fs::read_dir(dst.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftover.is_empty());

        // Preserved mtime.
        let dst_mtime = fs::metadata(dst.path().join("DSC_0001.NEF"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(dst_mtime, fixed_time);
    }

    #[test]
    fn duplicate_skip_vs_rename_and_content_mismatch() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();

        write_bytes(&src.path().join("DCIM/DSC_0002.JPG"), b"same-content");
        write_bytes(&dst.path().join("DSC_0002.JPG"), b"same-content");

        let dev = LocalDevice::new_sd_card("CARD", src.path());
        let items = dev.list_media(&ScanOptions::default()).unwrap();

        let mut skip_opts = ImportOptions::new(dst.path());
        skip_opts.template = SubfolderTemplate::None;
        skip_opts.duplicate_mode = DuplicateMode::Skip;

        let r1 = run_import(&dev, &items, &skip_opts, &CancelToken::new(), |_| {});
        assert_eq!(r1.skipped_items, 1);
        assert_eq!(r1.imported_items, 0);

        // Same size, different content -> auto-renames instead of overwriting or skipping!
        write_bytes(&dst.path().join("DSC_0002.JPG"), b"diff-content");
        let r2 = run_import(&dev, &items, &skip_opts, &CancelToken::new(), |_| {});
        assert_eq!(r2.imported_items, 1);
        assert_eq!(r2.skipped_items, 0);
        assert_eq!(
            fs::read(dst.path().join("DSC_0002.JPG")).unwrap(),
            b"diff-content"
        );
        assert_eq!(
            fs::read(dst.path().join("DSC_0002_1.JPG")).unwrap(),
            b"same-content"
        );

        // Rename mode always assigns next free suffix.
        let mut rename_opts = ImportOptions::new(dst.path());
        rename_opts.template = SubfolderTemplate::None;
        rename_opts.duplicate_mode = DuplicateMode::Rename;
        let r3 = run_import(&dev, &items, &rename_opts, &CancelToken::new(), |_| {});
        assert_eq!(r3.imported_items, 1);
        assert!(dst.path().join("DSC_0002_2.JPG").exists());
    }

    #[test]
    fn delete_after_import_verifies_blake3_before_unlinking() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();

        let src_file = src.path().join("DCIM/DSC_0003.JPG");
        write_bytes(&src_file, b"verified-payload");

        let dev = LocalDevice::new_sd_card("CARD", src.path());
        let items = dev.list_media(&ScanOptions::default()).unwrap();

        let mut opts = ImportOptions::new(dst.path());
        opts.template = SubfolderTemplate::None;
        opts.delete_after_import = true;

        let report = run_import(&dev, &items, &opts, &CancelToken::new(), |_| {});
        assert_eq!(report.imported_items, 1);
        assert_eq!(report.deleted_files, 1);
        assert!(!src_file.exists());
        assert_eq!(
            fs::read(dst.path().join("DSC_0003.JPG")).unwrap(),
            b"verified-payload"
        );
    }

    #[test]
    fn cancellation_stops_cleanly_and_reports_partial_failures() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();

        write_bytes(&src.path().join("DCIM/A.JPG"), b"aaa");
        write_bytes(&src.path().join("DCIM/B.JPG"), b"bbb");

        let dev = LocalDevice::new_sd_card("CARD", src.path());
        let items = dev.list_media(&ScanOptions::default()).unwrap();

        let cancel = CancelToken::new();
        cancel.cancel();
        let mut opts = ImportOptions::new(dst.path());
        opts.template = SubfolderTemplate::None;

        let report = run_import(&dev, &items, &opts, &cancel, |_| {});
        assert!(report.cancelled);
        assert_eq!(report.imported_items, 0);

        // Remove source file A.JPG so importing A fails while B still succeeds.
        fs::remove_file(src.path().join("DCIM/A.JPG")).unwrap();
        let report2 = run_import(&dev, &items, &opts, &CancelToken::new(), |_| {});
        assert!(!report2.cancelled);
        assert_eq!(report2.failed.len(), 1);
        assert_eq!(report2.failed[0].file_name, "A.JPG");
        assert_eq!(report2.imported_items, 1);
        assert!(dst.path().join("B.JPG").exists());
    }
}
