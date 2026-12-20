//! Read-only database preflight for the native shell.
//!
//! This mirrors what `packages/core/src/db/migrate.ts` decides before it writes:
//! a database is refused when it is newer than this build, when a recorded
//! migration was edited or removed, or when a file that should hold a
//! ResearchOS schema has no history or is missing objects every documented
//! source has. Pending work is every shipped migration whose version is absent
//! from `schema_migrations`, not merely versions above the recorded maximum: a
//! workspace that ran 0510 before 0501..0505 existed still has to gain them.
//!
//! The P1 surface on top of preflight — the workspace session, migration
//! application, rollback points and the pilot commands — lives in
//! [`session`], [`upgrade`], [`snapshot`], [`diagnostics`] and [`commands`].
//! Preflight itself never writes, never creates a database and never repairs
//! one.
//!
//! Two access rules are enforced by the constructors below, and only these
//! constructors may be used:
//!
//! * read-only opens never set a parameter that writes to the file, so
//!   preflight leaves the bytes of a user database untouched;
//! * the writable open refuses a missing file, so an ordinary open can never
//!   fabricate `projects/<id>/project.db` (the Electron path does, because its
//!   `openConnection` passes `fileMustExist: false`).
//!
//! Writability is not implied by opening: `busy_timeout=5000`, `foreign_keys=ON`,
//! `journal_mode=WAL` and `synchronous=NORMAL` are set on the writable open only.

mod catalog;
mod generation;
mod relocate;
mod schema_objects;

pub mod clock;
pub mod commands;
pub mod diagnostics;
pub mod session;
pub mod sha256;
pub mod snapshot;
pub mod upgrade;
pub mod workspace;

pub use commands::{FlushPort, FlushReason, StorageHandlers};
pub use session::{DbHandle, ProjectView, SessionOptions, SettingEntry, WorkspaceSession};

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

pub use catalog::{Migration, GLOBAL as GLOBAL_MIGRATIONS, PROJECT as PROJECT_MIGRATIONS};

/// Version this build migrates a `global.db` to.
pub const TARGET_GLOBAL: i64 = catalog::TARGET_GLOBAL;
/// Version this build migrates a `project.db` to.
pub const TARGET_PROJECT: i64 = catalog::TARGET_PROJECT;
/// Matches `packages/core/src/db/open.ts`.
pub const BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);

/// The two databases, each with its own version space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DatabaseKind {
    Global,
    Project,
}

impl DatabaseKind {
    pub const ALL: [DatabaseKind; 2] = [DatabaseKind::Global, DatabaseKind::Project];

    /// File name inside the workspace: `<root>/global.db` or
    /// `<root>/projects/<id>/project.db`.
    pub fn file_name(self) -> &'static str {
        match self {
            DatabaseKind::Global => "global.db",
            DatabaseKind::Project => "project.db",
        }
    }

    pub fn target(self) -> i64 {
        match self {
            DatabaseKind::Global => TARGET_GLOBAL,
            DatabaseKind::Project => TARGET_PROJECT,
        }
    }

    /// Frozen migrations, ordered by version.
    pub fn catalog(self) -> &'static [Migration] {
        match self {
            DatabaseKind::Global => catalog::GLOBAL,
            DatabaseKind::Project => catalog::PROJECT,
        }
    }

    pub fn catalog_entry(self, version: i64) -> Option<&'static Migration> {
        self.catalog().iter().find(|entry| entry.version == version)
    }

    /// Objects created by migration 0001 that the target still has. Every
    /// documented source applied 0001, so a file missing one is structurally
    /// inconsistent rather than merely old.
    pub fn foundation(self) -> ObjectSet {
        match self {
            DatabaseKind::Global => ObjectSet {
                tables: schema_objects::GLOBAL_FOUNDATION_TABLES,
                indexes: schema_objects::GLOBAL_FOUNDATION_INDEXES,
                triggers: schema_objects::GLOBAL_FOUNDATION_TRIGGERS,
            },
            DatabaseKind::Project => ObjectSet {
                tables: schema_objects::PROJECT_FOUNDATION_TABLES,
                indexes: schema_objects::PROJECT_FOUNDATION_INDEXES,
                triggers: schema_objects::PROJECT_FOUNDATION_TRIGGERS,
            },
        }
    }

    /// Every object present once migrations reach the target. Used to verify a
    /// finished migration, never to preflight an old database.
    pub fn target_objects(self) -> ObjectSet {
        match self {
            DatabaseKind::Global => ObjectSet {
                tables: schema_objects::GLOBAL_TARGET_TABLES,
                indexes: schema_objects::GLOBAL_TARGET_INDEXES,
                triggers: schema_objects::GLOBAL_TARGET_TRIGGERS,
            },
            DatabaseKind::Project => ObjectSet {
                tables: schema_objects::PROJECT_TARGET_TABLES,
                indexes: schema_objects::PROJECT_TARGET_INDEXES,
                triggers: schema_objects::PROJECT_TARGET_TRIGGERS,
            },
        }
    }
}

impl fmt::Display for DatabaseKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DatabaseKind::Global => "global",
            DatabaseKind::Project => "project",
        })
    }
}

/// A named group of schema objects.
#[derive(Clone, Copy, Debug)]
pub struct ObjectSet {
    pub tables: &'static [&'static str],
    pub indexes: &'static [&'static str],
    pub triggers: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Table,
    Index,
    Trigger,
}

impl ObjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectKind::Table => "table",
            ObjectKind::Index => "index",
            ObjectKind::Trigger => "trigger",
        }
    }
}

/// Wire codes from `packages/shared/src/errors.ts`. A preflight refusal is one
/// of these; the set is closed, so no storage-specific code is invented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageCode {
    SchemaTooNew,
    MigrationTampered,
    WorkspaceCorrupt,
    NotWorkspace,
    NotFound,
    InvalidSettingKey,
    /// The operation needs a precondition the environment cannot satisfy, e.g.
    /// a usable rollback-point directory. The database is left untouched.
    Conflict,
    Internal,
}

impl StorageCode {
    pub fn as_str(self) -> &'static str {
        match self {
            StorageCode::SchemaTooNew => "SCHEMA_TOO_NEW",
            StorageCode::MigrationTampered => "MIGRATION_TAMPERED",
            StorageCode::WorkspaceCorrupt => "WORKSPACE_CORRUPT",
            StorageCode::NotWorkspace => "NOT_WORKSPACE",
            StorageCode::NotFound => "NOT_FOUND",
            StorageCode::InvalidSettingKey => "INVALID_SETTING_KEY",
            StorageCode::Conflict => "CONFLICT",
            StorageCode::Internal => "INTERNAL",
        }
    }
}

/// A refusal that a caller can turn into an `AppError` unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageError {
    code: StorageCode,
    message: String,
    kind: Option<DatabaseKind>,
    path: Option<PathBuf>,
    /// Extra machine-readable context for the wire envelope. Keys are the
    /// shared `details` names (`kind`, `path`, `projectId`, `schemaVersion`,
    /// `expected`, `advice`), so every layer emits the same shape.
    details: Vec<(&'static str, String)>,
}

impl StorageError {
    pub fn new(code: StorageCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            kind: None,
            path: None,
            details: Vec::new(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(StorageCode::Internal, message)
    }

    fn at(mut self, kind: DatabaseKind, path: &Path) -> Self {
        self.kind = Some(kind);
        self.path = Some(path.to_path_buf());
        self
    }

    /// Adds one machine-readable detail, mirroring `AppError::detail`.
    pub fn detail(mut self, key: &'static str, value: impl Into<String>) -> Self {
        let value = value.into();
        self.details.retain(|(existing, _)| *existing != key);
        self.details.push((key, value));
        self
    }

    /// Details in insertion order.
    pub fn details(&self) -> &[(&'static str, String)] {
        &self.details
    }

    pub fn code(&self) -> StorageCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn kind(&self) -> Option<DatabaseKind> {
        self.kind
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for StorageError {}

/// Something preflight found. Only [`PreflightIssue::blocks_open`] issues stop
/// the workspace; the rest is the health report A8 replays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreflightIssue {
    /// The registered database file is gone.
    DatabaseMissing,
    /// SQLite could not open the file at all.
    OpenFailed { reason: String },
    /// No `schema_migrations` table, so this is not a ResearchOS database.
    MissingHistoryTable,
    /// `schema_migrations` exists but was written by something else.
    MissingHistoryColumn { column: &'static str },
    /// Recorded version above this build's target.
    VersionTooNew { version: i64, target: i64 },
    /// A recorded version this build no longer ships.
    RecordedMigrationUnknown { version: i64, name: String },
    /// A recorded version whose shipped bytes differ from the recorded digest.
    ChecksumMismatch { version: i64, name: String },
    /// An object from migration 0001 that the file no longer has.
    MissingObject { kind: ObjectKind, name: String },
}

impl PreflightIssue {
    pub fn message(&self) -> String {
        match self {
            PreflightIssue::DatabaseMissing => {
                "database file is missing; refusing to create it".to_string()
            }
            PreflightIssue::OpenFailed { reason } => format!("database cannot be opened: {reason}"),
            PreflightIssue::MissingHistoryTable => "missing schema_migrations table".to_string(),
            PreflightIssue::MissingHistoryColumn { column } => {
                format!("schema_migrations is missing column {column}")
            }
            PreflightIssue::VersionTooNew { version, target } => format!(
                "schema version {} is newer than this build's target {target}",
                pad_version(*version)
            ),
            PreflightIssue::RecordedMigrationUnknown { version, name } => format!(
                "migration {} ({name}) is recorded but missing from the build",
                pad_version(*version)
            ),
            PreflightIssue::ChecksumMismatch { version, name } => format!(
                "migration {} ({name}) checksum does not match the recorded value",
                pad_version(*version)
            ),
            PreflightIssue::MissingObject { kind, name } => format!(
                "structurally inconsistent: {} {name} is missing but every documented source has it",
                kind.as_str()
            ),
        }
    }

    fn code(&self) -> StorageCode {
        match self {
            PreflightIssue::VersionTooNew { .. } => StorageCode::SchemaTooNew,
            PreflightIssue::RecordedMigrationUnknown { .. }
            | PreflightIssue::ChecksumMismatch { .. } => StorageCode::MigrationTampered,
            PreflightIssue::OpenFailed { .. } => StorageCode::Internal,
            PreflightIssue::DatabaseMissing
            | PreflightIssue::MissingHistoryTable
            | PreflightIssue::MissingHistoryColumn { .. }
            | PreflightIssue::MissingObject { .. } => StorageCode::WorkspaceCorrupt,
        }
    }
}

/// `0001`, `0501`, `0511` — the width `schema_migrations` uses.
pub fn pad_version(version: i64) -> String {
    format!("{version:04}")
}

/// One `schema_migrations` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedVersion {
    pub version: i64,
    pub name: String,
    pub checksum: String,
    pub applied_at: String,
}

/// Read-only verdict on one database file. Levels the workspace can show.
#[derive(Clone, Debug)]
pub struct Preflight {
    pub kind: DatabaseKind,
    pub path: PathBuf,
    pub exists: bool,
    pub has_history: bool,
    /// Highest recorded version, 0 when there is no history.
    pub version: i64,
    pub target: i64,
    pub recorded: usize,
    /// Shipped versions absent from `schema_migrations`, ascending. Includes
    /// versions below `version`.
    pub pending: Vec<i64>,
    pub issues: Vec<PreflightIssue>,
}

impl Preflight {
    /// No issue forbids opening. Pending migrations are work, not an issue.
    pub fn may_open(&self) -> bool {
        self.issues.is_empty()
    }

    /// First issue in refusal order, as an error.
    pub fn refusal(&self) -> Option<StorageError> {
        self.issues.first().map(|issue| {
            StorageError::new(issue.code(), issue.message())
                .at(self.kind, &self.path)
                .detail("schemaVersion", self.version.to_string())
                .detail("expected", self.target.to_string())
        })
    }

    /// Pending work, in version order. Requires a clean preflight.
    pub fn plan(&self) -> Result<MigrationPlan, StorageError> {
        if let Some(refusal) = self.refusal() {
            return Err(refusal);
        }
        Ok(MigrationPlan {
            kind: self.kind,
            from: self.version,
            target: self.target,
            pending: self.pending.clone(),
        })
    }
}

/// Ordered list of migrations a database still needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationPlan {
    pub kind: DatabaseKind,
    /// Highest recorded version before the plan runs.
    pub from: i64,
    pub target: i64,
    /// Every shipped version the database has not recorded, ascending.
    pub pending: Vec<i64>,
}

impl MigrationPlan {
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Versions below `from` that still have to run; a non-empty list here is
    /// exactly what a max-only engine misses.
    pub fn gaps_below_from(&self) -> Vec<i64> {
        self.pending
            .iter()
            .copied()
            .filter(|v| *v < self.from)
            .collect()
    }
}

/// Verifies the shipped bytes against the frozen digests.
///
/// A failure means the build was tampered with on disk, not that a database is
/// bad, so it surfaces as an internal error.
pub fn verify_catalog(kind: DatabaseKind) -> Result<(), StorageError> {
    // Both catalogs are tiny; hashing them once per process keeps a workspace
    // scan from re-hashing every migration file per database.
    static PROBLEMS: LazyLock<[Option<String>; 2]> = LazyLock::new(|| {
        [
            catalog_problem(DatabaseKind::Global),
            catalog_problem(DatabaseKind::Project),
        ]
    });
    let index = match kind {
        DatabaseKind::Global => 0,
        DatabaseKind::Project => 1,
    };
    match &PROBLEMS[index] {
        Some(message) => Err(StorageError::internal(message.clone())),
        None => Ok(()),
    }
}

fn catalog_problem(kind: DatabaseKind) -> Option<String> {
    let mut previous = 0;
    for entry in kind.catalog() {
        if entry.version <= previous {
            return Some(format!(
                "{kind} catalog is not ordered: {} follows {}",
                entry.version, previous
            ));
        }
        previous = entry.version;
        let actual = sha256::hex_digest(entry.sql.as_bytes());
        if actual != entry.checksum {
            return Some(format!(
                "{kind} migration {}_{} does not match its frozen checksum",
                pad_version(entry.version),
                entry.name
            ));
        }
    }
    match kind.catalog().last() {
        None => Some(format!("{kind} catalog is empty")),
        Some(last) if last.version != kind.target() => Some(format!(
            "{kind} target {} is not the highest shipped version {}",
            kind.target(),
            last.version
        )),
        Some(_) => None,
    }
}

/// Reads `schema_migrations` read-only.
///
/// Returns `(has_table, rows)`. A file with no such table is not a ResearchOS
/// database; callers must not treat it as an empty one.
pub fn read_history(conn: &Connection) -> Result<(bool, Vec<AppliedVersion>), StorageError> {
    if !table_exists(conn, "schema_migrations")? {
        return Ok((false, Vec::new()));
    }
    let mut statement = conn
        .prepare(
            "SELECT version, name, checksum, applied_at FROM schema_migrations ORDER BY version",
        )
        .map_err(|error| {
            StorageError::internal(format!("cannot read schema_migrations: {error}"))
        })?;
    let rows = statement
        .query_map([], |row| {
            Ok(AppliedVersion {
                version: row.get(0)?,
                name: row.get(1)?,
                checksum: row.get(2)?,
                applied_at: row.get(3)?,
            })
        })
        .map_err(|error| StorageError::internal(format!("cannot read schema_migrations: {error}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            StorageError::internal(format!("cannot read schema_migrations: {error}"))
        })?;
    Ok((true, rows))
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, StorageError> {
    let count: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get(0),
        )
        .map_err(|error| StorageError::internal(format!("cannot read sqlite_master: {error}")))?;
    Ok(count > 0)
}

fn history_columns(conn: &Connection) -> Result<Vec<String>, StorageError> {
    let mut statement = conn
        .prepare("PRAGMA table_info(schema_migrations)")
        .map_err(|error| {
            StorageError::internal(format!("cannot read schema_migrations columns: {error}"))
        })?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|error| {
            StorageError::internal(format!("cannot read schema_migrations columns: {error}"))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            StorageError::internal(format!("cannot read schema_migrations columns: {error}"))
        })?;
    Ok(names)
}

/// Names of objects present in the database, FTS5 shadow tables included; the
/// required sets never name a shadow table, so the extra entries are unused.
fn present_objects(conn: &Connection) -> Result<Vec<(String, String)>, StorageError> {
    let mut statement = conn
        .prepare("SELECT type, name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'")
        .map_err(|error| StorageError::internal(format!("cannot read sqlite_master: {error}")))?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|error| StorageError::internal(format!("cannot read sqlite_master: {error}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| StorageError::internal(format!("cannot read sqlite_master: {error}")))?;
    Ok(rows)
}

/// Objects from `set` that the database does not have.
pub fn missing_objects(
    conn: &Connection,
    set: ObjectSet,
) -> Result<Vec<PreflightIssue>, StorageError> {
    let present = present_objects(conn)?;
    let mut missing = Vec::new();
    for (kind, names) in [
        (ObjectKind::Table, set.tables),
        (ObjectKind::Index, set.indexes),
        (ObjectKind::Trigger, set.triggers),
    ] {
        let sqlite_type = kind.as_str();
        for name in names {
            let found = present
                .iter()
                .any(|(kind, present_name)| kind == sqlite_type && present_name == name);
            if !found {
                missing.push(PreflightIssue::MissingObject {
                    kind,
                    name: (*name).to_string(),
                });
            }
        }
    }
    Ok(missing)
}

/// Inspects one database file without writing anything.
///
/// Never fails: a missing or unreadable file is reported as an issue, so a
/// health scan can list every project instead of stopping at the first bad one.
pub fn inspect(path: &Path, kind: DatabaseKind) -> Preflight {
    let mut report = Preflight {
        kind,
        path: path.to_path_buf(),
        exists: path.is_file(),
        has_history: false,
        version: 0,
        target: kind.target(),
        recorded: 0,
        pending: kind.catalog().iter().map(|entry| entry.version).collect(),
        issues: Vec::new(),
    };
    if !report.exists {
        report.pending.clear();
        report.issues.push(PreflightIssue::DatabaseMissing);
        return report;
    }

    let conn = match open_read_only(path, kind) {
        Ok(conn) => conn,
        Err(error) => {
            report.pending.clear();
            report.issues.push(PreflightIssue::OpenFailed {
                reason: error.message().to_string(),
            });
            return report;
        }
    };

    let mut structure = Vec::new();
    match missing_objects(&conn, kind.foundation()) {
        Ok(missing) => structure.extend(missing),
        Err(error) => report.issues.push(PreflightIssue::OpenFailed {
            reason: error.message().to_string(),
        }),
    }

    let (has_table, rows) = match read_history(&conn) {
        Ok(state) => state,
        Err(error) => {
            report.issues.push(PreflightIssue::OpenFailed {
                reason: error.message().to_string(),
            });
            return report;
        }
    };
    report.has_history = has_table;
    if has_table {
        match history_columns(&conn) {
            Ok(columns) => {
                for required in ["version", "name", "checksum", "applied_at"] {
                    if !columns.iter().any(|column| column == required) {
                        report
                            .issues
                            .push(PreflightIssue::MissingHistoryColumn { column: required });
                    }
                }
            }
            Err(error) => report.issues.push(PreflightIssue::OpenFailed {
                reason: error.message().to_string(),
            }),
        }
    }

    report.recorded = rows.len();
    report.version = rows.iter().map(|row| row.version).max().unwrap_or(0);
    if !has_table {
        report.pending.clear();
        report.issues.push(PreflightIssue::MissingHistoryTable);
        report.issues.extend(structure);
        return report;
    }

    if report.version > report.target {
        report.issues.push(PreflightIssue::VersionTooNew {
            version: report.version,
            target: report.target,
        });
    }
    for row in &rows {
        match kind.catalog_entry(row.version) {
            None => report
                .issues
                .push(PreflightIssue::RecordedMigrationUnknown {
                    version: row.version,
                    name: row.name.clone(),
                }),
            Some(entry) if entry.checksum != row.checksum => {
                report.issues.push(PreflightIssue::ChecksumMismatch {
                    version: row.version,
                    name: entry.name.to_string(),
                })
            }
            Some(_) => {}
        }
    }

    let recorded: Vec<i64> = rows.iter().map(|row| row.version).collect();
    report.pending = kind
        .catalog()
        .iter()
        .map(|entry| entry.version)
        .filter(|version| !recorded.contains(version))
        .collect();
    if report.pending.is_empty() {
        match missing_objects(&conn, kind.target_objects()) {
            Ok(missing) => structure = missing,
            Err(error) => report.issues.push(PreflightIssue::OpenFailed {
                reason: error.message().to_owned(),
            }),
        }
    }
    report.issues.extend(structure);
    report
}

/// Inspects one database and turns the first blocking issue into an error.
///
/// Callers use this before any write to the workspace. `Ok` means every
/// migration this database needs can be planned; it does not mean the database
/// is already current.
pub fn preflight(path: &Path, kind: DatabaseKind) -> Result<Preflight, StorageError> {
    verify_catalog(kind)?;
    let report = inspect(path, kind);
    match report.refusal() {
        Some(refusal) => Err(refusal),
        None => Ok(report),
    }
}

/// Opens an existing database without any ability to write, and without
/// creating it when it is absent.
///
/// Sets only connection-scoped parameters: the file's journal mode, its
/// `synchronous` setting and its bytes stay as they are, so a preflight of a
/// user workspace cannot modify it.
pub fn open_read_only(path: &Path, kind: DatabaseKind) -> Result<Connection, StorageError> {
    if !path.is_file() {
        return Err(StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!("{kind} database file is missing; refusing to create it"),
        )
        .at(kind, path));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| {
        StorageError::internal(format!("cannot open {} read-only: {error}", kind)).at(kind, path)
    })?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| StorageError::internal(format!("cannot set busy_timeout: {error}")))?;
    conn.execute_batch("PRAGMA foreign_keys = ON")
        .map_err(|error| StorageError::internal(format!("cannot set foreign_keys: {error}")))?;
    Ok(conn)
}

/// Opens an existing database for writing and applies the write parameters.
///
/// `SQLITE_OPEN_CREATE` is deliberately absent: an ordinary open of a missing
/// `project.db` must fail instead of producing an empty database that later
/// looks like a real project.
pub fn open_for_write(path: &Path, kind: DatabaseKind) -> Result<Connection, StorageError> {
    if !path.is_file() {
        return Err(StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!("{} database file is missing; refusing to create it", kind),
        )
        .at(kind, path));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| {
        StorageError::internal(format!("cannot open {} for writing: {error}", kind)).at(kind, path)
    })?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| StorageError::internal(format!("cannot set busy_timeout: {error}")))?;
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL")
        .map_err(|error| StorageError::internal(format!("cannot set write parameters: {error}")))?;
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(|error| StorageError::internal(format!("cannot set journal_mode: {error}")))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::internal(format!(
            "journal_mode stayed {journal_mode}, expected wal"
        ))
        .at(kind, path));
    }
    Ok(conn)
}

/// Build only a new database. Existing files still go through preflight and the
/// verified rollback path. An interrupted initialization never publishes a
/// partial schema or truncates an existing file.
pub fn initialize_database(path: &Path, kind: DatabaseKind) -> Result<(), StorageError> {
    verify_catalog(kind)?;
    let dir=path.parent().ok_or_else(||StorageError::new(StorageCode::Conflict, "Missing parent directory"))?;
    let file=tempfile::NamedTempFile::new_in(dir).map_err(|e|StorageError::internal(e.to_string()))?;
    let temp=file.into_temp_path();
    let db=open_for_write(&temp,kind)?;
    for entry in kind.catalog() {
        upgrade::apply_one(&db,kind,&temp,entry)?;
    }
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(|e|StorageError::internal(e.to_string()))?;
    db.close().map_err(|(_,e)| StorageError::internal(e.to_string()))?;
    let check=preflight(&temp,kind)?;
    if !check.plan()?.is_empty() {
        return Err(StorageError::internal("database initialization is incomplete"));
    }
    temp.persist_noclobber(path).map_err(|e|StorageError::new(StorageCode::Conflict, e.to_string()))?;
    Ok(())
}
