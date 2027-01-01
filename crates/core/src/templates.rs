//! Destination subfolder templates and stateless duplicate detection.
//!
//! Zero photo library database: "already imported" status is derived live from
//! the resolved destination folder on disk using `(filename, file_size)`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::device::{MediaFile, MediaItem};

/// Supported destination subfolder layouts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SubfolderTemplate {
    None,
    YearMonth,
    #[default]
    YearMonthDay,
    CameraYearMonth,
}

impl SubfolderTemplate {
    pub const ALL: &'static [SubfolderTemplate] = &[
        Self::None,
        Self::YearMonth,
        Self::YearMonthDay,
        Self::CameraYearMonth,
    ];

    /// Stable string identifier stored in GSettings.
    pub fn as_id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::YearMonth => "YYYY/MM",
            Self::YearMonthDay => "YYYY/MM/DD",
            Self::CameraYearMonth => "Camera/YYYY-MM",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id.trim() {
            "none" | "None" | "" => Self::None,
            "YYYY/MM" => Self::YearMonth,
            "Camera/YYYY-MM" => Self::CameraYearMonth,
            _ => Self::YearMonthDay,
        }
    }

    /// Position in [`Self::ALL`].
    pub fn index(self) -> u32 {
        Self::ALL.iter().position(|&t| t == self).unwrap_or(0) as u32
    }

    /// Name shown after "Sort Into Folders By".
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Nothing",
            Self::YearMonth => "Year, Month",
            Self::YearMonthDay => "Year, Month, Day",
            Self::CameraYearMonth => "Camera, Month",
        }
    }
}

/// Calendar date components used to expand subfolder template tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateParts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl DateParts {
    /// Parse an EXIF date string such as `"2026:12:31 07:14:22"` or `"2026-12-31"`.
    pub fn from_exif(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.len() < 10 {
            return None;
        }
        let sep1 = s.as_bytes()[4];
        let sep2 = s.as_bytes()[7];
        if !matches!(sep1, b':' | b'-' | b'/') || sep1 != sep2 {
            return None;
        }
        let year: i32 = s[0..4].parse().ok()?;
        let month: u32 = s[5..7].parse().ok()?;
        let day: u32 = s[8..10].parse().ok()?;
        if !(1900..=2999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day)
        {
            return None;
        }
        Some(Self { year, month, day })
    }

    /// Convert a `SystemTime` into a calendar date in the computer's time zone.
    ///
    /// EXIF dates are local to the camera, so a UTC date would differ from them
    /// for part of the day.
    pub fn from_system_time(time: SystemTime) -> Self {
        let secs = match time.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        };
        Self::from_unix_secs(secs + local_utc_offset(secs))
    }

    /// Convert seconds since the Unix epoch into a date (Howard Hinnant's algorithm).
    fn from_unix_secs(secs: i64) -> Self {
        let days = secs.div_euclid(86_400);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = (y + i64::from(month <= 2)) as i32;
        Self { year, month, day }
    }
}

/// Seconds to add to UTC to get local time at the given moment, daylight saving included.
fn local_utc_offset(secs: i64) -> i64 {
    let time = secs as libc::time_t;
    let mut local = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // Safety: both pointers are valid for the call, and `tm` is valid when zeroed.
    unsafe {
        if libc::localtime_r(&time, local.as_mut_ptr()).is_null() {
            return 0;
        }
        local.assume_init().tm_gmtoff
    }
}

/// Sanitize a camera model or volume name for safe use as a single path segment.
///
/// Strips slashes, null/control characters, `..` traversal markers, and
/// leading/trailing dots or whitespace. Returns `"Unknown"` if empty.
pub fn sanitize_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_sep = false;

    for ch in raw.chars() {
        if ch == '\0' || ch.is_control() {
            continue;
        }
        if matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || ch.is_whitespace()
        {
            if !last_sep && !out.is_empty() {
                out.push('_');
                last_sep = true;
            }
        } else {
            out.push(ch);
            last_sep = false;
        }
    }

    let cleaned = out.replace("..", "_");
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c == '_' || c.is_whitespace());
    if trimmed.is_empty() {
        "Unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Resolve the destination directory for a media item using EXIF metadata with
/// filesystem `mtime` and `device_name` fallbacks.
pub fn resolve_destination_dir(
    base_dir: &Path,
    template: SubfolderTemplate,
    exif_date: Option<&str>,
    mtime: Option<SystemTime>,
    exif_model: Option<&str>,
    device_name: &str,
) -> PathBuf {
    if template == SubfolderTemplate::None {
        return base_dir.to_path_buf();
    }

    let date = exif_date
        .and_then(DateParts::from_exif)
        .or_else(|| mtime.map(DateParts::from_system_time))
        .unwrap_or_else(|| DateParts::from_system_time(SystemTime::now()));

    match template {
        SubfolderTemplate::None => base_dir.to_path_buf(),
        SubfolderTemplate::YearMonth => base_dir
            .join(format!("{:04}", date.year))
            .join(format!("{:02}", date.month)),
        SubfolderTemplate::YearMonthDay => base_dir
            .join(format!("{:04}", date.year))
            .join(format!("{:02}", date.month))
            .join(format!("{:02}", date.day)),
        SubfolderTemplate::CameraYearMonth => {
            let camera = exif_model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(device_name);
            base_dir
                .join(sanitize_segment(camera))
                .join(format!("{:04}-{:02}", date.year, date.month))
        }
    }
}

/// Build a full preview path (destination dir + example filename) for the Options popover.
pub fn preview_destination_path(
    base_dir: &Path,
    template: SubfolderTemplate,
    exif_date: Option<&str>,
    mtime: Option<SystemTime>,
    exif_model: Option<&str>,
    device_name: &str,
    sample_filename: &str,
) -> PathBuf {
    resolve_destination_dir(
        base_dir,
        template,
        exif_date,
        mtime,
        exif_model,
        device_name,
    )
    .join(sample_filename)
}

/// Stateless duplicate check: returns `true` when every file belonging to `item`
/// already exists in `dest_dir` with an identical byte size.
pub fn is_already_imported(item: &MediaItem, dest_dir: &Path) -> bool {
    item.all_files()
        .all(|file| file_exists_same_size(file, dest_dir))
}

fn file_exists_same_size(file: &MediaFile, dest_dir: &Path) -> bool {
    let target = dest_dir.join(&file.name);
    fs::metadata(target)
        .map(|m| m.is_file() && m.len() == file.size)
        .unwrap_or(false)
}

/// Compute non-colliding destination paths for every file in `item`, keeping
/// RAW+JPEG pairs and attached sidecars synchronized on the same suffix
/// (e.g., `DSC_0001_1.NEF`, `DSC_0001_1.JPG`, `DSC_0001_1.xmp`).
pub fn resolve_renamed_paths(dest_dir: &Path, item: &MediaItem) -> Vec<PathBuf> {
    let files: Vec<&MediaFile> = item.all_files().collect();

    let all_free = |paths: &[PathBuf]| paths.iter().all(|p| !p.exists());

    let unrenamed: Vec<PathBuf> = files.iter().map(|f| dest_dir.join(&f.name)).collect();
    if all_free(&unrenamed) {
        return unrenamed;
    }

    for suffix in 1u32.. {
        let candidates: Vec<PathBuf> = files
            .iter()
            .map(|f| {
                let ext = Path::new(&f.name).extension().and_then(|e| e.to_str());
                let new_name = match ext {
                    Some(e) => format!("{}_{}.{}", f.stem(), suffix, e),
                    None => format!("{}_{}", f.stem(), suffix),
                };
                dest_dir.join(new_name)
            })
            .collect();
        if all_free(&candidates) {
            return candidates;
        }
    }

    unrenamed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::FileKind;
    use std::time::Duration;
    use tempfile::TempDir;

    fn make_file(name: &str, size: u64) -> MediaFile {
        MediaFile {
            id: name.to_string(),
            parent_dir: "DCIM/100NZF".to_string(),
            name: name.to_string(),
            size,
            modified: None,
            path: None,
        }
    }

    #[test]
    fn resolves_all_four_templates_with_exif_and_fallbacks() {
        let base = Path::new("/photos");
        // 2026-12-31 12:00:00 local time
        let noon = 1_798_675_200 + 43_200;
        let mtime = UNIX_EPOCH + Duration::from_secs((noon - local_utc_offset(noon)) as u64);

        assert_eq!(
            resolve_destination_dir(
                base,
                SubfolderTemplate::None,
                Some("2025:04:09 12:00:00"),
                Some(mtime),
                Some("Nikon Zf"),
                "NIKON_ZF",
            ),
            PathBuf::from("/photos")
        );
        assert_eq!(
            resolve_destination_dir(
                base,
                SubfolderTemplate::YearMonth,
                Some("2025:04:09 12:00:00"),
                Some(mtime),
                None,
                "NIKON_ZF",
            ),
            PathBuf::from("/photos/2025/04")
        );
        assert_eq!(
            resolve_destination_dir(
                base,
                SubfolderTemplate::YearMonthDay,
                None,
                Some(mtime),
                None,
                "NIKON_ZF",
            ),
            PathBuf::from("/photos/2026/12/31")
        );
        assert_eq!(
            resolve_destination_dir(
                base,
                SubfolderTemplate::CameraYearMonth,
                Some("2025:04:09 12:00:00"),
                Some(mtime),
                Some("NIKON Z f"),
                "NIKON_ZF",
            ),
            PathBuf::from("/photos/NIKON_Z_f/2025-04")
        );
        // Falls back to device_name when EXIF model is missing.
        assert_eq!(
            resolve_destination_dir(
                base,
                SubfolderTemplate::CameraYearMonth,
                Some("2025:04:09 12:00:00"),
                Some(mtime),
                None,
                "XT4_CARD",
            ),
            PathBuf::from("/photos/XT4_CARD/2025-04")
        );
    }

    #[test]
    fn file_dates_use_the_local_time_zone() {
        // Child processes, because the time zone is read from the environment.
        const PROBE: &str = "OFFLOAD_TEST_LOCAL_DATE";
        // 2026-09-11 23:14:00 UTC, which is 09:14 on 12 September in Melbourne.
        let time = UNIX_EPOCH + Duration::from_secs(1_789_168_440);
        if let Ok(expected) = std::env::var(PROBE) {
            let date = DateParts::from_system_time(time);
            assert_eq!(date.day.to_string(), expected);
            return;
        }
        for (zone, day) in [("AEST-10", "12"), ("UTC0", "11"), ("PST8", "11")] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "templates::tests::file_dates_use_the_local_time_zone",
                ])
                .env("TZ", zone)
                .env(PROBE, day)
                .status()
                .unwrap();
            assert!(status.success(), "wrong date in {zone}");
        }
    }

    #[test]
    fn sanitizes_traversal_slashes_and_dots() {
        assert_eq!(sanitize_segment("../evil/cam\0:name.."), "evil_cam_name");
        assert_eq!(sanitize_segment("   ...   "), "Unknown");
        assert_eq!(sanitize_segment("Fujifilm X-T4"), "Fujifilm_X-T4");
    }

    #[test]
    fn stateless_already_imported_and_synchronized_rename() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path();

        let item = MediaItem {
            id: "1".into(),
            stem: "DSC_0001".into(),
            kind: FileKind::RawPlusJpeg,
            primary: make_file("DSC_0001.NEF", 5),
            paired_jpeg: Some(make_file("DSC_0001.JPG", 3)),
            sidecars: vec![make_file("DSC_0001.xmp", 2)],
            modified: None,
        };

        assert!(!is_already_imported(&item, dest));

        fs::write(dest.join("DSC_0001.NEF"), b"12345").unwrap();
        // Only one file present -> not yet fully imported.
        assert!(!is_already_imported(&item, dest));

        fs::write(dest.join("DSC_0001.JPG"), b"123").unwrap();
        fs::write(dest.join("DSC_0001.xmp"), b"12").unwrap();
        assert!(is_already_imported(&item, dest));

        // Wrong byte size -> treated as NOT already imported.
        fs::write(dest.join("DSC_0001.JPG"), b"1234").unwrap();
        assert!(!is_already_imported(&item, dest));

        // Rename keeps RAW, JPEG, and sidecar aligned on the same _1 suffix.
        let renamed = resolve_renamed_paths(dest, &item);
        assert_eq!(
            renamed,
            vec![
                dest.join("DSC_0001_1.NEF"),
                dest.join("DSC_0001_1.JPG"),
                dest.join("DSC_0001_1.xmp"),
            ]
        );

        // If _1.JPG already exists, entire unit jumps to _2.
        fs::write(dest.join("DSC_0001_1.JPG"), b"x").unwrap();
        let renamed2 = resolve_renamed_paths(dest, &item);
        assert_eq!(
            renamed2,
            vec![
                dest.join("DSC_0001_2.NEF"),
                dest.join("DSC_0001_2.JPG"),
                dest.join("DSC_0001_2.xmp"),
            ]
        );
    }
}
