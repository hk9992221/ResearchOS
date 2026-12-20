//! Controlled note-file I/O.
//!
//! The body file is replaced through a same-directory temporary file: write,
//! fsync, close, rename. A failure before the rename leaves the old file
//! byte-identical, so a crash never truncates a note. Paths come from
//! `notes.file_path`, which is workspace-relative; every one of them is
//! re-anchored under the session root before use.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::contracts::error::{AppError, ErrorCode};
use crate::storage::clock::format_timestamp;
use crate::storage::sha256;
use crate::storage::workspace;

use super::ids::new_id;
use super::markdown;

#[cfg(unix)]
use std::fs::File;

/// The stat a successful write reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub hash: String,
    pub mtime: String,
    pub size: u64,
}

/// Resolves a workspace-relative path and refuses anything that escapes the
/// root, including `..` segments and absolute paths from a corrupted row.
pub fn abs_path(root: &Path, relative: &str) -> Result<PathBuf, AppError> {
    if relative.trim().is_empty() {
        return Err(AppError::new(
            ErrorCode::WorkspaceCorrupt,
            "notes.file_path is empty",
        ));
    }
    let candidate = Path::new(relative);
    if candidate.is_absolute()
        || candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(escape_error(root, candidate));
    }
    let joined = root.join(candidate);
    workspace::ensure_inside(root, &joined).map_err(|error| {
        AppError::new(ErrorCode::WorkspaceCorrupt, error.message().to_owned())
            .detail("path", relative)
    })?;
    Ok(joined)
}

fn escape_error(root: &Path, relative: &Path) -> AppError {
    AppError::new(
        ErrorCode::PathEscape,
        format!(
            "{} escapes the workspace root {}",
            relative.display(),
            root.display()
        ),
    )
    .detail("path", relative.to_string_lossy().to_string())
}

/// Reads the exact bytes, or `None` when the file does not exist. Any other
/// I/O failure is reported instead of being mistaken for a missing note.
pub fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error("read note file", path, &error)),
    }
}

/// The current stat of a file, `None` when it is gone.
pub fn current_stat(path: &Path) -> Result<Option<FileStat>, AppError> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(FileStat {
            hash: match fs::read(path) {
                Ok(bytes) => markdown::hash_hex(&bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(io_error("hash note file", path, &error)),
            },
            mtime: mtime_text(&metadata),
            size: metadata.len(),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error("stat note file", path, &error)),
    }
}

/// Atomic replacement: the target is only ever the old bytes or the new bytes.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<FileStat, AppError> {
    let directory = path.parent().ok_or_else(|| {
        AppError::new(
            ErrorCode::PathEscape,
            format!("{} has no parent directory", path.display()),
        )
    })?;
    fs::create_dir_all(directory)
        .map_err(|error| io_error("create note directory", directory, &error))?;

    let base = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "note.md".to_owned());
    let temp = directory.join(format!(".{base}.tmp-{}", temp_suffix()));

    let mut handle = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| io_error("create temporary note file", &temp, &error))?;
    if let Err(error) = handle.write_all(bytes).and_then(|()| handle.sync_all()) {
        drop(handle);
        let _ = fs::remove_file(&temp);
        return Err(io_error("write temporary note file", &temp, &error));
    }
    drop(handle);

    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(io_error("rename note file into place", path, &error));
    }
    fsync_directory(directory);

    let metadata =
        fs::metadata(path).map_err(|error| io_error("stat written note file", path, &error))?;
    Ok(FileStat {
        hash: markdown::hash_hex(bytes),
        mtime: mtime_text(&metadata),
        size: metadata.len(),
    })
}

/// Directory fsync is best-effort: Windows refuses to open a directory for it,
/// exactly as the foundation notes.
fn fsync_directory(directory: &Path) {
    #[cfg(unix)]
    {
        if let Ok(handle) = File::open(directory) {
            let _ = handle.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
    }
}

fn temp_suffix() -> String {
    let id = new_id();
    id.chars()
        .filter(|character| *character != '-')
        .take(16)
        .collect()
}

pub(super) fn mtime_text(metadata: &fs::Metadata) -> String {
    let millis = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis() as i64)
                .unwrap_or(0)
        });
    format_timestamp(millis)
}

fn io_error(action: &str, path: &Path, error: &std::io::Error) -> AppError {
    AppError::new(
        ErrorCode::Internal,
        format!("{action}: {}: {error}", path.display()),
    )
    .detail("path", path.to_string_lossy().to_string())
}

/// SHA-256 over the bytes an atomic write would produce, without writing.
pub fn hash_of(bytes: &[u8]) -> String {
    let digest = sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A row or recovery action cannot point at a different project or at SQLite.
pub fn note_path(root: &Path, pid: &str, relative: &str) -> Result<PathBuf, AppError> {
    let rel = relative.replace('\\', "/");
    if !workspace::is_valid_id(pid)
        || !rel.starts_with(&format!("projects/{pid}/notes/"))
        || !rel.ends_with(".md")
        || rel.contains(':')
        || rel
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(escape_error(root, Path::new(relative)));
    }
    abs_path(root, &rel)
}
