//! Validate an installation in a private sibling directory before moving it into place.
use super::manifest::{self, InstalledPlugin};
use super::store::storage_error;
use crate::contracts::{AppError, ErrorCode};
use crate::storage::workspace::ensure_inside;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const MAX_FILES: usize = 5000;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

fn invalid(reason: impl ToString) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, reason.to_string()).detail("reason", "plugin_source")
}
pub(super) fn io_error(reason: impl ToString) -> AppError {
    AppError::new(ErrorCode::Internal, reason.to_string()).detail("reason", "plugin_files")
}
pub(super) struct Stage {
    pub folder: TempDir,
    pub path: PathBuf,
    pub loaded: InstalledPlugin,
}
impl Stage {
    pub fn from_path(root: &Path, path: &Path) -> Result<Self, AppError> {
        let metadata = fs::symlink_metadata(path).map_err(invalid)?;
        ensure_inside(path, path).map_err(storage_error)?;
        let folder = stage(root)?;
        let dest = folder.path().join("bundle");
        fs::create_dir(&dest).map_err(io_error)?;
        if metadata.is_dir() {
            let dir = path.canonicalize().map_err(invalid)?;
            if dest.canonicalize().map_err(io_error)?.starts_with(&dir) {
                return Err(invalid("plugin source contains the staging folder"));
            }
            Budget::default().copy_tree(&dir, &dir, &dest)?;
        } else if metadata.is_file() && metadata.len() <= MAX_BYTES {
            unzip(File::open(path).map_err(invalid)?, &dest)?;
        } else {
            return Err(invalid(
                "plugin package must be a folder or a bounded zip archive",
            ));
        }
        Self::load(folder, dest)
    }
    pub fn from_bytes(root: &Path, bytes: &[u8]) -> Result<Self, AppError> {
        let folder = stage(root)?;
        let dest = folder.path().join("bundle");
        fs::create_dir(&dest).map_err(io_error)?;
        unzip(io::Cursor::new(bytes), &dest)?;
        Self::load(folder, dest)
    }
    fn load(folder: TempDir, path: PathBuf) -> Result<Self, AppError> {
        let loaded = manifest::load(&path)?;
        Ok(Self {
            folder,
            path,
            loaded,
        })
    }
}
pub(super) fn stage(root: &Path) -> Result<TempDir, AppError> {
    fs::create_dir_all(root).map_err(io_error)?;
    tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(root)
        .map_err(io_error)
}
#[derive(Default)]
struct Budget {
    entries: usize,
    bytes: u64,
}
impl Budget {
    fn check(&mut self, relative: &str, size: u64) -> Result<(), AppError> {
        manifest::validate_relative_path(relative)?;
        if relative
            .split('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("blobs"))
        {
            return Err(invalid("blobs is reserved for private plugin data"));
        }
        self.entries += 1;
        self.bytes = self.bytes.saturating_add(size);
        if self.entries > MAX_FILES || self.bytes > MAX_BYTES || relative.split('/').count() > 64 {
            return Err(AppError::new(
                ErrorCode::LimitExceeded,
                "plugin exceeds file count, depth or byte limit",
            ));
        }
        Ok(())
    }
    fn copy_tree(&mut self, source: &Path, current: &Path, dest: &Path) -> Result<(), AppError> {
        for entry in fs::read_dir(current).map_err(invalid)? {
            let path = entry.map_err(invalid)?.path();
            ensure_inside(source, &path).map_err(storage_error)?;
            let name = path
                .strip_prefix(source)
                .map_err(invalid)?
                .to_str()
                .ok_or_else(|| invalid("expected UTF-8 path"))?;
            let name = name.replace(std::path::MAIN_SEPARATOR, "/");
            let meta = fs::symlink_metadata(&path).map_err(invalid)?;
            self.check(&name, if meta.is_file() { meta.len() } else { 0 })?;
            let out = dest.join(&name);
            if meta.is_dir() {
                fs::create_dir(&out).map_err(io_error)?;
                self.copy_tree(source, &path, dest)?;
            } else if meta.is_file() {
                copy_file(File::open(&path).map_err(invalid)?, &out, meta.len())?
            } else {
                return Err(invalid("plugin sources may contain regular files only"));
            }
        }
        Ok(())
    }
}
fn copy_file(input: impl Read, out: &Path, size: u64) -> Result<(), AppError> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(out)
        .map_err(invalid)?;
    let written = io::copy(&mut input.take(size + 1), &mut file).map_err(invalid)?;
    if written != size {
        return Err(invalid("plugin file changed size during extraction"));
    }
    Ok(())
}
fn unzip(input: impl Read + Seek, dest: &Path) -> Result<(), AppError> {
    let mut zip = zip::ZipArchive::new(input).map_err(invalid)?;
    if zip.len() > MAX_FILES {
        return Err(invalid("too many plugin files"));
    }
    let mut budget = Budget::default();
    let mut names = std::collections::HashSet::new();
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(invalid)?;
        let name = entry.name().strip_suffix('/').unwrap_or(entry.name());
        let size = entry.size();
        budget.check(name, size)?;
        if !names.insert(name.to_lowercase())
            || entry.is_symlink()
            || entry.enclosed_name().is_none()
            || !matches!(
                entry.unix_mode().unwrap_or_default() & 0o170000,
                0 | 0o100000 | 0o040000
            )
        {
            return Err(invalid(
                "plugin archive contains an unsafe or duplicate entry",
            ));
        }
        let out = dest.join(name);
        if entry.is_dir() {
            fs::create_dir_all(out).map_err(invalid)?;
        } else {
            fs::create_dir_all(
                out.parent()
                    .ok_or_else(|| invalid("missing plugin parent"))?,
            )
            .map_err(invalid)?;
            copy_file(entry, &out, size)?;
        }
    }
    Ok(())
}
