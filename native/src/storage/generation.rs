//! Whole-workspace upgrades. Never run a migration on the live directory.
//!
//! The sibling journal uses SQLite's exclusive locking mode across commits, so
//! another process cannot begin recovery mid-switch. A prepared batch has only
//! two directory renames left. If the active path is missing after a crash, put
//! the original generation back. Once the candidate owns the active path, never
//! overwrite it: it may already contain new work.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{config::DbConfig, Connection, OpenFlags, OptionalExtension};

use super::session::UpgradeHook;
use super::snapshot::{self, Snapshot};
use super::upgrade::{self, BeforeEach};
use super::workspace::{self, MarkerState};
use super::{
    open_for_write, open_read_only, preflight, sha256, DatabaseKind, MigrationPlan, StorageCode,
    StorageError,
};

mod files;

type Plans = BTreeMap<PathBuf, MigrationPlan>;
type Result<T> = std::result::Result<T, StorageError>;

fn conflict(message: impl Into<String>) -> StorageError {
    StorageError::new(StorageCode::Conflict, message)
}

fn io_error(error: std::io::Error) -> StorageError {
    conflict(format!(
        "cannot prepare or switch the rollback generation: {error}"
    ))
}

fn journal_error(error: rusqlite::Error) -> StorageError {
    conflict(format!("upgrade journal is busy or unavailable: {error}"))
}

fn journal_dir(root: &Path) -> PathBuf {
    let mut identity = root.to_string_lossy().into_owned();
    if cfg!(windows) {
        identity.make_ascii_lowercase();
    }
    root.with_file_name(format!(
        ".ros-{}",
        &sha256::hex_digest(identity.as_bytes())[..16]
    ))
}

/// A canonical parent is available even between the two renames.
pub(super) fn recover(request: &Path) -> Result<PathBuf> {
    workspace::reject_link(request)?;
    let root = if request.try_exists().map_err(io_error)? {
        workspace::normalize_root(request)?
    } else {
        let parent = request
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = request
            .file_name()
            .ok_or_else(|| conflict("workspace has no directory name"))?;
        workspace::normalize_root(parent)?.join(name)
    };
    if root.file_name().is_none() {
        return Err(StorageError::new(
            StorageCode::WorkspaceCorrupt,
            "a volume root cannot be switched",
        ));
    }
    let directory = journal_dir(&root);
    workspace::reject_link(&directory)?;
    let journal = directory.join("journal.sqlite");
    workspace::reject_link(&journal)?;
    if journal.try_exists().map_err(io_error)? {
        let _guard = lock_journal(&root)?;
    }
    workspace::normalize_root(&root)
}

fn lock_journal(root: &Path) -> Result<Connection> {
    let directory = journal_dir(root);
    workspace::reject_link(&directory)?;
    if !directory.try_exists().map_err(io_error)? {
        files::new_directory(&directory)?;
    }
    let path = directory.join("journal.sqlite");
    workspace::ensure_database(&directory, &path)?;
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(journal_error)?;
    conn.busy_timeout(Duration::ZERO).map_err(journal_error)?;
    conn.execute_batch(
        "PRAGMA locking_mode = EXCLUSIVE;
         PRAGMA synchronous = FULL;
         BEGIN EXCLUSIVE;
         CREATE TABLE IF NOT EXISTS generations(
            id INTEGER PRIMARY KEY, source TEXT NOT NULL, snapshot TEXT, phase TEXT NOT NULL
         );
         COMMIT;",
    )
    .map_err(journal_error)?;
    let pending: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, source FROM generations WHERE phase = 'prepared' ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(journal_error)?;
    if let Some((id, source)) = pending {
        if journal_dir(Path::new(&source)) != directory {
            return Err(conflict(
                "the upgrade journal belongs to a different workspace",
            ));
        }
        let batch = directory.join(id.to_string());
        let old = batch.join("before");
        let next = batch.join("next");
        workspace::ensure_inside(&directory, &old)?;
        workspace::ensure_inside(&directory, &next)?;
        let phase = match (
            root.try_exists().map_err(io_error)?,
            old.is_dir(),
            next.is_dir(),
        ) {
            // Neither rename, or an already restored original.
            (true, false, true) => "aborted",
            // Both renames happened. Existing edits have priority over every snapshot.
            (true, true, false) => "activated",
            (false, true, true) if workspace::read_marker(&old)?.state == MarkerState::Present => {
                move_generation(&old, root)?;
                "recovered"
            }
            _ => {
                return Err(conflict(format!(
                    "ambiguous interrupted upgrade at {}; all generations were retained",
                    batch.display()
                )))
            }
        };
        set_phase(&conn, id, phase)?;
    }
    Ok(conn)
}

fn set_phase(journal: &Connection, id: i64, phase: &str) -> Result<()> {
    journal
        .execute("UPDATE generations SET phase=?1 WHERE id=?2", (phase, id))
        .map_err(journal_error)?;
    Ok(())
}

fn move_generation(from: &Path, to: &Path) -> Result<()> {
    workspace::reject_link(from)?;
    workspace::reject_link(to)?;
    if to.try_exists().map_err(io_error)? {
        return Err(conflict(format!(
            "refusing to overwrite an existing generation at {}",
            to.display()
        )));
    }
    fs::rename(from, to).map_err(|error| {
        conflict(format!(
            "cannot switch {} to {}: {error}; close open files and retry",
            from.display(),
            to.display()
        ))
    })?;
    snapshot::fsync_parent(from);
    snapshot::fsync_parent(to);
    Ok(())
}

pub(super) fn preflight_workspace(root: &Path) -> Result<Plans> {
    if workspace::read_marker(root)?.state != MarkerState::Present {
        return Err(StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!(
                "{} is not a ResearchOS workspace: .researchos is missing or invalid",
                root.display()
            ),
        ));
    }
    let global_path = workspace::global_db(root);
    workspace::ensure_database(root, &global_path)?;
    let global = preflight(&global_path, DatabaseKind::Global)?.plan()?;
    workspace::check_file_paths(root, &global_path, DatabaseKind::Global)?;
    let conn = open_read_only(&global_path, DatabaseKind::Global)?;
    let mut plans = Plans::new();
    plans.insert(PathBuf::from(workspace::GLOBAL_DB_NAME), global);
    for row in workspace::registered_projects(&conn, true)? {
        workspace::ensure_project_id(&row.id)?;
        let relative = workspace::project_db(Path::new(""), &row.id);
        let path = root.join(&relative);
        let plan = (|| {
            workspace::ensure_database(root, &path)?;
            if !path.is_file() {
                return Err(StorageError::new(
                    StorageCode::WorkspaceCorrupt,
                    format!(
                        "{}: {} is missing; refusing to create it",
                        row.id,
                        path.display()
                    ),
                ));
            }
            let plan = preflight(&path, DatabaseKind::Project)?.plan()?;
            workspace::check_file_paths(root, &path, DatabaseKind::Project)?;
            Ok(plan)
        })()
        .map_err(|error: StorageError| {
            error
                .at(DatabaseKind::Project, &path)
                .detail("projectId", row.id)
        })?;
        plans.insert(relative, plan);
    }
    Ok(plans)
}

/// Lock every source for the whole snapshot and rehearsal. Never switch
/// journal modes or checkpoint a source, even when an operation fails.
pub(super) fn freeze(root: &Path, plans: &Plans) -> Result<Vec<Connection>> {
    let mut guards = Vec::with_capacity(plans.len());
    for (relative, plan) in plans {
        let path = root.join(relative);
        workspace::ensure_database(root, &path)?;
        let busy = |error| {
            conflict(format!(
                "cannot freeze {}: {error}; close other writers and retry",
                path.display()
            ))
            .at(plan.kind, &path)
        };
        let guard = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(busy)?;
        guard.busy_timeout(Duration::ZERO).map_err(busy)?;
        guard
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .map_err(busy)?;
        guard.execute_batch("BEGIN IMMEDIATE").map_err(busy)?;
        guards.push(guard);
    }
    if &preflight_workspace(root)? != plans {
        return Err(conflict(
            "the project registry or migration history changed during preflight",
        ));
    }
    Ok(guards)
}

fn stage_databases(
    root: &Path,
    next: &Path,
    snapshots: &Path,
    plans: &Plans,
    hook: Option<&UpgradeHook>,
) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    for (relative, plan) in plans {
        let path = root.join(relative);
        let db = next.join(relative);
        let backup = snapshots.join(relative);
        let staged = (|| {
            let conn = open_for_write(&db, plan.kind)?;
            if plan.is_empty() {
                upgrade::verify_after_upgrade(&conn, plan.kind, &path)?;
            } else {
                let snapshot = Snapshot {
                    bytes: fs::metadata(&backup).map_err(io_error)?.len(),
                    path: backup,
                    from_version: plan.from,
                };
                let before = hook.map(|callback| callback.as_ref() as BeforeEach);
                let outcome = upgrade::upgrade_staged(&conn, &path, plan, Some(snapshot), before)?;
                warnings.extend(outcome.warnings);
            }
            conn.close().map_err(|(_, error)| {
                conflict(format!("cannot close {}: {error}", db.display()))
            })?;
            snapshot::fsync_file(&db).map_err(io_error)?;
            Ok(())
        })();
        if let Err(error) = staged {
            let error: StorageError = error;
            if plan.kind == DatabaseKind::Global {
                return Err(error);
            }
            let project = relative
                .parent()
                .and_then(Path::file_name)
                .unwrap_or_default()
                .to_string_lossy();
            return Err(StorageError::new(
                error.code(),
                format!(
                    "{project}: {}; the workspace was not opened",
                    error.message()
                ),
            )
            .at(plan.kind, &path)
            .detail("projectId", project));
        }
    }
    Ok(warnings)
}

/// A new directory for each attempt preserves both failed rehearsals and
/// read-only rollback points. Never pick an old candidate as the active root.
pub(super) fn upgrade(
    root: &Path,
    plans: &Plans,
    snapshot_base: &Path,
    hook: Option<&UpgradeHook>,
) -> Result<Vec<String>> {
    let journal = lock_journal(root)?;
    let locks = freeze(root, plans)?;
    let source = files::inventory(root, plans)?;
    let directory = journal_dir(root);
    let snapshot_base = files::snapshot_destination(root, snapshot_base, &directory, &source)?;
    journal
        .execute(
            "INSERT INTO generations(source, phase) VALUES (?1, 'building')",
            [root.to_string_lossy().as_ref()],
        )
        .map_err(journal_error)?;
    let id = journal.last_insert_rowid();
    let batch = directory.join(id.to_string());
    files::new_directory(&batch)?;
    let old = batch.join("before");
    let next = batch.join("next");
    let name = directory.file_name().unwrap_or_default().to_string_lossy();
    let snapshots = snapshot_base.join(format!("{}-{id}", name.trim_start_matches('.')));
    journal
        .execute(
            "UPDATE generations SET snapshot=?1 WHERE id=?2",
            (snapshots.to_string_lossy().as_ref(), id),
        )
        .map_err(journal_error)?;
    let rollback = files::capture(root, &snapshots, &next, plans, &source)?;
    let warnings = stage_databases(root, &next, &snapshots, plans, hook)?;
    let verified = files::inventory(&next, plans)?;
    files::verify_payload(&rollback, &verified, plans)?;
    let staged_plans = preflight_workspace(&next)?;
    if !plans.keys().eq(staged_plans.keys()) || staged_plans.values().any(|plan| !plan.is_empty()) {
        return Err(conflict(
            "the candidate registry or migration history is incomplete",
        ));
    }
    files::write_manifest(&batch, root, &snapshots, &rollback, &verified)?;
    qa_pause(root, "staged");
    files::unchanged(root, plans, &source)?;
    files::unchanged(&snapshots, plans, &rollback)?;
    set_phase(&journal, id, "prepared")?;

    // Windows cannot rename a directory with open SQLite files. Recheck all
    // source bytes after parking it, including edits in the handle-close gap.
    drop(locks);
    move_generation(root, &old)?;
    qa_pause(root, "parked");
    let activate = (|| {
        files::unchanged(&old, plans, &source)?;
        files::unchanged(&next, plans, &verified)?;
        move_generation(&next, root)
    })();
    if let Err(error) = activate {
        move_generation(&old, root)?;
        set_phase(&journal, id, "aborted")?;
        return Err(error);
    }
    qa_pause(root, "activated");
    set_phase(&journal, id, "activated")?;
    Ok(warnings)
}

/// Deterministic interruption of a synthetic QA workspace only. A release
/// candidate needs no privileged command or ability to write to arbitrary
/// signal paths. The driver can release the pause by removing the signal.
fn qa_pause(root: &Path, phase: &str) {
    if std::env::var("RESEARCHOS_QA_UPGRADE_PAUSE").as_deref() != Ok(phase) {
        return;
    }
    let Ok(target) = std::env::var("RESEARCHOS_QA_UPGRADE_ROOT") else {
        return;
    };
    let path = root.to_string_lossy().replace('\\', "/");
    if !path.contains("/out/tauri/qa/") || !path.eq_ignore_ascii_case(&target.replace('\\', "/")) {
        return;
    }
    let signal = PathBuf::from(format!("{}.qa-{phase}", root.display()));
    if fs::File::create_new(&signal).is_err() {
        return;
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while signal.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}
