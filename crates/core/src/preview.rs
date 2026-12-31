//! Pure-Rust, seek-based embedded JPEG preview and EXIF metadata extractor.
//!
//! Hard constraint: never performs full RAW sensor decoding and never buffers
//! entire RAW files into memory. Only header/IFD records and the embedded JPEG
//! byte range are read via seeking.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::{OffloadError, Result};

const RAF_MAGIC: &[u8; 16] = b"FUJIFILMCCD-RAW ";
const RAF_JPEG_OFFSET_POS: u64 = 0x54;
const JPEG_SOI: [u8; 2] = [0xFF, 0xD8];
const EXIF_HEADER: &[u8; 6] = b"Exif\0\0";

/// Maximum embedded preview size we are willing to allocate (16 MiB).
const MAX_PREVIEW_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum size for a single EXIF APP1 metadata segment (1 MiB).
const MAX_APP1_BYTES: usize = 1024 * 1024;
/// Safety caps against corrupt or cyclic TIFF IFD structures.
const MAX_IFD_DEPTH: usize = 4;
const MAX_IFD_ENTRIES: u16 = 256;
const MAX_SUBIFDS: usize = 16;
const MAX_ASCII_BYTES: u32 = 256;

// TIFF / EXIF tags.
const TAG_COMPRESSION: u16 = 0x0103;
const TAG_MODEL: u16 = 0x0110;
const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_ORIENTATION: u16 = 0x0112;
const TAG_STRIP_BYTE_COUNTS: u16 = 0x0117;
const TAG_DATE_TIME: u16 = 0x0132;
const TAG_SUB_IFDS: u16 = 0x014A;
const TAG_JPEG_INTERCHANGE_FORMAT: u16 = 0x0201;
const TAG_JPEG_INTERCHANGE_FORMAT_LENGTH: u16 = 0x0202;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_DATE_TIME_ORIGINAL: u16 = 0x9003;

// TIFF field types.
const TYPE_BYTE: u16 = 1;
const TYPE_ASCII: u16 = 2;
const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;
const TYPE_IFD: u16 = 13;

/// Basic EXIF metadata extracted for thumbnail rotation and folder templates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageMetadata {
    /// EXIF Orientation tag (`1..=8`).
    pub orientation: Option<u16>,
    /// EXIF `DateTimeOriginal` (or fallback `DateTime`), e.g. `"2026:12:31 07:14:22"`.
    pub date_time_original: Option<String>,
    /// Trimmed camera model string (EXIF tag `Model`).
    pub camera_model: Option<String>,
}

/// Extracted preview payload for a media file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    Jpeg {
        bytes: Vec<u8>,
        metadata: ImageMetadata,
    },
    VideoPlaceholder,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn read_u16(self, bytes: [u8; 2]) -> u16 {
        match self {
            Endian::Little => u16::from_le_bytes(bytes),
            Endian::Big => u16::from_be_bytes(bytes),
        }
    }

    fn read_u32(self, bytes: [u8; 4]) -> u32 {
        match self {
            Endian::Little => u32::from_le_bytes(bytes),
            Endian::Big => u32::from_be_bytes(bytes),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct JpegCandidate {
    offset: u64,
    length: u64,
}

#[derive(Debug, Default)]
struct TiffScanResult {
    metadata: ImageMetadata,
    best_jpeg: Option<JpegCandidate>,
}

impl TiffScanResult {
    fn consider_candidate(&mut self, offset: u64, length: u64) {
        if length == 0 || length > MAX_PREVIEW_BYTES {
            return;
        }
        let replace = match self.best_jpeg {
            None => true,
            Some(prev) => length > prev.length,
        };
        if replace {
            self.best_jpeg = Some(JpegCandidate { offset, length });
        }
    }
}

fn read_exact_at<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    buf: &mut [u8],
    path: &Path,
) -> Result<()> {
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|e| OffloadError::io(path, e))?;
    reader
        .read_exact(buf)
        .map_err(|e| OffloadError::io(path, e))
}

fn stream_len<R: Seek>(reader: &mut R, path: &Path) -> Result<u64> {
    reader
        .seek(SeekFrom::End(0))
        .map_err(|e| OffloadError::io(path, e))
}

fn read_range_checked<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    offset: u64,
    length: u64,
    path: &Path,
) -> Result<Vec<u8>> {
    if length == 0 || length > MAX_PREVIEW_BYTES {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: format!("embedded preview length out of bounds: {length}"),
        });
    }
    let end = offset
        .checked_add(length)
        .ok_or_else(|| OffloadError::Preview {
            path: path.to_path_buf(),
            reason: "embedded preview offset overflow".into(),
        })?;
    if end > file_len {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: format!(
                "embedded preview range [{offset}..{end}) exceeds file length {file_len}"
            ),
        });
    }

    let mut buf = vec![0u8; length as usize];
    read_exact_at(reader, offset, &mut buf, path)?;
    Ok(buf)
}

fn validate_jpeg(bytes: &[u8], path: &Path) -> Result<()> {
    if bytes.len() < 2 || bytes[0..2] != JPEG_SOI {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: "embedded preview does not start with JPEG SOI marker".into(),
        });
    }
    Ok(())
}

fn is_video_ext(ext: &str) -> bool {
    matches!(
        ext,
        "mov" | "mp4" | "m4v" | "mts" | "m2ts" | "avi" | "mkv" | "insv"
    )
}

fn is_tiff_ext(ext: &str) -> bool {
    matches!(
        ext,
        "nef"
            | "nrw"
            | "arw"
            | "srf"
            | "sr2"
            | "cr2"
            | "dng"
            | "orf"
            | "rw2"
            | "pef"
            | "srw"
            | "tif"
            | "tiff"
    )
}

/// Extract an embedded JPEG preview and basic EXIF metadata from a file on disk.
pub fn extract_preview(path: &Path) -> Result<Preview> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if is_video_ext(&ext) {
        return Ok(Preview::VideoPlaceholder);
    }

    let file = File::open(path).map_err(|e| OffloadError::io(path, e))?;
    let mut reader = BufReader::new(file);
    extract_preview_from_reader(&mut reader, &ext, path)
}

/// Extract only EXIF metadata (`orientation`, `date_time_original`, `camera_model`)
/// without reading the embedded preview payload when possible.
pub fn extract_metadata(path: &Path) -> Result<ImageMetadata> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if is_video_ext(&ext) {
        return Ok(ImageMetadata::default());
    }

    let file = File::open(path).map_err(|e| OffloadError::io(path, e))?;
    let mut reader = BufReader::new(file);
    extract_metadata_from_reader(&mut reader, &ext, path)
}

/// Extract an embedded JPEG preview from any `Read + Seek` stream.
pub fn extract_preview_from_reader<R: Read + Seek>(
    reader: &mut R,
    extension_lower: &str,
    path_for_err: &Path,
) -> Result<Preview> {
    if is_video_ext(extension_lower) {
        return Ok(Preview::VideoPlaceholder);
    }

    if extension_lower == "raf" {
        return extract_raf_preview(reader, path_for_err);
    }

    if is_tiff_ext(extension_lower) {
        return extract_tiff_preview(reader, path_for_err);
    }

    if matches!(extension_lower, "jpg" | "jpeg") {
        return extract_jpeg_preview(reader, path_for_err);
    }

    Ok(Preview::Unsupported)
}

/// Extract EXIF metadata from any `Read + Seek` stream.
pub fn extract_metadata_from_reader<R: Read + Seek>(
    reader: &mut R,
    extension_lower: &str,
    path_for_err: &Path,
) -> Result<ImageMetadata> {
    if is_video_ext(extension_lower) {
        return Ok(ImageMetadata::default());
    }

    if extension_lower == "raf" {
        let preview = extract_raf_preview(reader, path_for_err)?;
        return Ok(match preview {
            Preview::Jpeg { metadata, .. } => metadata,
            _ => ImageMetadata::default(),
        });
    }

    if is_tiff_ext(extension_lower) {
        let file_len = stream_len(reader, path_for_err)?;
        let scan = parse_tiff_stream(reader, 0, file_len, path_for_err)?;
        return Ok(scan.metadata);
    }

    if matches!(extension_lower, "jpg" | "jpeg") {
        let file_len = stream_len(reader, path_for_err)?;
        return Ok(parse_jpeg_exif_metadata(reader, file_len, path_for_err)?.metadata());
    }

    Ok(ImageMetadata::default())
}

fn extract_raf_preview<R: Read + Seek>(reader: &mut R, path: &Path) -> Result<Preview> {
    let file_len = stream_len(reader, path)?;
    if file_len < RAF_JPEG_OFFSET_POS + 8 {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: "RAF file too small to contain header".into(),
        });
    }

    let mut magic = [0u8; 16];
    read_exact_at(reader, 0, &mut magic, path)?;
    if &magic != RAF_MAGIC {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: "invalid RAF magic header".into(),
        });
    }

    let mut offset_len = [0u8; 8];
    read_exact_at(reader, RAF_JPEG_OFFSET_POS, &mut offset_len, path)?;
    let jpeg_offset =
        u32::from_be_bytes([offset_len[0], offset_len[1], offset_len[2], offset_len[3]]) as u64;
    let jpeg_length =
        u32::from_be_bytes([offset_len[4], offset_len[5], offset_len[6], offset_len[7]]) as u64;

    let bytes = read_range_checked(reader, file_len, jpeg_offset, jpeg_length, path)?;
    validate_jpeg(&bytes, path)?;

    let mut cursor = Cursor::new(&bytes);
    let metadata = parse_jpeg_exif_metadata(&mut cursor, bytes.len() as u64, path)
        .map(|s| s.metadata())
        .unwrap_or_default();

    Ok(Preview::Jpeg { bytes, metadata })
}

fn extract_tiff_preview<R: Read + Seek>(reader: &mut R, path: &Path) -> Result<Preview> {
    let file_len = stream_len(reader, path)?;
    let scan = parse_tiff_stream(reader, 0, file_len, path)?;

    let candidate = scan.best_jpeg.ok_or_else(|| OffloadError::Preview {
        path: path.to_path_buf(),
        reason: "no embedded JPEG preview found in TIFF/RAW IFDs".into(),
    })?;

    let bytes = read_range_checked(reader, file_len, candidate.offset, candidate.length, path)?;
    validate_jpeg(&bytes, path)?;

    Ok(Preview::Jpeg {
        bytes,
        metadata: scan.metadata,
    })
}

fn extract_jpeg_preview<R: Read + Seek>(reader: &mut R, path: &Path) -> Result<Preview> {
    let file_len = stream_len(reader, path)?;
    let exif = parse_jpeg_exif_metadata(reader, file_len, path).unwrap_or_default();

    if let (Some(app1_tiff_base), Some(cand)) = (exif.tiff_base, exif.scan.best_jpeg) {
        let abs_offset =
            app1_tiff_base
                .checked_add(cand.offset)
                .ok_or_else(|| OffloadError::Preview {
                    path: path.to_path_buf(),
                    reason: "EXIF thumbnail offset overflow".into(),
                })?;
        if let Ok(bytes) = read_range_checked(reader, file_len, abs_offset, cand.length, path)
            && validate_jpeg(&bytes, path).is_ok()
        {
            return Ok(Preview::Jpeg {
                bytes,
                metadata: exif.scan.metadata,
            });
        }
    }

    // Fallback: return the JPEG file itself (bounded by MAX_PREVIEW_BYTES).
    let bytes = read_range_checked(reader, file_len, 0, file_len, path)?;
    validate_jpeg(&bytes, path)?;
    Ok(Preview::Jpeg {
        bytes,
        metadata: exif.scan.metadata,
    })
}

#[derive(Debug, Default)]
struct JpegExifScan {
    tiff_base: Option<u64>,
    scan: TiffScanResult,
}

impl JpegExifScan {
    fn metadata(self) -> ImageMetadata {
        self.scan.metadata
    }
}

fn parse_jpeg_exif_metadata<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    path: &Path,
) -> Result<JpegExifScan> {
    if file_len < 4 {
        return Ok(JpegExifScan::default());
    }

    let mut soi = [0u8; 2];
    read_exact_at(reader, 0, &mut soi, path)?;
    if soi != JPEG_SOI {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: "invalid JPEG SOI marker".into(),
        });
    }

    let mut pos = 2u64;
    while pos + 4 <= file_len {
        let mut marker = [0u8; 2];
        read_exact_at(reader, pos, &mut marker, path)?;
        if marker[0] != 0xFF {
            break;
        }
        // Skip fill bytes (0xFF).
        let mut m = marker[1];
        while m == 0xFF && pos + 2 < file_len {
            pos += 1;
            let mut b = [0u8; 1];
            read_exact_at(reader, pos + 1, &mut b, path)?;
            m = b[0];
        }

        // Start of Scan (0xDA) or End of Image (0xD9): stop scanning metadata segments.
        if m == 0xDA || m == 0xD9 || m == 0x00 {
            break;
        }
        // Standalone markers without length.
        if (0xD0..=0xD7).contains(&m) || m == 0x01 {
            pos += 2;
            continue;
        }

        let mut len_bytes = [0u8; 2];
        if read_exact_at(reader, pos + 2, &mut len_bytes, path).is_err() {
            break;
        }
        let seg_len = u16::from_be_bytes(len_bytes) as u64;
        if seg_len < 2 || pos + 2 + seg_len > file_len {
            break;
        }

        // APP1 (0xFFE1) may contain Exif\0\0 + TIFF header.
        if m == 0xE1 && seg_len >= 2 + EXIF_HEADER.len() as u64 {
            let payload_len = (seg_len - 2) as usize;
            if payload_len <= MAX_APP1_BYTES {
                let mut hdr = [0u8; 6];
                read_exact_at(reader, pos + 4, &mut hdr, path)?;
                if &hdr == EXIF_HEADER {
                    let tiff_base = pos + 4 + EXIF_HEADER.len() as u64;
                    let tiff_end = pos + 2 + seg_len;
                    if let Ok(scan) = parse_tiff_stream(reader, tiff_base, tiff_end, path) {
                        return Ok(JpegExifScan {
                            tiff_base: Some(tiff_base),
                            scan,
                        });
                    }
                }
            }
        }

        pos += 2 + seg_len;
    }

    Ok(JpegExifScan::default())
}

fn parse_tiff_stream<R: Read + Seek>(
    reader: &mut R,
    base: u64,
    end: u64,
    path: &Path,
) -> Result<TiffScanResult> {
    if end.saturating_sub(base) < 8 {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: "TIFF header too small".into(),
        });
    }

    let mut header = [0u8; 8];
    read_exact_at(reader, base, &mut header, path)?;

    let endian = match &header[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => {
            return Err(OffloadError::Preview {
                path: path.to_path_buf(),
                reason: "invalid TIFF byte-order marker".into(),
            });
        }
    };

    let magic = endian.read_u16([header[2], header[3]]);
    // 42 is standard TIFF; 0x0055 is Olympus ORF.
    if magic != 42 && magic != 0x0055 {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: format!("unexpected TIFF magic number: {magic}"),
        });
    }

    let first_ifd = endian.read_u32([header[4], header[5], header[6], header[7]]) as u64;
    let mut result = TiffScanResult::default();
    let mut visited = HashSet::new();

    if first_ifd != 0 {
        walk_ifd(
            reader,
            base,
            end,
            endian,
            first_ifd,
            0,
            &mut visited,
            &mut result,
            path,
        )?;
    }

    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn walk_ifd<R: Read + Seek>(
    reader: &mut R,
    base: u64,
    end: u64,
    endian: Endian,
    ifd_rel: u64,
    depth: usize,
    visited: &mut HashSet<u64>,
    result: &mut TiffScanResult,
    path: &Path,
) -> Result<()> {
    if depth > MAX_IFD_DEPTH || !visited.insert(ifd_rel) {
        return Ok(());
    }

    let ifd_abs = match base.checked_add(ifd_rel) {
        Some(v) if v + 2 <= end => v,
        _ => return Ok(()),
    };

    let mut count_bytes = [0u8; 2];
    read_exact_at(reader, ifd_abs, &mut count_bytes, path)?;
    let count = endian.read_u16(count_bytes).min(MAX_IFD_ENTRIES);

    let entries_start = ifd_abs + 2;
    let entries_end = entries_start.saturating_add(count as u64 * 12);
    if entries_end > end {
        return Err(OffloadError::Preview {
            path: path.to_path_buf(),
            reason: "truncated TIFF IFD entry table".into(),
        });
    }

    let mut jpeg_offset: Option<u64> = None;
    let mut jpeg_length: Option<u64> = None;
    let mut strip_offset: Option<u64> = None;
    let mut strip_length: Option<u64> = None;
    let mut compression: Option<u16> = None;
    let mut sub_ifds: Vec<u64> = Vec::new();
    let mut exif_ifd: Option<u64> = None;
    let mut fallback_datetime: Option<String> = None;

    for i in 0..count as u64 {
        let mut entry = [0u8; 12];
        read_exact_at(reader, entries_start + i * 12, &mut entry, path)?;
        let tag = endian.read_u16([entry[0], entry[1]]);
        let field_type = endian.read_u16([entry[2], entry[3]]);
        let field_count = endian.read_u32([entry[4], entry[5], entry[6], entry[7]]);
        let value_raw = [entry[8], entry[9], entry[10], entry[11]];

        match tag {
            TAG_ORIENTATION if result.metadata.orientation.is_none() => {
                if field_type == TYPE_SHORT && field_count >= 1 {
                    let orient = endian.read_u16([value_raw[0], value_raw[1]]);
                    if (1..=8).contains(&orient) {
                        result.metadata.orientation = Some(orient);
                    }
                }
            }
            TAG_MODEL if result.metadata.camera_model.is_none() => {
                if field_type == TYPE_ASCII
                    && field_count > 0
                    && field_count <= MAX_ASCII_BYTES
                    && let Some(s) =
                        read_ascii_value(reader, base, end, value_raw, endian, field_count, path)
                {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        result.metadata.camera_model = Some(trimmed.to_string());
                    }
                }
            }
            TAG_DATE_TIME_ORIGINAL if result.metadata.date_time_original.is_none() => {
                if field_type == TYPE_ASCII
                    && field_count > 0
                    && field_count <= MAX_ASCII_BYTES
                    && let Some(s) =
                        read_ascii_value(reader, base, end, value_raw, endian, field_count, path)
                {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        result.metadata.date_time_original = Some(trimmed.to_string());
                    }
                }
            }
            TAG_DATE_TIME if fallback_datetime.is_none() => {
                if field_type == TYPE_ASCII
                    && field_count > 0
                    && field_count <= MAX_ASCII_BYTES
                    && let Some(s) =
                        read_ascii_value(reader, base, end, value_raw, endian, field_count, path)
                {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        fallback_datetime = Some(trimmed.to_string());
                    }
                }
            }
            TAG_COMPRESSION => {
                if field_type == TYPE_SHORT && field_count >= 1 {
                    compression = Some(endian.read_u16([value_raw[0], value_raw[1]]));
                }
            }
            TAG_JPEG_INTERCHANGE_FORMAT => {
                jpeg_offset =
                    read_single_u32(field_type, field_count, value_raw, endian).map(u64::from);
            }
            TAG_JPEG_INTERCHANGE_FORMAT_LENGTH => {
                jpeg_length =
                    read_single_u32(field_type, field_count, value_raw, endian).map(u64::from);
            }
            TAG_STRIP_OFFSETS if field_count == 1 => {
                strip_offset =
                    read_single_u32(field_type, field_count, value_raw, endian).map(u64::from);
            }
            TAG_STRIP_BYTE_COUNTS if field_count == 1 => {
                strip_length =
                    read_single_u32(field_type, field_count, value_raw, endian).map(u64::from);
            }
            TAG_EXIF_IFD => {
                exif_ifd =
                    read_single_u32(field_type, field_count, value_raw, endian).map(u64::from);
            }
            TAG_SUB_IFDS if field_type == TYPE_LONG || field_type == TYPE_IFD => {
                let n = (field_count as usize).min(MAX_SUBIFDS);
                if n == 1 {
                    sub_ifds.push(endian.read_u32(value_raw) as u64);
                } else if n > 1 {
                    let arr_rel = endian.read_u32(value_raw) as u64;
                    if let Some(arr_abs) = base.checked_add(arr_rel) {
                        let arr_bytes = n * 4;
                        if arr_abs + arr_bytes as u64 <= end {
                            let mut buf = vec![0u8; arr_bytes];
                            if read_exact_at(reader, arr_abs, &mut buf, path).is_ok() {
                                for chunk in buf.as_chunks::<4>().0 {
                                    sub_ifds.push(endian.read_u32(*chunk) as u64);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if let (Some(off), Some(len)) = (jpeg_offset, jpeg_length) {
        result.consider_candidate(off, len);
    } else if matches!(compression, Some(6 | 7))
        && let (Some(off), Some(len)) = (strip_offset, strip_length)
    {
        result.consider_candidate(off, len);
    }

    // Read next IFD pointer before recursing so we preserve the original offset order.
    let next_ifd = if entries_end + 4 <= end {
        let mut next_bytes = [0u8; 4];
        read_exact_at(reader, entries_end, &mut next_bytes, path)?;
        endian.read_u32(next_bytes) as u64
    } else {
        0
    };

    if let Some(exif_rel) = exif_ifd {
        let _ = walk_ifd(
            reader,
            base,
            end,
            endian,
            exif_rel,
            depth + 1,
            visited,
            result,
            path,
        );
    }

    if result.metadata.date_time_original.is_none() {
        result.metadata.date_time_original = fallback_datetime;
    }

    for sub_rel in sub_ifds {
        if sub_rel != 0 {
            let _ = walk_ifd(
                reader,
                base,
                end,
                endian,
                sub_rel,
                depth + 1,
                visited,
                result,
                path,
            );
        }
    }

    if next_ifd != 0 {
        let _ = walk_ifd(
            reader,
            base,
            end,
            endian,
            next_ifd,
            depth + 1,
            visited,
            result,
            path,
        );
    }

    Ok(())
}

fn read_single_u32(field_type: u16, count: u32, raw: [u8; 4], endian: Endian) -> Option<u32> {
    if count < 1 {
        return None;
    }
    match field_type {
        TYPE_BYTE => Some(raw[0] as u32),
        TYPE_SHORT => Some(endian.read_u16([raw[0], raw[1]]) as u32),
        TYPE_LONG | TYPE_IFD => Some(endian.read_u32(raw)),
        _ => None,
    }
}

fn read_ascii_value<R: Read + Seek>(
    reader: &mut R,
    base: u64,
    end: u64,
    raw: [u8; 4],
    endian: Endian,
    count: u32,
    path: &Path,
) -> Option<String> {
    let bytes = if count <= 4 {
        raw[..count as usize].to_vec()
    } else {
        let rel = endian.read_u32(raw) as u64;
        let abs = base.checked_add(rel)?;
        if abs.checked_add(count as u64)? > end {
            return None;
        }
        let mut buf = vec![0u8; count as usize];
        read_exact_at(reader, abs, &mut buf, path).ok()?;
        buf
    };

    let nul_trimmed = bytes.split(|&b| b == 0).next().unwrap_or(&bytes);
    Some(String::from_utf8_lossy(nul_trimmed).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid JPEG containing an APP1 EXIF segment with
    /// Model, Orientation, and DateTimeOriginal.
    fn make_synthetic_jpeg(model: &str, orientation: u16, datetime: &str) -> Vec<u8> {
        let mut tiff = Vec::new();
        // Little-endian TIFF header
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset

        let model_bytes = format!("{model}\0").into_bytes();
        let dt_bytes = format!("{datetime}\0").into_bytes();

        // IFD0: 3 entries (Model, Orientation, ExifIFD) at offset 8
        let ifd0_count = 3u16;
        let ifd0_size = 2 + ifd0_count as u32 * 12 + 4;
        let model_offset = 8 + ifd0_size;
        let exif_ifd_offset = model_offset + model_bytes.len() as u32;
        let dt_offset = exif_ifd_offset + (2 + 12 + 4);

        tiff.extend_from_slice(&ifd0_count.to_le_bytes());
        // Model (0x0110)
        tiff.extend_from_slice(&TAG_MODEL.to_le_bytes());
        tiff.extend_from_slice(&TYPE_ASCII.to_le_bytes());
        tiff.extend_from_slice(&(model_bytes.len() as u32).to_le_bytes());
        tiff.extend_from_slice(&model_offset.to_le_bytes());
        // Orientation (0x0112)
        tiff.extend_from_slice(&TAG_ORIENTATION.to_le_bytes());
        tiff.extend_from_slice(&TYPE_SHORT.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&[0u8; 2]);
        // ExifIFD (0x8769)
        tiff.extend_from_slice(&TAG_EXIF_IFD.to_le_bytes());
        tiff.extend_from_slice(&TYPE_LONG.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&exif_ifd_offset.to_le_bytes());
        // Next IFD = 0
        tiff.extend_from_slice(&0u32.to_le_bytes());

        // Model string bytes
        tiff.extend_from_slice(&model_bytes);

        // ExifIFD: 1 entry (DateTimeOriginal)
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&TAG_DATE_TIME_ORIGINAL.to_le_bytes());
        tiff.extend_from_slice(&TYPE_ASCII.to_le_bytes());
        tiff.extend_from_slice(&(dt_bytes.len() as u32).to_le_bytes());
        tiff.extend_from_slice(&dt_offset.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());

        // DateTimeOriginal bytes
        tiff.extend_from_slice(&dt_bytes);

        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&JPEG_SOI);
        jpeg.extend_from_slice(&[0xFF, 0xE1]);
        let seg_len = (2 + EXIF_HEADER.len() + tiff.len()) as u16;
        jpeg.extend_from_slice(&seg_len.to_be_bytes());
        jpeg.extend_from_slice(EXIF_HEADER);
        jpeg.extend_from_slice(&tiff);
        // End of Image
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    #[test]
    fn extracts_raf_embedded_jpeg_and_metadata() {
        let embedded = make_synthetic_jpeg("X-T4", 6, "2026:12:30 17:08:11");
        let jpeg_offset = 0x80u32;
        let mut raf = vec![0u8; jpeg_offset as usize];
        raf[..16].copy_from_slice(RAF_MAGIC);
        raf[0x54..0x58].copy_from_slice(&jpeg_offset.to_be_bytes());
        raf[0x58..0x5C].copy_from_slice(&(embedded.len() as u32).to_be_bytes());
        raf.extend_from_slice(&embedded);
        // Trailing raw sensor bytes should not be returned in preview.
        raf.extend_from_slice(&[0xAA; 128]);

        let mut cursor = Cursor::new(raf);
        let preview =
            extract_preview_from_reader(&mut cursor, "raf", Path::new("DSCF2011.RAF")).unwrap();

        match preview {
            Preview::Jpeg { bytes, metadata } => {
                assert_eq!(bytes, embedded);
                assert_eq!(metadata.camera_model.as_deref(), Some("X-T4"));
                assert_eq!(metadata.orientation, Some(6));
                assert_eq!(
                    metadata.date_time_original.as_deref(),
                    Some("2026:12:30 17:08:11")
                );
            }
            other => panic!("expected Preview::Jpeg, got {other:?}"),
        }
    }

    #[test]
    fn extracts_largest_jpeg_from_nef_subifds() {
        let small_thumb = [0xFF, 0xD8, 0xFF, 0xD9];
        let large_preview = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02, 0xFF, 0xD9];
        let model = b"NIKON Z f\0";
        let dt = b"2026:12:31 07:14:00\0";

        let mut nef = Vec::new();
        // Little-endian TIFF header
        nef.extend_from_slice(b"II");
        nef.extend_from_slice(&42u16.to_le_bytes());
        nef.extend_from_slice(&8u32.to_le_bytes());

        // Layout:
        // IFD0 at 8: 4 entries (Model, Orientation, SubIFDs, ExifIFD) -> 2 + 48 + 4 = 54 bytes
        let ifd0_size = 2 + 4 * 12 + 4;
        let model_off = 8 + ifd0_size;
        let subifd_off = model_off + model.len() as u32;
        let subifd_size = 2 + 2 * 12 + 4;
        let exif_off = subifd_off + subifd_size;
        let exif_size = 2 + 12 + 4;
        let dt_off = exif_off + exif_size;
        let ifd1_off = dt_off + dt.len() as u32;
        let ifd1_size = 2 + 2 * 12 + 4;
        let small_off = ifd1_off + ifd1_size;
        let large_off = small_off + small_thumb.len() as u32;

        // IFD0
        nef.extend_from_slice(&4u16.to_le_bytes());
        // Model
        nef.extend_from_slice(&TAG_MODEL.to_le_bytes());
        nef.extend_from_slice(&TYPE_ASCII.to_le_bytes());
        nef.extend_from_slice(&(model.len() as u32).to_le_bytes());
        nef.extend_from_slice(&model_off.to_le_bytes());
        // Orientation
        nef.extend_from_slice(&TAG_ORIENTATION.to_le_bytes());
        nef.extend_from_slice(&TYPE_SHORT.to_le_bytes());
        nef.extend_from_slice(&1u32.to_le_bytes());
        nef.extend_from_slice(&3u16.to_le_bytes());
        nef.extend_from_slice(&[0u8; 2]);
        // SubIFDs (1 entry -> large preview IFD)
        nef.extend_from_slice(&TAG_SUB_IFDS.to_le_bytes());
        nef.extend_from_slice(&TYPE_LONG.to_le_bytes());
        nef.extend_from_slice(&1u32.to_le_bytes());
        nef.extend_from_slice(&subifd_off.to_le_bytes());
        // ExifIFD
        nef.extend_from_slice(&TAG_EXIF_IFD.to_le_bytes());
        nef.extend_from_slice(&TYPE_LONG.to_le_bytes());
        nef.extend_from_slice(&1u32.to_le_bytes());
        nef.extend_from_slice(&exif_off.to_le_bytes());
        // Next IFD -> IFD1 (small thumbnail)
        nef.extend_from_slice(&ifd1_off.to_le_bytes());

        // Model bytes
        nef.extend_from_slice(model);

        // SubIFD (large preview)
        nef.extend_from_slice(&2u16.to_le_bytes());
        nef.extend_from_slice(&TAG_JPEG_INTERCHANGE_FORMAT.to_le_bytes());
        nef.extend_from_slice(&TYPE_LONG.to_le_bytes());
        nef.extend_from_slice(&1u32.to_le_bytes());
        nef.extend_from_slice(&large_off.to_le_bytes());
        nef.extend_from_slice(&TAG_JPEG_INTERCHANGE_FORMAT_LENGTH.to_le_bytes());
        nef.extend_from_slice(&TYPE_LONG.to_le_bytes());
        nef.extend_from_slice(&1u32.to_le_bytes());
        nef.extend_from_slice(&(large_preview.len() as u32).to_le_bytes());
        nef.extend_from_slice(&0u32.to_le_bytes());

        // ExifIFD
        nef.extend_from_slice(&1u16.to_le_bytes());
        nef.extend_from_slice(&TAG_DATE_TIME_ORIGINAL.to_le_bytes());
        nef.extend_from_slice(&TYPE_ASCII.to_le_bytes());
        nef.extend_from_slice(&(dt.len() as u32).to_le_bytes());
        nef.extend_from_slice(&dt_off.to_le_bytes());
        nef.extend_from_slice(&0u32.to_le_bytes());
        nef.extend_from_slice(dt);

        // IFD1 (small thumbnail)
        nef.extend_from_slice(&2u16.to_le_bytes());
        nef.extend_from_slice(&TAG_JPEG_INTERCHANGE_FORMAT.to_le_bytes());
        nef.extend_from_slice(&TYPE_LONG.to_le_bytes());
        nef.extend_from_slice(&1u32.to_le_bytes());
        nef.extend_from_slice(&small_off.to_le_bytes());
        nef.extend_from_slice(&TAG_JPEG_INTERCHANGE_FORMAT_LENGTH.to_le_bytes());
        nef.extend_from_slice(&TYPE_LONG.to_le_bytes());
        nef.extend_from_slice(&1u32.to_le_bytes());
        nef.extend_from_slice(&(small_thumb.len() as u32).to_le_bytes());
        nef.extend_from_slice(&0u32.to_le_bytes());

        // Preview payloads
        nef.extend_from_slice(&small_thumb);
        nef.extend_from_slice(&large_preview);

        let mut cursor = Cursor::new(nef);
        let preview =
            extract_preview_from_reader(&mut cursor, "nef", Path::new("DSC_0401.NEF")).unwrap();

        match preview {
            Preview::Jpeg { bytes, metadata } => {
                assert_eq!(bytes, large_preview);
                assert_eq!(metadata.camera_model.as_deref(), Some("NIKON Z f"));
                assert_eq!(metadata.orientation, Some(3));
                assert_eq!(
                    metadata.date_time_original.as_deref(),
                    Some("2026:12:31 07:14:00")
                );
            }
            other => panic!("expected Preview::Jpeg, got {other:?}"),
        }
    }

    #[test]
    fn video_returns_placeholder_and_corrupt_headers_error_cleanly() {
        let mut cursor = Cursor::new(Vec::<u8>::new());
        assert_eq!(
            extract_preview_from_reader(&mut cursor, "mov", Path::new("CLIP.MOV")).unwrap(),
            Preview::VideoPlaceholder
        );

        let mut truncated_raf = Cursor::new(b"FUJIFILMCCD-RAW ".to_vec());
        assert!(matches!(
            extract_preview_from_reader(&mut truncated_raf, "raf", Path::new("BAD.RAF")),
            Err(OffloadError::Preview { .. })
        ));

        let mut bad_tiff = Cursor::new(b"XX\x2a\x00\x08\x00\x00\x00".to_vec());
        assert!(matches!(
            extract_preview_from_reader(&mut bad_tiff, "nef", Path::new("BAD.NEF")),
            Err(OffloadError::Preview { .. })
        ));

        let mut oob_raf = vec![0u8; 0x80];
        oob_raf[..16].copy_from_slice(RAF_MAGIC);
        oob_raf[0x54..0x58].copy_from_slice(&0x100u32.to_be_bytes());
        oob_raf[0x58..0x5C].copy_from_slice(&0x200u32.to_be_bytes());
        let mut oob_cursor = Cursor::new(oob_raf);
        assert!(matches!(
            extract_preview_from_reader(&mut oob_cursor, "raf", Path::new("OOB.RAF")),
            Err(OffloadError::Preview { .. })
        ));
    }
}
