//! Verified, external rollback generation and same-volume working copy.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use super::{conflict, io_error, open_read_only, sha256, snapshot, workspace, Plans, Result};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(super) struct Stamp {
    bytes: u64,
    sha256: String,
}

// None preserves an empty directory as well as the directory structure.
pub(super) type Inventory = BTreeMap<PathBuf, Option<Stamp>>;

pub(super) fn new_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(io_error)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(path).map_err(io_error)?;
    snapshot::fsync_parent(path);
    Ok(())
}

fn stamp(path: &Path) -> Result<Stamp> {
    let handle = File::open(path).map_err(io_error)?;
    Ok(Stamp {
        bytes: handle.metadata().map_err(io_error)?.len(),
        sha256: sha256::hex_reader(handle).map_err(io_error)?,
    })
}

fn sidecar<'a>(relative: &'a Path, plans: &Plans) -> Option<&'a str> {
    let (file, suffix) = relative.file_name()?.to_str()?.rsplit_once('-')?;
    if matches!(suffix, "wal" | "shm" | "journal")
        && plans.contains_key(&relative.with_file_name(file))
    {
        Some(suffix)
    } else {
        None
    }
}

/// Only the registered SQLite transient files are non-regular. Preserve arbitrary
/// other files, e.g. plugin state named "cache-wal", exactly as supplied.
pub(super) fn inventory(root: &Path, plans: &Plans) -> Result<Inventory> {
    let mut result = Inventory::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(parent) = pending.pop() {
        let directory = root.join(&parent);
        workspace::ensure_inside(root, &directory)?;
        for entry in fs::read_dir(&directory).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            let relative = parent.join(entry.file_name());
            let path = root.join(&relative);
            let meta = fs::symlink_metadata(&path).map_err(io_error)?;
            if workspace::is_link(&meta) || (!meta.is_file() && !meta.is_dir()) {
                return Err(conflict(format!(
                    "refusing to follow a link or non-regular file at {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                pending.push(relative.clone());
                result.insert(relative, None);
                continue;
            }
            // The shared-memory index changes as SQLite readers come and go.
            // WAL frames are stable under the writer locks and must be checked.
            match sidecar(&relative, plans) {
                Some("shm") => continue,
                Some("wal" | "journal") if meta.len() == 0 => continue,
                Some("journal") => {
                    return Err(conflict(format!(
                        "unresolved SQLite journal at {}",
                        path.display()
                    )))
                }
                _ => {}
            }
            result.insert(relative, Some(stamp(&path)?));
        }
    }
    Ok(result)
}

fn changed(path: &Path) -> super::StorageError {
    conflict(format!(
        "{} changed during the upgrade; both generations were retained",
        path.display()
    ))
    .detail("path", path.to_string_lossy())
}

pub(super) fn unchanged(root: &Path, plans: &Plans, expected: &Inventory) -> Result<()> {
    let current = inventory(root, plans)?;
    if let Some(path) = current
        .keys()
        .chain(expected.keys())
        .find(|path| current.get(*path) != expected.get(*path))
    {
        return Err(changed(&root.join(path)));
    }
    Ok(())
}

pub(super) fn verify_payload(before: &Inventory, after: &Inventory, plans: &Plans) -> Result<()> {
    for path in before.keys().chain(after.keys()) {
        if !plans.contains_key(path)
            && sidecar(path, plans).is_none()
            && before.get(path) != after.get(path)
        {
            return Err(changed(path));
        }
    }
    Ok(())
}

pub(super) fn snapshot_destination(
    root: &Path,
    requested: &Path,
    journal: &Path,
    source: &Inventory,
) -> Result<PathBuf> {
    let path = std::path::absolute(requested).map_err(io_error)?;
    let mut current = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            return Err(conflict("unsafe rollback-point destination"));
        }
        current.push(part);
        workspace::reject_link(&current)?;
        if current == root
            || current == journal
            || (cfg!(windows)
                && (current
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&root.to_string_lossy())
                    || current
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&journal.to_string_lossy())))
        {
            return Err(conflict(
                "rollback points must be outside the workspace and upgrade journal",
            ));
        }
    }
    let base = snapshot::ensure_snapshot_root(Some(&path))?;
    let base = workspace::normalize_root(&base)?;
    if base.starts_with(root) || base.starts_with(journal) {
        return Err(conflict(
            "rollback points must be outside the workspace and upgrade journal",
        ));
    }
    let bytes = source
        .values()
        .flatten()
        .fold(0u64, |sum, file| sum.saturating_add(file.bytes));
    check_space(&base, bytes)?;
    check_space(journal, bytes)?;
    Ok(base)
}

fn check_space(directory: &Path, bytes: u64) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                path: *const u16,
                available: *mut u64,
                total: *mut u64,
                free: *mut u64,
            ) -> i32;
        }
        let wide: Vec<u16> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut available = 0u64;
        // The directory is NUL-terminated and the only output is a live u64.
        if unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io_error(io::Error::last_os_error()));
        }
        if available < bytes {
            return Err(conflict(format!(
                "insufficient space at {}: need {bytes} bytes, have {available}",
                directory.display()
            )));
        }
    }
    #[cfg(not(windows))]
    let _ = (directory, bytes);
    Ok(())
}

fn copy_file(source: &Path, target: &Path, expected: &Stamp) -> Result<()> {
    let mut input = File::open(source).map_err(io_error)?;
    let meta = input.metadata().map_err(io_error)?;
    let mut output = File::create_new(target).map_err(io_error)?;
    let size = io::copy(&mut input, &mut output).map_err(io_error)?;
    output
        .set_permissions(meta.permissions())
        .map_err(io_error)?;
    output
        .set_modified(meta.modified().map_err(io_error)?)
        .map_err(io_error)?;
    output.sync_all().map_err(io_error)?;
    drop(output);
    snapshot::fsync_parent(target);
    if size != expected.bytes || &stamp(target)? != expected {
        return Err(changed(source));
    }
    Ok(())
}

pub(super) fn capture(
    root: &Path,
    snapshots: &Path,
    next: &Path,
    plans: &Plans,
    source: &Inventory,
) -> Result<Inventory> {
    new_directory(snapshots)?;
    for (relative, entry) in source {
        if sidecar(relative, plans).is_some() {
            continue;
        }
        let from = root.join(relative);
        let to = snapshots.join(relative);
        workspace::ensure_inside(root, &from)?;
        workspace::ensure_inside(snapshots, &to)?;
        if let Some(plan) = plans.get(relative) {
            workspace::ensure_database(root, &from)?;
            let conn = open_read_only(&from, plan.kind)?;
            File::create_new(&to).map_err(io_error)?;
            snapshot::online_backup(&conn, &to).map_err(|error| {
                conflict(format!(
                    "cannot save rollback point for {}: {error}",
                    from.display()
                ))
                .at(plan.kind, &from)
            })?;
            snapshot::fsync_file(&to).map_err(io_error)?;
            snapshot::fsync_parent(&to);
            snapshot::verify_snapshot(&to, plan.kind, plan.from)?;
            let saved = open_read_only(&to, plan.kind)?;
            if super::super::read_history(&conn)? != super::super::read_history(&saved)? {
                return Err(changed(&from));
            }
        } else if let Some(stamp) = entry {
            copy_file(&from, &to, stamp)?;
        } else {
            new_directory(&to)?;
        }
    }
    let rollback = inventory(snapshots, plans)?;
    verify_payload(source, &rollback, plans)?;

    // Re-evaluate space after the first copy, in case both use the same volume.
    let bytes = rollback
        .values()
        .flatten()
        .fold(0u64, |sum, file| sum.saturating_add(file.bytes));
    check_space(next.parent().expect("candidate has a parent"), bytes)?;
    new_directory(next)?;
    for (relative, entry) in &rollback {
        let from = snapshots.join(relative);
        let to = next.join(relative);
        workspace::ensure_inside(snapshots, &from)?;
        workspace::ensure_inside(next, &to)?;
        if let Some(stamp) = entry {
            copy_file(&from, &to, stamp)?;
        } else {
            new_directory(&to)?;
        }
    }
    Ok(rollback)
}

pub(super) fn write_manifest(
    batch: &Path,
    root: &Path,
    snapshot: &Path,
    before: &Inventory,
    after: &Inventory,
) -> Result<()> {
    let path = batch.join("manifest.json");
    let mut file = File::create_new(&path).map_err(io_error)?;
    let data = serde_json::json!({
        "root": root, "snapshot": snapshot, "previous": batch.join("before"),
        "candidate": batch.join("next"), "rollbackFiles": before, "upgradedFiles": after,
    });
    file.write_all(data.to_string().as_bytes())
        .map_err(io_error)?;
    file.sync_all().map_err(io_error)?;
    snapshot::fsync_parent(&path);
    Ok(())
}
