//! `gphoto2` CLI backend for USB PTP/MTP cameras (e.g., Nikon Zf, Fujifilm X-T4).
//!
//! All CLI execution is isolated behind [`CommandRunner`] so stdout/stderr
//! parsing, error handling, and RAW+JPEG pairing are fully unit-testable in CI
//! without physical camera hardware.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use crate::device::{
    Device, DeviceInfo, DeviceKind, MediaFile, MediaItem, ScanOptions, group_media_files,
};
use crate::error::{OffloadError, Result};

/// Captured output from executing an external command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Mockable command runner abstraction for `gphoto2`.
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput>;
}

/// Production command runner backed by `std::process::Command`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput> {
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|e| OffloadError::Camera(format!("failed to execute {program}: {e}")))?;
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// Camera discovered by `gphoto2 --auto-detect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedCamera {
    pub model: String,
    pub port: String,
}

/// Returns `true` when `gphoto2` stderr indicates the USB device is locked
/// (commonly by `gvfs-gphoto2` or another camera app).
pub fn is_camera_busy_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("could not claim the usb device")
        || lower.contains("device or resource busy")
        || lower.contains("could not lock the device")
        || lower.contains("usb device is busy")
        || lower.contains("ptp device busy")
}

fn map_gphoto_error(model: &str, stderr: &str) -> OffloadError {
    let msg = stderr.trim();
    if is_camera_busy_error(msg) {
        OffloadError::DeviceBusy(format!(
            "{model} is locked by another application (close other apps and retry)"
        ))
    } else if msg.is_empty() {
        OffloadError::Camera(format!("gphoto2 command failed for {model}"))
    } else {
        OffloadError::Camera(format!("{model}: {msg}"))
    }
}

/// Whether a gphoto2 port belongs to a camera connected by USB.
///
/// gphoto2 also reports every mounted volume with a `DCIM` folder as a "Mass Storage
/// Camera" on a `disk:` port. Those are already listed as storage devices.
pub(crate) fn is_usb_port(port: &str) -> bool {
    port.starts_with("usb:")
}

/// Parse stdout of `gphoto2 --auto-detect`.
pub fn parse_auto_detect(stdout: &str) -> Vec<DetectedCamera> {
    let mut cameras = Vec::new();
    let mut in_table = false;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("---") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        // Columns are separated by 2+ spaces: "<Model>          usb:001,004"
        if let Some((model, port)) = split_last_column(trimmed)
            && !model.is_empty()
            && !port.is_empty()
            && is_usb_port(port)
        {
            cameras.push(DetectedCamera {
                model: model.to_string(),
                port: port.to_string(),
            });
        }
    }

    cameras
}

fn split_last_column(line: &str) -> Option<(&str, &str)> {
    let idx = line.rfind("  ")?;
    let left = line[..idx].trim();
    let right = line[idx..].trim();
    Some((left, right))
}

/// Parse stdout of `gphoto2 --list-files`.
///
/// Example lines:
/// ```text
/// There are 2 files in folder '/store_00010001/DCIM/100NZF'.
/// #1     DSC_0401.NEF               rd 27053260 image/x-nikon-nef 1798675200
/// #2     DSC_0401.JPG               rd  8812340 image/jpeg        1798675200
/// ```
pub fn parse_list_files(stdout: &str) -> Vec<MediaFile> {
    let mut current_folder = String::new();
    let mut files = Vec::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("There are ")
            && let Some(idx) = rest.find("in folder '")
        {
            let after = &rest[idx + "in folder '".len()..];
            if let Some(end) = after.find('\'') {
                current_folder = after[..end].to_string();
            }
            continue;
        }
        if !trimmed.starts_with('#') {
            continue;
        }

        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let name = parts[1].to_string();
        // Size is normally column 3 (bytes or followed by a unit token like `KB`/`MB`/`GB`).
        // Support both `rd 27053260` and `rd 29262 KB`.
        let raw_size = parts[3].parse::<u64>().unwrap_or(0);
        let multiplier = match parts.get(4).map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("kb") => 1024,
            Some("mb") => 1024 * 1024,
            Some("gb") => 1024 * 1024 * 1024,
            _ => 1,
        };
        let size = raw_size.saturating_mul(multiplier);
        let modified = parts
            .last()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&secs| secs > 1_000_000_000)
            .map(|secs| UNIX_EPOCH + Duration::from_secs(secs));

        let id = if current_folder.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", current_folder.trim_end_matches('/'), name)
        };

        files.push(MediaFile {
            id,
            parent_dir: current_folder.clone(),
            name,
            size,
            modified,
            path: None,
        });
    }

    files
}

/// Detect connected USB cameras via `gphoto2 --auto-detect`.
pub fn detect_cameras(runner: &dyn CommandRunner) -> Result<Vec<DetectedCamera>> {
    let out = runner.run("gphoto2", &["--auto-detect"])?;
    if !out.success {
        return Err(OffloadError::Camera(out.stderr.trim().to_string()));
    }
    Ok(parse_auto_detect(&out.stdout))
}

/// `gphoto2 --get-thumbnail` prepends `thumb_` to the requested filename on disk
/// and prints `Saving file as <path>`. Resolve the actual written file path.
fn resolve_saved_thumbnail_path(stdout: &str, requested: &Path) -> PathBuf {
    for line in stdout.lines().rev() {
        if let Some(saved) = line.trim().strip_prefix("Saving file as ") {
            let path = PathBuf::from(saved.trim());
            if path.exists() {
                return path;
            }
        }
    }
    if let Some(name) = requested.file_name().and_then(|n| n.to_str()) {
        let prefixed = requested
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("thumb_{name}"));
        if prefixed.exists() {
            return prefixed;
        }
    }
    requested.to_path_buf()
}

fn thumbnail_prefixed_path(requested: &Path) -> Option<PathBuf> {
    let name = requested.file_name().and_then(|n| n.to_str())?;
    Some(
        requested
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("thumb_{name}")),
    )
}

/// `Device` implementation backed by the `gphoto2` CLI.
pub struct GphotoCamera {
    info: DeviceInfo,
    port: String,
    runner: Arc<dyn CommandRunner>,
    /// Serializes PTP CLI calls against this camera port (PTP is single-threaded).
    io_lock: Mutex<()>,
}

impl GphotoCamera {
    pub fn new(
        model: impl Into<String>,
        port: impl Into<String>,
        runner: Arc<dyn CommandRunner>,
    ) -> Self {
        let model = model.into();
        let port = port.into();
        let info = DeviceInfo {
            id: format!("gphoto2:{port}"),
            name: model.clone(),
            model: Some(model),
            kind: DeviceKind::UsbCamera,
            root_path: None,
            total_bytes: None,
            available_bytes: None,
        };
        Self {
            info,
            port,
            runner,
            io_lock: Mutex::new(()),
        }
    }

    pub fn port(&self) -> &str {
        &self.port
    }

    fn split_camera_path<'a>(&self, file: &'a MediaFile) -> (&'a str, &'a str) {
        if file.parent_dir.is_empty() {
            ("/", file.name.as_str())
        } else {
            (file.parent_dir.as_str(), file.name.as_str())
        }
    }

    fn temp_output_path(&self, prefix: &str, name: &str) -> PathBuf {
        let safe_name = name.replace(['/', '\\'], "_");
        let pid = std::process::id();
        std::env::temp_dir().join(format!("offload-{prefix}-{pid}-{safe_name}"))
    }

    /// Fetch the camera's PTP thumbnail bytes lazily for a single visible item.
    pub fn get_thumbnail(&self, file: &MediaFile) -> Result<Vec<u8>> {
        let (folder, filename) = self.split_camera_path(file);
        let tmp = self.temp_output_path("thumb", filename);
        let tmp_str = tmp.to_string_lossy().into_owned();
        let prefixed = thumbnail_prefixed_path(&tmp);

        let out = {
            let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.runner.run(
                "gphoto2",
                &[
                    "--port",
                    &self.port,
                    "--folder",
                    folder,
                    "--get-thumbnail",
                    filename,
                    "--filename",
                    &tmp_str,
                    "--force-overwrite",
                ],
            )?
        };

        if !out.success {
            let _ = fs::remove_file(&tmp);
            if let Some(p) = &prefixed {
                let _ = fs::remove_file(p);
            }
            return Err(map_gphoto_error(&self.info.name, &out.stderr));
        }

        let actual = resolve_saved_thumbnail_path(&out.stdout, &tmp);
        let bytes = fs::read(&actual).map_err(|e| OffloadError::io(&actual, e));
        let _ = fs::remove_file(&actual);
        let _ = fs::remove_file(&tmp);
        if let Some(p) = &prefixed {
            let _ = fs::remove_file(p);
        }
        bytes
    }
}

struct TempFileReader {
    file: File,
    path: PathBuf,
}

impl Read for TempFileReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(buf)
    }
}

impl Drop for TempFileReader {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Device for GphotoCamera {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn list_media(&self, options: &ScanOptions) -> Result<Vec<MediaItem>> {
        let out = {
            let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.runner
                .run("gphoto2", &["--port", &self.port, "--list-files"])?
        };
        if !out.success {
            return Err(map_gphoto_error(&self.info.name, &out.stderr));
        }
        let files = parse_list_files(&out.stdout);
        Ok(group_media_files(files, options.group_raw_jpeg))
    }

    fn open_read(&self, file: &MediaFile) -> Result<Box<dyn Read + Send>> {
        let (folder, filename) = self.split_camera_path(file);
        let tmp = self.temp_output_path("get", filename);
        let tmp_str = tmp.to_string_lossy().into_owned();

        let out = {
            let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.runner.run(
                "gphoto2",
                &[
                    "--port",
                    &self.port,
                    "--folder",
                    folder,
                    "--get-file",
                    filename,
                    "--filename",
                    &tmp_str,
                    "--force-overwrite",
                ],
            )?
        };

        if !out.success {
            let _ = fs::remove_file(&tmp);
            return Err(map_gphoto_error(&self.info.name, &out.stderr));
        }

        let handle = File::open(&tmp).map_err(|e| OffloadError::io(&tmp, e))?;
        Ok(Box::new(TempFileReader {
            file: handle,
            path: tmp,
        }))
    }

    fn delete_file(&self, file: &MediaFile) -> Result<()> {
        let (folder, filename) = self.split_camera_path(file);
        let out = {
            let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.runner.run(
                "gphoto2",
                &[
                    "--port",
                    &self.port,
                    "--folder",
                    folder,
                    "--delete-file",
                    filename,
                ],
            )?
        };
        if !out.success {
            return Err(map_gphoto_error(&self.info.name, &out.stderr));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::FileKind;
    use std::sync::Mutex;

    struct MockRunner {
        response: CommandOutput,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl MockRunner {
        fn ok(stdout: &str) -> Arc<Self> {
            Arc::new(Self {
                response: CommandOutput {
                    success: true,
                    stdout: stdout.to_string(),
                    stderr: String::new(),
                },
                calls: Mutex::new(Vec::new()),
            })
        }

        fn err(stderr: &str) -> Arc<Self> {
            Arc::new(Self {
                response: CommandOutput {
                    success: false,
                    stdout: String::new(),
                    stderr: stderr.to_string(),
                },
                calls: Mutex::new(Vec::new()),
            })
        }
    }

    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput> {
            let mut cmd = vec![program.to_string()];
            cmd.extend(args.iter().map(|s| s.to_string()));
            self.calls.lock().unwrap().push(cmd);
            Ok(self.response.clone())
        }
    }

    #[test]
    fn parses_auto_detect_for_nikon_zf_and_fuji_xt4() {
        let sample = "\
Model                          Port
----------------------------------------------------------
Nikon Zf                       usb:001,004
Fujifilm X-T4                  usb:001,007
";
        let runner = MockRunner::ok(sample);
        let cameras = detect_cameras(&*runner).unwrap();
        assert_eq!(
            cameras,
            vec![
                DetectedCamera {
                    model: "Nikon Zf".into(),
                    port: "usb:001,004".into(),
                },
                DetectedCamera {
                    model: "Fujifilm X-T4".into(),
                    port: "usb:001,007".into(),
                },
            ]
        );
    }

    #[test]
    fn auto_detect_ignores_mounted_memory_cards() {
        let sample = "\
Model                          Port
----------------------------------------------------------
Mass Storage Camera            disk:/run/media/user/64 GB Volume
Nikon Zf                       usb:001,004
";
        assert_eq!(
            parse_auto_detect(sample),
            vec![DetectedCamera {
                model: "Nikon Zf".into(),
                port: "usb:001,004".into(),
            }]
        );
    }

    #[test]
    fn parses_list_files_and_pairs_raw_jpeg_with_sidecars() {
        let sample = "\
There are 3 files in folder '/store_00010001/DCIM/100NZF'.
#1     DSC_0401.NEF               rd 27053260 image/x-nikon-nef 1798675200
#2     DSC_0401.JPG               rd  8812340 image/jpeg        1798675200
#3     DSC_0401.xmp               rd     4200 application/xml   1798675200
";
        let runner = MockRunner::ok(sample);
        let cam = GphotoCamera::new("Nikon Zf", "usb:001,004", runner);
        let items = cam.list_media(&ScanOptions::default()).unwrap();

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, FileKind::RawPlusJpeg);
        assert_eq!(items[0].primary.name, "DSC_0401.NEF");
        assert_eq!(items[0].paired_jpeg.as_ref().unwrap().name, "DSC_0401.JPG");
        assert_eq!(items[0].sidecars.len(), 1);
        assert_eq!(items[0].sidecars[0].name, "DSC_0401.xmp");
    }

    #[test]
    fn parses_real_nikon_zf_list_files_with_kb_units() {
        let sample = "\
There is no file in folder '/'.
There is no file in folder '/store_00010001'.
There is no file in folder '/store_00010001/DCIM'.
There are 1038 files in folder '/store_00010001/DCIM/101NCZ_F'.
#1     DSC_7457.JPG               rd 13396 KB 6048x4032 image/jpeg 1797659407
#2     DSC_7457.NEF               rd 29262 KB application/x-unknown 1797659407
";
        let files = parse_list_files(sample);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].size, 13396 * 1024);
        assert_eq!(files[1].size, 29262 * 1024);
        assert_eq!(files[0].parent_dir, "/store_00010001/DCIM/101NCZ_F");
    }

    #[test]
    fn resolves_thumb_prefixed_output_file() {
        struct ThumbWriterRunner;
        impl CommandRunner for ThumbWriterRunner {
            fn run(&self, _program: &str, args: &[&str]) -> Result<CommandOutput> {
                let idx = args.iter().position(|a| *a == "--filename").unwrap();
                let requested = PathBuf::from(args[idx + 1]);
                let actual = thumbnail_prefixed_path(&requested).unwrap();
                fs::write(&actual, b"jpeg-thumb").unwrap();
                Ok(CommandOutput {
                    success: true,
                    stdout: format!("Saving file as {}\n", actual.display()),
                    stderr: String::new(),
                })
            }
        }

        let cam = GphotoCamera::new("Nikon Zf", "usb:003,022", Arc::new(ThumbWriterRunner));
        let file = MediaFile {
            id: "/store_00010001/DCIM/101NCZ_F/DSC_7457.JPG".into(),
            parent_dir: "/store_00010001/DCIM/101NCZ_F".into(),
            name: "DSC_7457.JPG".into(),
            size: 13396 * 1024,
            modified: None,
            path: None,
        };
        let bytes = cam.get_thumbnail(&file).unwrap();
        assert_eq!(bytes, b"jpeg-thumb");
    }

    #[test]
    fn detects_gvfs_usb_lock_as_device_busy() {
        let stderr = "An error occurred in the io-library ('Could not claim the USB device'): Could not claim interface 0 (Device or resource busy).";
        let runner = MockRunner::err(stderr);
        let cam = GphotoCamera::new("Nikon Zf", "usb:001,004", runner);

        match cam.list_media(&ScanOptions::default()) {
            Err(OffloadError::DeviceBusy(msg)) => assert!(msg.contains("Nikon Zf")),
            other => panic!("expected DeviceBusy, got {other:?}"),
        }
    }

    #[test]
    fn delete_file_invokes_expected_gphoto2_args() {
        let runner = MockRunner::ok("");
        let dyn_runner: Arc<dyn CommandRunner> = runner.clone();
        let cam = GphotoCamera::new("Fujifilm X-T4", "usb:001,007", dyn_runner);
        let file = MediaFile {
            id: "/store_00010001/DCIM/100_FUJI/DSCF2011.RAF".into(),
            parent_dir: "/store_00010001/DCIM/100_FUJI".into(),
            name: "DSCF2011.RAF".into(),
            size: 32_000_000,
            modified: None,
            path: None,
        };

        cam.delete_file(&file).unwrap();
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0],
            vec![
                "gphoto2",
                "--port",
                "usb:001,007",
                "--folder",
                "/store_00010001/DCIM/100_FUJI",
                "--delete-file",
                "DSCF2011.RAF",
            ]
        );
    }
}
