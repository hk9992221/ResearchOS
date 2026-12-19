//! Byte-range resource reads for the PDF reader.
//!
//! The renderer never receives a PDF as JSON or Base64: A2 wires this port into
//! the `ros-asset://` (custom protocol) handler and streams straight from the
//! file, so a 14-page paper costs one 64 KiB buffer instead of 1.3× its size in
//! base64. The port is also what the tests exercise for HEAD, 200, 206, 416,
//! symlink refusal and cancellation.
//!
//! Containment rules (all enforced before any byte is read):
//!
//! * the path is workspace-relative, no drive prefix, no `..`, no absolute;
//! * every component below the workspace root must exist and must not be a
//!   symlink (a symlink inside the workspace cannot be used to reach outside
//!   it, and cannot be used to alias a different paper);
//! * the canonical path must stay under the canonical workspace root;
//! * only reader file types are served (`application/pdf` and raster images).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use crate::contracts::context::RequestContext;
use crate::contracts::error::{AppError, ErrorCode};

/// Streaming granularity. This is the port's peak buffer, not the file size.
pub const STREAM_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    Pdf,
    Png,
    Jpeg,
    Webp,
}

impl ContentType {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }

    fn from_extension(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "pdf" => Some(Self::Pdf),
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }
}

/// A resolved, containment-checked file.
#[derive(Debug, Clone)]
pub struct ResolvedFile {
    pub relative: String,
    pub absolute: PathBuf,
    pub size: u64,
    pub content_type: ContentType,
}

#[derive(Debug, Clone, Default)]
pub struct ResourceMeta {
    pub relative: String,
    pub size: u64,
    pub content_type: &'static str,
    /// `"<size>-<mtime millis>"`, stable while the file is untouched.
    pub etag: String,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub length: Option<u64>,
}

impl ByteRange {
    pub fn new(start: u64, length: Option<u64>) -> Self {
        Self { start, length }
    }
}

/// Result of a resource read. `status` is the status a protocol handler must
/// report: 200 (whole file), 206 (partial), 416 (unsatisfiable range).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceResponse {
    pub status: u16,
    pub offset: u64,
    pub length: u64,
    pub total: u64,
    pub content_type: &'static str,
}

impl ResourceResponse {
    /// `Content-Range` value for 206 and 416 responses.
    pub fn content_range(&self) -> String {
        if self.status == 416 {
            format!("bytes */{}", self.total)
        } else if self.length == 0 {
            format!("bytes */{}", self.total)
        } else {
            format!(
                "bytes {}-{}/{}",
                self.offset,
                self.offset + self.length - 1,
                self.total
            )
        }
    }
}

/// The seam A2 plugs into the custom-protocol handler.
pub trait ResourcePort: Send + Sync {
    fn meta(&self, root: &Path, relative: &str) -> Result<ResourceMeta, AppError>;

    /// Streams `range` (or the whole file) to `sink`, checking `ctx` before
    /// every chunk. `sink` is called with slices of at most [`STREAM_CHUNK`]
    /// bytes and must not retain them.
    fn read(
        &self,
        ctx: &RequestContext,
        root: &Path,
        relative: &str,
        range: Option<ByteRange>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), AppError>,
    ) -> Result<ResourceResponse, AppError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WorkspaceFiles;

impl WorkspaceFiles {
    /// Resolves `relative` under `root`, rejecting escapes and symlinks.
    pub fn resolve(root: &Path, relative: &str) -> Result<ResolvedFile, AppError> {
        let trimmed = relative.trim();
        if trimmed.is_empty() {
            return Err(invalid("资源路径为空", relative));
        }
        if trimmed.contains('\0') {
            return Err(invalid("资源路径包含 NUL", relative));
        }
        let candidate = Path::new(trimmed);
        if candidate.is_absolute() {
            return Err(escape(relative, "absolute path"));
        }
        let mut depth = 0usize;
        for component in candidate.components() {
            match component {
                Component::Normal(_) => depth += 1,
                Component::CurDir => {}
                Component::ParentDir => return Err(escape(relative, "parent directory")),
                Component::RootDir | Component::Prefix(_) => {
                    return Err(escape(relative, "root prefix"))
                }
            }
        }
        if depth == 0 {
            return Err(invalid("资源路径未指向文件", relative));
        }
        let content_type = ContentType::from_extension(candidate)
            .ok_or_else(|| invalid("资源类型不在阅读器白名单内", relative))?;

        let root_meta = std::fs::symlink_metadata(root)
            .map_err(|error| invalid(format!("工作区不可访问：{error}"), relative))?;
        if root_meta.file_type().is_symlink() {
            return Err(escape(relative, "workspace root is a symlink"));
        }
        let canonical_root = root
            .canonicalize()
            .map_err(|error| invalid(format!("工作区不可访问：{error}"), relative))?;

        let mut current = canonical_root.clone();
        let components: Vec<_> = candidate
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        for name in &components {
            current.push(name);
            let meta = std::fs::symlink_metadata(&current).map_err(|_| missing(relative))?;
            if meta.file_type().is_symlink() {
                return Err(escape(relative, "symlink component"));
            }
        }
        let meta = std::fs::symlink_metadata(&current).map_err(|_| missing(relative))?;
        if !meta.is_file() {
            return Err(invalid("资源不是普通文件", relative));
        }
        let canonical = current.canonicalize().map_err(|_| missing(relative))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(escape(relative, "canonical path outside workspace"));
        }
        Ok(ResolvedFile {
            relative: components
                .iter()
                .map(|name| name.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
            absolute: canonical,
            size: meta.len(),
            content_type,
        })
    }

    fn modified_millis(path: &Path) -> Option<u128> {
        std::fs::metadata(path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_millis())
    }
}

fn invalid(message: impl Into<String>, path: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message).detail("path", path)
}

fn missing(path: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, format!("资源不存在：{path}")).detail("path", path)
}

fn escape(path: &str, reason: &str) -> AppError {
    AppError::new(
        ErrorCode::PathEscape,
        format!("资源路径超出工作区：{path}（{reason}）"),
    )
    .detail("path", path)
    .detail("reason", reason)
}

impl ResourcePort for WorkspaceFiles {
    fn meta(&self, root: &Path, relative: &str) -> Result<ResourceMeta, AppError> {
        let file = WorkspaceFiles::resolve(root, relative)?;
        let modified = WorkspaceFiles::modified_millis(&file.absolute);
        Ok(ResourceMeta {
            relative: file.relative,
            size: file.size,
            content_type: file.content_type.mime(),
            etag: format!("{}-{}", file.size, modified.unwrap_or_default()),
            last_modified: modified.map(|ms| {
                // RFC 9110 IMF-fixdate; millisecond precision is not part of it.
                let seconds = (ms / 1000) as i64;
                http_date(seconds)
            }),
        })
    }

    fn read(
        &self,
        ctx: &RequestContext,
        root: &Path,
        relative: &str,
        range: Option<ByteRange>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), AppError>,
    ) -> Result<ResourceResponse, AppError> {
        let file = WorkspaceFiles::resolve(root, relative)?;
        let total = file.size;
        let (status, offset, length) = match range {
            None => (200u16, 0u64, total),
            Some(byte_range) => {
                if byte_range.start >= total {
                    return Ok(ResourceResponse {
                        status: 416,
                        offset: byte_range.start,
                        length: 0,
                        total,
                        content_type: file.content_type.mime(),
                    });
                }
                let available = total - byte_range.start;
                let length = match byte_range.length {
                    Some(0) => {
                        return Ok(ResourceResponse {
                            status: 416,
                            offset: byte_range.start,
                            length: 0,
                            total,
                            content_type: file.content_type.mime(),
                        })
                    }
                    Some(requested) => requested.min(available),
                    None => available,
                };
                (206, byte_range.start, length)
            }
        };
        let mut handle = File::open(&file.absolute)
            .map_err(|error| invalid(format!("资源无法打开：{error}"), relative))?;
        if offset > 0 {
            handle
                .seek(SeekFrom::Start(offset))
                .map_err(|error| invalid(format!("资源无法定位：{error}"), relative))?;
        }
        let mut buffer = vec![0u8; STREAM_CHUNK.min(length.max(1) as usize)];
        let mut remaining = length;
        while remaining > 0 {
            ctx.check_cancelled()?;
            let wanted = STREAM_CHUNK.min(remaining as usize);
            let read = handle
                .read(&mut buffer[..wanted])
                .map_err(|error| invalid(format!("资源读取失败：{error}"), relative))?;
            if read == 0 {
                return Err(AppError::new(
                    ErrorCode::Internal,
                    format!("资源在 {} 字节处提前结束", offset + (length - remaining)),
                )
                .detail("path", relative)
                .detail("expected", length)
                .detail("read", length - remaining));
            }
            sink(&buffer[..read])?;
            remaining -= read as u64;
        }
        ctx.check_cancelled()?;
        Ok(ResourceResponse {
            status,
            offset,
            length,
            total,
            content_type: file.content_type.mime(),
        })
    }
}

/// Minimal IMF-fixdate formatter (no chrono dependency): days since epoch →
/// civil date with Howard Hinnant's algorithm.
fn http_date(seconds: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (time / 3600, (time % 3600) / 60, time % 60);
    let weekday = WEEKDAYS[(days.rem_euclid(7)) as usize];
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{weekday}, {d:02} {} {year:04} {hour:02}:{minute:02}:{second:02} GMT",
        MONTHS[(m - 1) as usize]
    )
}

/// Parses a single-range `Range: bytes=…` header. Multiple ranges are refused
/// (the reader only ever asks for one window of one page stream).
pub fn parse_range_header(value: &str) -> Result<ByteRange, AppError> {
    let value = value.trim();
    let Some(rest) = value.strip_prefix("bytes=") else {
        return Err(invalid("Range 头必须以 bytes= 开头", "range"));
    };
    if rest.contains(',') {
        return Err(invalid("只支持单段 Range", "range"));
    }
    let mut parts = rest.splitn(2, '-');
    let start = parts.next().unwrap_or("").trim();
    let end = parts.next().unwrap_or("").trim();
    let start = start
        .parse::<u64>()
        .map_err(|_| invalid("Range 起点无效", "range"))?;
    let length = if end.is_empty() {
        None
    } else {
        let end = end
            .parse::<u64>()
            .map_err(|_| invalid("Range 终点无效", "range"))?;
        if end < start {
            return Err(invalid("Range 终点小于起点", "range"));
        }
        Some(end - start + 1)
    };
    Ok(ByteRange::new(start, length))
}
