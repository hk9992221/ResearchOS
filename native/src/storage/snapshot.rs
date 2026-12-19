//! Rollback points for an upgrade.
//!
//! A rollback point must be a *consistent* copy of the database, including rows
//! that are committed but still live in the write-ahead log. SQLite online backup
//! produces exactly that: SQLite serialises one consistent snapshot into a new
//! file, without touching the source's `.db`, `-wal` or `-shm`. Copying only
//! `project.db` would silently drop committed rows, so that shortcut is not
//! offered here.
//!
//! The legacy `db/backup.ts` path logs and continues when the destination is
//! unusable. A rollback point for a takeover cannot be optional: an unavailable
//! destination is a `CONFLICT` refusal and the caller upgrades nothing.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::Connection;

use super::clock;
use super::workspace::{default_snapshot_root, read_marker, MarkerState};
use super::{open_read_only, DatabaseKind, StorageCode, StorageError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub path: PathBuf,
    pub bytes: u64,
    pub from_version: i64,
}

/// Directory a database's rollback points go into, named after the database the
/// way `backupStem()` does: `global`, `project-<id>`.
pub fn snapshot_directory(root: &Path, kind: DatabaseKind, db_path: &Path) -> PathBuf {
    let stem = match kind {
        DatabaseKind::Global => "global".to_string(),
        DatabaseKind::Project => db_path
            .parent()
            .and_then(Path::file_name)
            .map(|name| format!("project-{}", name.to_string_lossy()))
            .unwrap_or_else(|| "project".to_string()),
    };
    root.join(stem)
}

/// Resolves the rollback-point root, refusing a destination that cannot be
/// used *before* anything is written.
pub fn ensure_snapshot_root(configured: Option<&Path>) -> Result<PathBuf, StorageError> {
    let root = match configured {
        Some(path) => path.to_path_buf(),
        None => default_snapshot_root().ok_or_else(|| {
            StorageError::new(
                StorageCode::Conflict,
                "no rollback-point directory is available for this platform",
            )
        })?,
    };
    if root.is_file() {
        return Err(StorageError::new(
            StorageCode::Conflict,
            format!(
                "rollback-point destination {} is a file, not a directory; refusing to upgrade",
                root.display()
            ),
        ));
    }
    fs::create_dir_all(&root).map_err(|error| {
        StorageError::new(
            StorageCode::Conflict,
            format!(
                "rollback-point destination {} cannot be created: {error}; refusing to upgrade",
                root.display()
            ),
        )
    })?;
    if !root.is_dir() {
        return Err(StorageError::new(
            StorageCode::Conflict,
            format!(
                "rollback-point destination {} is not a directory; refusing to upgrade",
                root.display()
            ),
        ));
    }
    Ok(root)
}

/// Writes one consistent snapshot of `conn`'s database and verifies it.
///
/// The source connection is used only as the source of SQLite online backup; its WAL
/// is neither checkpointed away nor removed.
pub fn snapshot_database(
    conn: &Connection,
    db_path: &Path,
    kind: DatabaseKind,
    snapshot_root: &Path,
    from_version: i64,
) -> Result<Snapshot, StorageError> {
    let directory = snapshot_directory(snapshot_root, kind, db_path);
    fs::create_dir_all(&directory).map_err(|error| {
        StorageError::new(
            StorageCode::Conflict,
            format!(
                "rollback-point directory {} cannot be created: {error}; refusing to upgrade",
                directory.display()
            ),
        )
    })?;
    let stem = format!(
        "{}-v{}",
        clock::snapshot_stamp(clock::now_ms()),
        from_version
    );
    // Two openings (or two instances) may pick the same time stamp in the
    // machine-wide default root, so the temporary name carries this process and
    // a process-wide sequence: no two writers ever share a destination, and
    // SQLite online backup never meets a file someone else created.
    let sequence = SNAPSHOT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = directory.join(format!(".{stem}-{}-{sequence}.tmp", std::process::id()));
    // Reserve this exact name without following or replacing an existing file.
    let reservation = fs::File::create_new(&temporary).map_err(|error| {
        StorageError::new(
            StorageCode::Conflict,
            format!("cannot reserve rollback point: {error}"),
        )
    })?;
    drop(reservation);
    if let Err(error) = online_backup(conn, &temporary) {
        let _ = fs::remove_file(&temporary);
        return Err(StorageError::new(
            StorageCode::Conflict,
            format!(
                "cannot write a rollback point for {}: {error}; refusing to upgrade",
                db_path.display()
            ),
        )
        .at(kind, db_path));
    }

    if let Err(error) = fsync_file(&temporary) {
        let _ = fs::remove_file(&temporary);
        return Err(StorageError::new(
            StorageCode::Conflict,
            format!("cannot flush the rollback point: {error}; refusing to upgrade"),
        )
        .at(kind, db_path));
    }
    // Claim the public name atomically: `hard_link` fails with `AlreadyExists`
    // instead of overwriting a snapshot another writer just finished.
    let final_path = match claim_name(&directory, &stem, &temporary) {
        Ok(path) => path,
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(StorageError::new(
                StorageCode::Conflict,
                format!("cannot finalise the rollback point: {error}; refusing to upgrade"),
            )
            .at(kind, db_path));
        }
    };
    let _ = fs::remove_file(&temporary);
    fsync_parent(&final_path);

    let bytes = fs::metadata(&final_path)
        .map(|meta| meta.len())
        .unwrap_or(0);
    if let Err(error) = verify_snapshot(&final_path, kind, from_version) {
        let _ = fs::remove_file(&final_path);
        return Err(error);
    }
    Ok(Snapshot {
        path: final_path,
        bytes,
        from_version,
    })
}

/// One process-wide counter, so concurrent snapshots never derive the same
/// temporary path.
static SNAPSHOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Links `temporary` to the first free public name (`<stem>.db`,
/// `<stem>-2.db`, ...). Linking is the claim: it fails rather than overwriting.
fn claim_name(directory: &Path, stem: &str, temporary: &Path) -> std::io::Result<PathBuf> {
    for counter in 1..=1_000u32 {
        let name = if counter == 1 {
            format!("{stem}.db")
        } else {
            format!("{stem}-{counter}.db")
        };
        let candidate = directory.join(name);
        match fs::hard_link(temporary, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "no free rollback-point name after 1000 attempts",
    ))
}

/// Opens the snapshot in a separate read-only connection and checks that it is
/// intact and records the same version the source did.
pub fn verify_snapshot(
    path: &Path,
    kind: DatabaseKind,
    from_version: i64,
) -> Result<(), StorageError> {
    let conn = open_read_only(path, kind)?;
    let verdict: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|error| {
            StorageError::new(
                StorageCode::Conflict,
                format!(
                    "rollback point {} cannot be checked: {error}",
                    path.display()
                ),
            )
        })?;
    if !verdict.eq_ignore_ascii_case("ok") {
        return Err(StorageError::new(
            StorageCode::Conflict,
            format!(
                "rollback point {} failed integrity_check: {verdict}",
                path.display()
            ),
        ));
    }
    let version: i64 = conn
        .query_row(
            "SELECT coalesce(max(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(|error| {
            StorageError::new(
                StorageCode::Conflict,
                format!(
                    "rollback point {} has no usable migration history: {error}",
                    path.display()
                ),
            )
        })?;
    if version != from_version {
        return Err(StorageError::new(
            StorageCode::Conflict,
            format!(
                "rollback point {} records version {}, source records {}",
                path.display(),
                version,
                from_version
            ),
        ));
    }
    Ok(())
}

/// A rollback point is only useful if the workspace it came from can be
/// identified later, so the marker is copied next to the snapshots.
pub fn copy_marker(root: &Path, snapshot_root: &Path) -> Result<(), StorageError> {
    if read_marker(root)?.state != MarkerState::Present {
        return Err(StorageError::new(
            StorageCode::WorkspaceCorrupt,
            "workspace marker is not valid; refusing to upgrade",
        ));
    }
    let source = super::workspace::marker_path(root);
    let target = snapshot_root.join(super::workspace::MARKER_NAME);
    match fs::copy(&source, &target) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(StorageError::new(
            StorageCode::Conflict,
            format!("cannot save the workspace marker: {error}"),
        )),
    }
}

/// The caller reserves an empty filename in a new, private directory.
/// The online API preserves rowids and merges committed WAL pages.
pub(super) fn online_backup(conn: &Connection, target: &Path) -> rusqlite::Result<()> {
    use rusqlite::{
        backup::{Backup, StepResult},
        OpenFlags,
    };
    let mut dst = Connection::open_with_flags(
        target,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let result = Backup::new(conn, &mut dst)?.step(-1)?;
    if !matches!(result, StepResult::Done) {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("snapshot was interrupted".to_owned()),
        ));
    }
    // The backup must be self-contained, even when the source uses WAL.
    dst.execute_batch("PRAGMA journal_mode = DELETE")?;
    dst.close().map_err(|(_, error)| error)
}

pub(super) fn fsync_file(path: &Path) -> std::io::Result<()> {
    // Windows refuses to flush a read-only handle (`os error 5`), so the flush
    // opens the file SQLite online backup just wrote with write access.
    let file = fs::OpenOptions::new().write(true).open(path)?;
    file.sync_all()
}

pub(super) fn fsync_parent(path: &Path) {
    // Directory fsync is not available on every platform; the link keeps the
    // snapshot reachable even when flushing the directory entry is a no-op.
    if let Some(parent) = path.parent() {
        if let Ok(handle) = fs::File::open(parent) {
            let _ = handle.sync_all();
        }
    }
}
