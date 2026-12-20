//! Applies the shipped migrations to one database.
//!
//! `docs/tauri/29-数据兼容与回退.md` §2: each migration's SQL and its
//! `schema_migrations` row commit inside one `BEGIN IMMEDIATE` transaction, and
//! a file containing triggers runs as a batch — never split on semicolons.
//! The workspace switch runs only on an isolated staged generation.

use std::path::Path;

use rusqlite::Connection;

use super::clock;
use super::snapshot::{snapshot_database, Snapshot};
use super::{
    missing_objects, pad_version, read_history, verify_catalog, DatabaseKind, MigrationPlan,
    StorageCode, StorageError,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradeOutcome {
    pub kind: DatabaseKind,
    /// Highest recorded version before this run.
    pub from: i64,
    /// Highest recorded version after this run.
    pub to: i64,
    pub applied: Vec<i64>,
    pub snapshot: Option<Snapshot>,
    /// Recorded migration names that drifted from the shipped catalog.
    pub warnings: Vec<String>,
}

/// Called before each migration is applied, with the database path and version.
/// Tests use it to interrupt an upgrade at a known point; production passes
/// `None`.
pub type BeforeEach<'a> = &'a dyn Fn(&Path, i64) -> Result<(), StorageError>;

/// Applies every pending migration in [`MigrationPlan`], then verifies the
/// result. Returns `applied == []` and no snapshot when there is no work.
pub fn upgrade_database(
    conn: &Connection,
    path: &Path,
    kind: DatabaseKind,
    plan: &MigrationPlan,
    snapshot_root: Option<&Path>,
    before_each: Option<BeforeEach>,
) -> Result<UpgradeOutcome, StorageError> {
    verify_catalog(kind)?;
    let snapshot = if plan.pending.is_empty() {
        None
    } else {
        let root = super::snapshot::ensure_snapshot_root(snapshot_root)?;
        Some(snapshot_database(conn, path, kind, &root, plan.from)?)
    };
    upgrade_staged(conn, path, plan, snapshot, before_each)
}

/// The workspace path is reported to callbacks and diagnostics. The connection
/// belongs to a disposable copy of the already verified snapshot.
pub(super) fn upgrade_staged(
    conn: &Connection,
    path: &Path,
    plan: &MigrationPlan,
    snapshot: Option<Snapshot>,
    before_each: Option<BeforeEach>,
) -> Result<UpgradeOutcome, StorageError> {
    let kind = plan.kind;
    let mut outcome = UpgradeOutcome {
        kind,
        from: plan.from,
        to: plan.from,
        applied: Vec::new(),
        snapshot,
        warnings: Vec::new(),
    };
    if plan.is_empty() {
        return Ok(outcome);
    }
    if outcome.snapshot.is_none() {
        return Err(StorageError::new(
            StorageCode::Conflict,
            "missing verified rollback point",
        ));
    }

    let (_, recorded) = read_history(conn)?;
    for row in &recorded {
        if let Some(entry) = kind.catalog_entry(row.version) {
            if entry.name != row.name {
                outcome.warnings.push(format!(
                    "{} {} was recorded as \"{}\" but ships as \"{}\"",
                    kind,
                    pad_version(row.version),
                    row.name,
                    entry.name
                ));
            }
        }
    }

    for version in &plan.pending {
        let entry = kind.catalog_entry(*version).ok_or_else(|| {
            StorageError::new(
                StorageCode::Internal,
                format!(
                    "plan asks for {} which the {kind} catalog does not ship",
                    pad_version(*version)
                ),
            )
        })?;
        if let Some(hook) = before_each {
            hook(path, *version)?;
        }
        apply_one(conn, kind, path, entry)?;
        outcome.applied.push(*version);
        outcome.to = outcome.to.max(*version);
    }

    verify_after_upgrade(conn, kind, path)?;
    Ok(outcome)
}

pub(super) fn apply_one(
    conn: &Connection,
    kind: DatabaseKind,
    path: &Path,
    entry: &super::Migration,
) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE").map_err(|error| {
        StorageError::new(
            StorageCode::Internal,
            format!(
                "cannot begin migration {}: {error}",
                pad_version(entry.version)
            ),
        )
        .at(kind, path)
    })?;
    let result = (|| -> Result<(), StorageError> {
        // One batch: statements, triggers and `BEGIN`-less bodies are executed
        // exactly as shipped. Splitting on `;` would break every trigger body.
        conn.execute_batch(entry.sql).map_err(|error| {
            StorageError::new(
                StorageCode::Internal,
                format!("migration {} failed: {error}", pad_version(entry.version)),
            )
            .at(kind, path)
        })?;
        conn.execute(
            "INSERT INTO schema_migrations (version, name, checksum, applied_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                entry.version,
                entry.name,
                entry.checksum,
                clock::format_timestamp(clock::now_ms())
            ],
        )
        .map_err(|error| {
            StorageError::new(
                StorageCode::Internal,
                format!(
                    "migration {} could not record its version: {error}",
                    pad_version(entry.version)
                ),
            )
            .at(kind, path)
        })?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT").map_err(|error| {
            StorageError::new(
                StorageCode::Internal,
                format!(
                    "cannot commit migration {}: {error}",
                    pad_version(entry.version)
                ),
            )
            .at(kind, path)
        }),
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

pub(super) fn verify_after_upgrade(
    conn: &Connection,
    kind: DatabaseKind,
    path: &Path,
) -> Result<(), StorageError> {
    let (_, recorded) = read_history(conn)?;
    if recorded.len() != kind.catalog().len()
        || !recorded
            .iter()
            .zip(kind.catalog())
            .all(|(row, entry)| row.version == entry.version && row.checksum == entry.checksum)
    {
        return Err(StorageError::new(
            StorageCode::MigrationTampered,
            "the upgraded history does not match the shipped catalog",
        )
        .at(kind, path));
    }
    let missing = missing_objects(conn, kind.target_objects())?;
    if let Some(first) = missing.first() {
        return Err(StorageError::new(
            StorageCode::Internal,
            format!(
                "upgrade left the {kind} database inconsistent: {} ({} more)",
                first.message(),
                missing.len() - 1
            ),
        )
        .at(kind, path));
    }

    let mut statement = conn
        .prepare("PRAGMA integrity_check")
        .map_err(|error| StorageError::internal(format!("cannot run integrity_check: {error}")))?;
    let verdicts = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| StorageError::internal(format!("cannot run integrity_check: {error}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| StorageError::internal(format!("cannot run integrity_check: {error}")))?;
    let problems: Vec<&String> = verdicts
        .iter()
        .filter(|line| !line.eq_ignore_ascii_case("ok"))
        .collect();
    if !problems.is_empty() {
        return Err(StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!(
                "integrity_check failed after upgrading: {}",
                problems
                    .iter()
                    .map(|line| line.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        )
        .at(kind, path));
    }

    let mut statement = conn.prepare("PRAGMA foreign_key_check").map_err(|error| {
        StorageError::internal(format!("cannot run foreign_key_check: {error}"))
    })?;
    let violations = statement
        .query_map([], |row| {
            let table: String = row.get(0)?;
            let rowid: Option<i64> = row.get(1)?;
            let parent: String = row.get(2)?;
            let fkid: i64 = row.get(3)?;
            Ok(format!(
                "{table}/{}/{:?}/{}",
                rowid.unwrap_or(-1),
                parent,
                fkid
            ))
        })
        .map_err(|error| StorageError::internal(format!("cannot run foreign_key_check: {error}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            StorageError::internal(format!("cannot run foreign_key_check: {error}"))
        })?;
    if !violations.is_empty() {
        return Err(StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!(
                "{kind} has {} foreign-key violation(s): {}",
                violations.len(),
                violations.join(", ")
            ),
        )
        .at(kind, path));
    }
    Ok(())
}
