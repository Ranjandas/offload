//! Native persistent `libgphoto2` backend for USB PTP/MTP cameras.
//!
//! Opens a single PTP session per camera port and keeps it alive across
//! directory listing, lazy preview thumbnail fetching, and file downloads —
//! matching the architecture used by macOS Image Capture, digiKam, and Shotwell.
//!
//! All browsing operations are strictly read-only. Full-file downloads stream
//! directly to disk via `gp_file_new_from_fd`, and previews are returned directly
//! from memory without spawning subprocesses or creating temporary files.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use crate::camera_gphoto::{DetectedCamera, is_usb_port};
use crate::device::{
    Device, DeviceInfo, DeviceKind, MediaFile, MediaItem, ScanOptions, group_media_files,
};
use crate::error::{OffloadError, Result};

#[repr(C)]
struct OffloadGpCamera {
    _private: [u8; 0],
}

type DetectCb = extern "C" fn(*const c_char, *const c_char, *mut c_void);
type FileCb = extern "C" fn(*const c_char, *const c_char, u64, i64, *mut c_void);

unsafe extern "C" {
    fn offload_gp_is_busy_error(rc: c_int) -> c_int;
    fn offload_gp_result_as_string(rc: c_int) -> *const c_char;
    fn offload_gp_autodetect(cb: DetectCb, user_data: *mut c_void) -> c_int;
    fn offload_gp_open(
        model: *const c_char,
        port: *const c_char,
        out_cam: *mut *mut OffloadGpCamera,
    ) -> c_int;
    fn offload_gp_close(cam: *mut OffloadGpCamera);
    fn offload_gp_list_files(
        cam: *mut OffloadGpCamera,
        cb: FileCb,
        user_data: *mut c_void,
    ) -> c_int;
    fn offload_gp_get_preview(
        cam: *mut OffloadGpCamera,
        folder: *const c_char,
        name: *const c_char,
        out_data: *mut *mut u8,
        out_len: *mut usize,
    ) -> c_int;
    fn offload_gp_free_buffer(ptr: *mut u8);
    fn offload_gp_get_file_to_path(
        cam: *mut OffloadGpCamera,
        folder: *const c_char,
        name: *const c_char,
        dest_path: *const c_char,
    ) -> c_int;
    fn offload_gp_delete_file(
        cam: *mut OffloadGpCamera,
        folder: *const c_char,
        name: *const c_char,
    ) -> c_int;
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn error_string(rc: c_int) -> String {
    let ptr = unsafe { offload_gp_result_as_string(rc) };
    if ptr.is_null() {
        format!("libgphoto2 error {rc}")
    } else {
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

fn map_gp_error(model: &str, rc: c_int) -> OffloadError {
    let msg = error_string(rc);
    let is_busy = unsafe { offload_gp_is_busy_error(rc) != 0 };
    if is_busy {
        OffloadError::DeviceBusy(format!(
            "{model} is locked by another application (close other apps and retry)"
        ))
    } else {
        OffloadError::Camera(format!("{model}: {msg}"))
    }
}

extern "C" fn on_detect_camera(model: *const c_char, port: *const c_char, user_data: *mut c_void) {
    if model.is_null() || port.is_null() || user_data.is_null() {
        return;
    }
    let out = unsafe { &mut *(user_data as *mut Vec<DetectedCamera>) };
    let model = unsafe { CStr::from_ptr(model) }
        .to_string_lossy()
        .into_owned();
    let port = unsafe { CStr::from_ptr(port) }
        .to_string_lossy()
        .into_owned();
    if !model.is_empty() && !port.is_empty() {
        out.push(DetectedCamera { model, port });
    }
}

extern "C" fn on_list_file(
    folder: *const c_char,
    name: *const c_char,
    size: u64,
    mtime: i64,
    user_data: *mut c_void,
) {
    if folder.is_null() || name.is_null() || user_data.is_null() {
        return;
    }
    let out = unsafe { &mut *(user_data as *mut Vec<MediaFile>) };
    let parent_dir = unsafe { CStr::from_ptr(folder) }
        .to_string_lossy()
        .into_owned();
    let name = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let modified = if mtime > 1_000_000_000 {
        Some(UNIX_EPOCH + Duration::from_secs(mtime as u64))
    } else {
        None
    };
    let id = if parent_dir.is_empty() || parent_dir == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", parent_dir.trim_end_matches('/'), name)
    };
    out.push(MediaFile {
        id,
        parent_dir,
        name,
        size,
        modified,
        path: None,
    });
}

/// Detect connected USB cameras directly via `libgphoto2` without spawning a CLI process.
pub fn detect_cameras_native() -> Result<Vec<DetectedCamera>> {
    let mut cameras: Vec<DetectedCamera> = Vec::new();
    let rc = unsafe {
        offload_gp_autodetect(
            on_detect_camera,
            (&mut cameras as *mut Vec<DetectedCamera>).cast(),
        )
    };
    if rc < 0 {
        return Err(OffloadError::Camera(error_string(rc)));
    }
    cameras.retain(|camera| is_usb_port(&camera.port));
    Ok(cameras)
}

struct SessionGuard(*mut OffloadGpCamera);

// Safety: access is strictly serialized behind `LibgphotoCamera::session` Mutex.
unsafe impl Send for SessionGuard {}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { offload_gp_close(self.0) };
            self.0 = std::ptr::null_mut();
        }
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

/// Persistent `libgphoto2` camera session implementing [`Device`].
pub struct LibgphotoCamera {
    info: DeviceInfo,
    model: String,
    port: String,
    session: Mutex<Option<SessionGuard>>,
}

impl LibgphotoCamera {
    pub fn new(model: impl Into<String>, port: impl Into<String>) -> Self {
        let model = model.into();
        let port = port.into();
        let info = DeviceInfo {
            id: format!("gphoto2:{port}"),
            name: model.clone(),
            model: Some(model.clone()),
            kind: DeviceKind::UsbCamera,
            root_path: None,
            total_bytes: None,
            available_bytes: None,
        };
        Self {
            info,
            model,
            port,
            session: Mutex::new(None),
        }
    }

    pub fn port(&self) -> &str {
        &self.port
    }

    /// Cleanly exit the PTP session and release the USB interface immediately.
    pub fn close(&self) {
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    fn ensure_open<'a>(&self, slot: &'a mut Option<SessionGuard>) -> Result<&'a mut SessionGuard> {
        if slot.is_none() {
            let model_c = CString::new(self.model.as_str())
                .map_err(|_| OffloadError::Camera("invalid camera model string".into()))?;
            let port_c = CString::new(self.port.as_str())
                .map_err(|_| OffloadError::Camera("invalid camera port string".into()))?;
            let mut raw: *mut OffloadGpCamera = std::ptr::null_mut();
            let rc = unsafe { offload_gp_open(model_c.as_ptr(), port_c.as_ptr(), &mut raw) };
            if rc < 0 || raw.is_null() {
                return Err(map_gp_error(&self.model, rc));
            }
            *slot = Some(SessionGuard(raw));
        }
        Ok(slot.as_mut().unwrap())
    }

    fn split_camera_path<'a>(&self, file: &'a MediaFile) -> (&'a str, &'a str) {
        if file.parent_dir.is_empty() {
            ("/", file.name.as_str())
        } else {
            (file.parent_dir.as_str(), file.name.as_str())
        }
    }

    fn temp_output_path(&self, name: &str) -> PathBuf {
        let safe_name = name.replace(['/', '\\'], "_");
        let pid = std::process::id();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("offload-gp-{pid}-{seq}-{safe_name}"))
    }

    /// Fetch the camera's embedded PTP preview JPEG directly into memory.
    pub fn get_thumbnail(&self, file: &MediaFile) -> Result<Vec<u8>> {
        let (folder, filename) = self.split_camera_path(file);
        let folder_c =
            CString::new(folder).map_err(|_| OffloadError::Camera("invalid folder path".into()))?;
        let name_c =
            CString::new(filename).map_err(|_| OffloadError::Camera("invalid filename".into()))?;

        let mut slot = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let handle = self.ensure_open(&mut slot)?.0;

        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut data_len: usize = 0;
        let rc = unsafe {
            offload_gp_get_preview(
                handle,
                folder_c.as_ptr(),
                name_c.as_ptr(),
                &mut data_ptr,
                &mut data_len,
            )
        };
        if rc < 0 {
            // Drop broken session immediately so subsequent calls fail fast or reconnect cleanly.
            *slot = None;
            return Err(map_gp_error(&self.model, rc));
        }
        if data_ptr.is_null() || data_len == 0 {
            return Err(OffloadError::Camera(format!(
                "{}: empty preview returned for {filename}",
                self.model
            )));
        }

        let bytes = unsafe { std::slice::from_raw_parts(data_ptr, data_len) }.to_vec();
        unsafe { offload_gp_free_buffer(data_ptr) };
        Ok(bytes)
    }
}

impl Device for LibgphotoCamera {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn list_media(&self, options: &ScanOptions) -> Result<Vec<MediaItem>> {
        let mut slot = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let handle = self.ensure_open(&mut slot)?.0;

        let mut files: Vec<MediaFile> = Vec::new();
        let rc = unsafe {
            offload_gp_list_files(
                handle,
                on_list_file,
                (&mut files as *mut Vec<MediaFile>).cast(),
            )
        };
        if rc < 0 {
            *slot = None;
            return Err(map_gp_error(&self.model, rc));
        }

        Ok(group_media_files(files, options.group_raw_jpeg))
    }

    fn open_read(&self, file: &MediaFile) -> Result<Box<dyn Read + Send>> {
        let (folder, filename) = self.split_camera_path(file);
        let folder_c =
            CString::new(folder).map_err(|_| OffloadError::Camera("invalid folder path".into()))?;
        let name_c =
            CString::new(filename).map_err(|_| OffloadError::Camera("invalid filename".into()))?;
        let tmp = self.temp_output_path(filename);
        let dest_c = CString::new(tmp.to_string_lossy().as_bytes())
            .map_err(|_| OffloadError::Camera("invalid temporary output path".into()))?;

        let rc = {
            let mut slot = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let handle = self.ensure_open(&mut slot)?.0;
            let rc = unsafe {
                offload_gp_get_file_to_path(
                    handle,
                    folder_c.as_ptr(),
                    name_c.as_ptr(),
                    dest_c.as_ptr(),
                )
            };
            if rc < 0 {
                *slot = None;
            }
            rc
        };

        if rc < 0 {
            let _ = fs::remove_file(&tmp);
            return Err(map_gp_error(&self.model, rc));
        }

        let handle = File::open(&tmp).map_err(|e| OffloadError::io(&tmp, e))?;
        Ok(Box::new(TempFileReader {
            file: handle,
            path: tmp,
        }))
    }

    fn delete_file(&self, file: &MediaFile) -> Result<()> {
        let (folder, filename) = self.split_camera_path(file);
        let folder_c =
            CString::new(folder).map_err(|_| OffloadError::Camera("invalid folder path".into()))?;
        let name_c =
            CString::new(filename).map_err(|_| OffloadError::Camera("invalid filename".into()))?;

        let mut slot = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let handle = self.ensure_open(&mut slot)?.0;
        let rc = unsafe { offload_gp_delete_file(handle, folder_c.as_ptr(), name_c.as_ptr()) };
        if rc < 0 {
            *slot = None;
            return Err(map_gp_error(&self.model, rc));
        }
        Ok(())
    }
}
