//! The single workspace session.
//!
//! One session owns at most one open workspace. Handles are keyed by the
//! session's generation code ([`WorkspaceId`]): a request that still carries
//! the code of a workspace that has since been replaced is refused instead of
//! touching the new workspace's databases.
//!
//! Every connection is opened exactly once and guarded by its own mutex, so
//! access to one database is serialised while the session keeps reading other
//! databases of the same workspace. Nothing here creates a database: a missing
//! `project.db` is a refusal, not an empty project.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::Connection;
use serde_json::Value;

use crate::contracts::context::WorkspaceId;
use crate::contracts::error::{AppError, ErrorCode};
use crate::contracts::ports::{WorkspacePort, WorkspaceStatus};

use super::clock;
use super::generation;
use super::workspace::{self, registered_projects, ProjectRow, ScanReport};
use super::{
    open_for_write, pad_version, preflight, read_history, DatabaseKind, StorageCode, StorageError,
};

/// Called before each migration is applied. Tests interrupt an upgrade with it;
/// production leaves it at `None`.
pub type UpgradeHook = Arc<dyn Fn(&Path, i64) -> Result<(), StorageError> + Send + Sync + 'static>;

#[derive(Clone, Default)]
pub struct SessionOptions {
    /// Where rollback points go. `None` uses the platform cache directory.
    pub snapshot_root: Option<PathBuf>,
    pub upgrade_hook: Option<UpgradeHook>,
}

impl std::fmt::Debug for SessionOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionOptions")
            .field("snapshot_root", &self.snapshot_root)
            .field("upgrade_hook", &self.upgrade_hook.is_some())
            .finish()
    }
}

/// One open database. The mutex is the per-database serialisation point.
pub struct DbHandle {
    kind: DatabaseKind,
    path: PathBuf,
    connection: Mutex<Connection>,
    suspended: AtomicBool,
}

impl DbHandle {
    fn new(kind: DatabaseKind, path: PathBuf, connection: Connection) -> Self {
        Self {
            kind,
            path,
            connection: Mutex::new(connection),
            suspended: AtomicBool::new(false),
        }
    }

    pub fn kind(&self) -> DatabaseKind {
        self.kind
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs `f` while holding this database's lock. The lock is not reentrant:
    /// a nested call on the same handle blocks forever.
    pub fn with<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let guard = self.lock()?;
        if self.suspended.load(Ordering::Acquire) {
            return Err(StorageError::new(StorageCode::NotWorkspace, "工作区已切换"));
        }
        f(&guard)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, StorageError> {
        self.connection.lock().map_err(|_| {
            StorageError::internal(format!(
                "{} database connection is poisoned",
                self.path.display()
            ))
        })
    }
}

/// A project as the list/open commands report it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectView {
    pub project_id: String,
    pub name: String,
    pub db_path: PathBuf,
    pub open: bool,
}

/// One `settings` / `project_settings` row, `value` decoded when it is JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingEntry {
    pub key: String,
    pub value: Value,
    pub updated_at: String,
}

struct OpenWorkspace {
    id: WorkspaceId,
    root: PathBuf,
    global: Arc<DbHandle>,
    projects: BTreeMap<String, Arc<DbHandle>>,
    /// Recoverable migration metadata differences.
    warnings: Vec<String>,
}

pub struct WorkspaceSession {
    state: Mutex<Option<OpenWorkspace>>,
    generation: AtomicU64,
    options: SessionOptions,
}

/// Temporarily withdraw a generation after the renderer and plugins have
/// flushed. A failed copy reinstates the same handles and generation. Handles
/// retained by a background worker refuse access while suspended or retired.
pub(super) struct Suspended<'a> {
    session: &'a WorkspaceSession,
    saved: Option<OpenWorkspace>,
}
impl Drop for Suspended<'_> {
    fn drop(&mut self) {
        if let Some(old) = self.saved.take() {
            let mut state = self.session.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_none() {
                for handle in std::iter::once(&old.global).chain(old.projects.values()) {
                    handle.suspended.store(false, Ordering::Release);
                }
                *state = Some(old);
            }
        }
    }
}
impl WorkspaceSession {
    pub(super) fn suspend(&self, id: &WorkspaceId) -> Result<Suspended<'_>, StorageError> {
        let mut state = self.lock()?;
        if state.as_ref().map(|w| &w.id) != Some(id) {
            return Err(StorageError::new(StorageCode::NotWorkspace, "工作区已切换"));
        }
        let suspended = Suspended {
            session: self,
            saved: state.take(),
        };
        drop(state);
        if let Some(old) = suspended.saved.as_ref() {
            for handle in std::iter::once(&old.global).chain(old.projects.values()) {
                handle.suspended.store(true, Ordering::Release);
                // Refuse to race with an in-flight transaction or wait on a
                // worker which is attempting to reenter the workspace.
                let _guard = handle.connection.try_lock().map_err(|_| {
                    StorageError::new(StorageCode::Conflict, "数据库仍在使用，请稍后重试")
                })?;
            }
        }
        Ok(suspended)
    }
}

impl Default for WorkspaceSession {
    fn default() -> Self {
        Self::new(SessionOptions::default())
    }
}

impl WorkspaceSession {
    pub fn new(options: SessionOptions) -> Self {
        Self {
            state: Mutex::new(None),
            generation: AtomicU64::new(0),
            options,
        }
    }

    pub fn with_snapshot_root(snapshot_root: PathBuf) -> Self {
        Self::new(SessionOptions {
            snapshot_root: Some(snapshot_root),
            upgrade_hook: None,
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Option<OpenWorkspace>>, StorageError> {
        self.state
            .lock()
            .map_err(|_| StorageError::internal("workspace session is poisoned"))
    }

    /// Generation code of the open workspace.
    pub fn current(&self) -> Option<WorkspaceId> {
        self.lock()
            .ok()
            .and_then(|state| state.as_ref().map(|workspace| workspace.id.clone()))
    }

    pub fn root(&self) -> Option<PathBuf> {
        self.lock()
            .ok()
            .and_then(|state| state.as_ref().map(|workspace| workspace.root.clone()))
    }

    /// Refuses a request that belongs to a workspace generation which is no
    /// longer open. `None` (no generation attached) is allowed: `status` and
    /// `open` must work before anything is attached.
    pub fn ensure_generation(&self, id: &WorkspaceId) -> Result<(), StorageError> {
        let current = self.current();
        match current {
            Some(current) if &current == id => Ok(()),
            Some(_) => Err(StorageError::new(
                StorageCode::NotWorkspace,
                format!(
                    "workspace generation {} is no longer open; the request was discarded",
                    id
                ),
            )),
            None => Err(StorageError::new(
                StorageCode::NotWorkspace,
                format!("workspace generation {} is not open", id),
            )),
        }
    }

    /// Opens an existing workspace. Never initialises one: a missing marker, a
    /// missing `global.db` or a missing `project.db` is a refusal.
    pub fn open(&self, root: &Path) -> Result<WorkspaceStatus, StorageError> {
        let root = generation::recover(root)?;
        let plans = generation::preflight_workspace(&root)?;
        let warnings = if plans.values().any(|plan| !plan.is_empty()) {
            let snapshots = self.snapshot_root_for(&root)?;
            generation::upgrade(
                &root,
                &plans,
                &snapshots,
                self.options.upgrade_hook.as_ref(),
            )?
        } else {
            Vec::new()
        };
        let global_path = workspace::global_db(&root);
        workspace::ensure_database(&root, &global_path)?;
        let conn = open_for_write(&global_path, DatabaseKind::Global)?;
        let global = Arc::new(DbHandle::new(DatabaseKind::Global, global_path, conn));
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let id = WorkspaceId::new(format!("workspace-{generation}"));
        let projects = BTreeMap::new();
        let workspace = OpenWorkspace {
            id,
            root: root.clone(),
            global,
            projects,
            warnings,
        };
        let status = Self::status_of(&workspace)?;
        {
            let mut state = self.lock()?;
            // Replacing the state drops the previous handles, which releases
            // the old workspace's connections and invalidates its generation.
            *state = Some(workspace);
        }
        Ok(status)
    }

    /// Rollback-point directory for `root`: a configured directory wins,
    /// otherwise the machine-wide cache is split per workspace.
    fn snapshot_root_for(&self, root: &Path) -> Result<PathBuf, StorageError> {
        match self.options.snapshot_root.as_deref() {
            Some(path) => Ok(path.to_path_buf()),
            None => {
                let base = workspace::default_snapshot_root().ok_or_else(|| {
                    StorageError::new(
                        StorageCode::Conflict,
                        "no rollback-point directory is available for this platform",
                    )
                })?;
                Ok(workspace::workspace_snapshot_dir(&base, root))
            }
        }
    }

    fn status_of(workspace: &OpenWorkspace) -> Result<WorkspaceStatus, StorageError> {
        let (version, project_count) = workspace.global.with(|conn| {
            let (_, rows) = read_history(conn)?;
            let version = rows.iter().map(|row| row.version).max().unwrap_or(0);
            Ok((version, workspace::project_count(conn)?))
        })?;
        let name = workspace
            .root
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        Ok(WorkspaceStatus {
            root: Some(workspace.root.to_string_lossy().to_string()),
            name,
            initialized: true,
            marker_version: Some(workspace::MARKER_SCHEMA_VERSION as u32),
            // `schemaVersion` is the recorded version, not the target: the UI
            // shows an already-current workspace as current.
            schema_version: Some(version.max(0) as u32),
            open: true,
            project_count,
            warnings: workspace.warnings.clone(),
        })
    }

    pub fn status(&self) -> Result<WorkspaceStatus, StorageError> {
        let state = self.lock()?;
        match state.as_ref() {
            None => Ok(WorkspaceStatus::closed()),
            Some(workspace) => Self::status_of(workspace),
        }
    }

    /// Releases every handle. The generation code is invalidated by the next
    /// open assigning a new one.
    pub fn close(&self) -> Result<WorkspaceStatus, StorageError> {
        let mut state = self.lock()?;
        // Dropping the handles checkpoints the WAL and closes the files.
        *state = None;
        Ok(WorkspaceStatus::closed())
    }

    fn require_open<'a>(
        &'a self,
        state: &'a mut Option<OpenWorkspace>,
    ) -> Result<&'a mut OpenWorkspace, StorageError> {
        state
            .as_mut()
            .ok_or_else(|| StorageError::new(StorageCode::NotWorkspace, "no workspace is open"))
    }

    pub fn handle(
        &self,
        id: &WorkspaceId,
        kind: DatabaseKind,
    ) -> Result<Arc<DbHandle>, StorageError> {
        self.ensure_generation(id)?;
        let state = self.lock()?;
        let workspace = state
            .as_ref()
            .ok_or_else(|| StorageError::new(StorageCode::NotWorkspace, "no workspace is open"))?;
        match kind {
            DatabaseKind::Global => Ok(workspace.global.clone()),
            DatabaseKind::Project => Err(StorageError::new(
                StorageCode::NotWorkspace,
                "a project database needs a project id; use project_handle",
            )),
        }
    }

    /// Projects in desktop order, with `open` reflecting live handles.
    pub fn projects(
        &self,
        id: &WorkspaceId,
        include_archived: bool,
    ) -> Result<Vec<ProjectView>, StorageError> {
        self.ensure_generation(id)?;
        let state = self.lock()?;
        let workspace = state
            .as_ref()
            .ok_or_else(|| StorageError::new(StorageCode::NotWorkspace, "no workspace is open"))?;
        let rows: Vec<ProjectRow> = workspace
            .global
            .with(|conn| registered_projects(conn, include_archived))?;
        Ok(rows
            .into_iter()
            .map(|row| ProjectView {
                db_path: workspace::project_db(&workspace.root, &row.id),
                open: workspace.projects.contains_key(&row.id),
                project_id: row.id,
                name: row.name,
            })
            .collect())
    }

    /// Opens a project already verified with the entire generation. A missing or
    /// unregistered project is refused and left on disk exactly as it was.
    pub fn open_project(
        &self,
        id: &WorkspaceId,
        project_id: &str,
    ) -> Result<ProjectView, StorageError> {
        self.ensure_generation(id)?;
        let mut state = self.lock()?;
        let workspace = self.require_open(&mut state)?;
        if let Some(handle) = workspace.projects.get(project_id) {
            let name = workspace
                .global
                .with(|conn| workspace::project_name(conn, project_id))?
                .unwrap_or_default();
            return Ok(ProjectView {
                project_id: project_id.to_string(),
                name,
                db_path: handle.path().to_path_buf(),
                open: true,
            });
        }
        let name = workspace
            .global
            .with(|conn| workspace::project_name(conn, project_id))?
            .ok_or_else(|| {
                StorageError::new(
                    StorageCode::NotFound,
                    format!("project {project_id} is not registered"),
                )
            })?;
        workspace::ensure_project_id(project_id)?;
        let path = workspace::project_db(&workspace.root, project_id);
        workspace::ensure_database(&workspace.root, &path)?;
        if !path.is_file() {
            return Err(StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("{} is missing; refusing to create it", path.display()),
            )
            .at(DatabaseKind::Project, &path));
        }
        let plan = preflight(&path, DatabaseKind::Project)
            .and_then(|report| report.plan())
            .map_err(|error| error.detail("projectId", project_id.to_string()))?;
        if !plan.is_empty() {
            return Err(StorageError::new(
                StorageCode::Conflict,
                "project history changed since preflight; reopen the entire workspace to upgrade safely",
            ).at(DatabaseKind::Project, &path));
        }
        let conn = open_for_write(&path, DatabaseKind::Project)?;
        let handle = Arc::new(DbHandle::new(DatabaseKind::Project, path.clone(), conn));
        workspace.projects.insert(project_id.to_string(), handle);
        Ok(ProjectView {
            project_id: project_id.to_string(),
            name,
            db_path: path,
            open: true,
        })
    }

    /// Drops one project handle. Closing an unopened project is a no-op, as in
    /// the desktop handler.
    pub fn close_project(&self, id: &WorkspaceId, project_id: &str) -> Result<(), StorageError> {
        self.ensure_generation(id)?;
        let mut state = self.lock()?;
        let workspace = self.require_open(&mut state)?;
        workspace.projects.remove(project_id);
        Ok(())
    }

    /// Handle of an open project, for domains that already hold the session.
    pub fn project_handle(
        &self,
        id: &WorkspaceId,
        project_id: &str,
    ) -> Result<Arc<DbHandle>, StorageError> {
        self.ensure_generation(id)?;
        let state = self.lock()?;
        let workspace = state
            .as_ref()
            .ok_or_else(|| StorageError::new(StorageCode::NotWorkspace, "no workspace is open"))?;
        workspace.projects.get(project_id).cloned().ok_or_else(|| {
            StorageError::new(
                StorageCode::NotWorkspace,
                format!("project {project_id} is not open"),
            )
        })
    }

    pub fn scan(&self, id: &WorkspaceId) -> Result<ScanReport, StorageError> {
        self.ensure_generation(id)?;
        let root = self
            .root()
            .ok_or_else(|| StorageError::new(StorageCode::NotWorkspace, "no workspace is open"))?;
        workspace::scan_workspace(&root)
    }

    pub fn scan_root(root: &Path) -> Result<ScanReport, StorageError> {
        workspace::scan_workspace(root)
    }

    pub fn workspace_setting(
        &self,
        id: &WorkspaceId,
        key: &str,
    ) -> Result<Option<SettingEntry>, StorageError> {
        ensure_setting_key(key)?;
        let handle = self.handle(id, DatabaseKind::Global)?;
        read_setting(&handle, "settings", key)
    }

    pub fn project_setting(
        &self,
        id: &WorkspaceId,
        project_id: &str,
        key: &str,
    ) -> Result<Option<SettingEntry>, StorageError> {
        ensure_setting_key(key)?;
        let handle = match self.project_handle(id, project_id) {
            Ok(handle) => handle,
            Err(error) if error.code() == StorageCode::NotWorkspace => {
                // Opening through the port is idempotent; the row must exist
                // first, so this still cannot fabricate a database.
                self.open_project(id, project_id)?;
                self.project_handle(id, project_id)?
            }
            Err(error) => return Err(error),
        };
        read_setting(&handle, "project_settings", key)
    }

    /// Reads the recorded version of the global database, for diagnostics.
    pub fn global_schema(&self, id: &WorkspaceId) -> Result<i64, StorageError> {
        let handle = self.handle(id, DatabaseKind::Global)?;
        handle.with(|conn| {
            let (_, rows) = read_history(conn)?;
            Ok(rows.iter().map(|row| row.version).max().unwrap_or(0))
        })
    }
}

fn read_setting(
    handle: &DbHandle,
    table: &str,
    key: &str,
) -> Result<Option<SettingEntry>, StorageError> {
    handle.with(|conn| {
        let mut statement = conn
            .prepare(&format!(
                "SELECT key, value, updated_at FROM {table} WHERE key = ?1"
            ))
            .map_err(|error| {
                StorageError::new(
                    StorageCode::WorkspaceCorrupt,
                    format!("cannot read {table}: {error}"),
                )
            })?;
        let mut rows = statement.query([key]).map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read {table}: {error}"),
            )
        })?;
        let row = rows.next().map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read {table}: {error}"),
            )
        })?;
        let Some(row) = row else { return Ok(None) };
        let key: String = row.get(0).map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read {table}: {error}"),
            )
        })?;
        let raw: String = row.get(1).map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read {table}: {error}"),
            )
        })?;
        let updated_at: String = row.get(2).map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read {table}: {error}"),
            )
        })?;
        let value = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
        Ok(Some(SettingEntry {
            key,
            value,
            updated_at,
        }))
    })
}

/// `packages/core/src/settings.ts`: module segment plus at least one dot
/// segment, lowercase.
pub fn is_valid_setting_key(key: &str) -> bool {
    let mut segments = key.split('.');
    let Some(module) = segments.next() else {
        return false;
    };
    let module_ok = !module.is_empty()
        && module.as_bytes()[0].is_ascii_lowercase()
        && module
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if !module_ok {
        return false;
    }
    let mut count = 0;
    for segment in segments {
        count += 1;
        if segment.is_empty() {
            return false;
        }
        let mut bytes = segment.bytes();
        let first_ok = bytes
            .next()
            .map(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            .unwrap_or(false);
        if !first_ok {
            return false;
        }
        if !segment.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        }) {
            return false;
        }
    }
    count > 0
}

fn ensure_setting_key(key: &str) -> Result<(), StorageError> {
    if is_valid_setting_key(key) {
        return Ok(());
    }
    Err(StorageError::new(
        StorageCode::InvalidSettingKey,
        format!("settings: invalid key {key:?}"),
    ))
}

/// Maps a storage refusal onto the shared closed error-code set.
pub fn to_app_error(error: &StorageError) -> AppError {
    let code = match error.code() {
        StorageCode::SchemaTooNew => ErrorCode::SchemaTooNew,
        StorageCode::MigrationTampered => ErrorCode::MigrationTampered,
        StorageCode::WorkspaceCorrupt => ErrorCode::WorkspaceCorrupt,
        StorageCode::NotWorkspace => ErrorCode::NotWorkspace,
        StorageCode::NotFound => ErrorCode::NotFound,
        StorageCode::InvalidSettingKey => ErrorCode::InvalidSettingKey,
        StorageCode::Conflict => ErrorCode::Conflict,
        StorageCode::Internal => ErrorCode::Internal,
    };
    let mut app = AppError::new(code, error.to_string()).detail("advice", advice(error.code()));
    if let Some(kind) = error.kind() {
        app = app.detail("kind", kind.to_string());
    }
    if let Some(path) = error.path() {
        app = app.detail("path", path.to_string_lossy().to_string());
    }
    for (key, value) in error.details() {
        app = app.detail(*key, value.clone());
    }
    app
}

/// One actionable sentence per refusal, so callers never have to guess.
fn advice(code: StorageCode) -> &'static str {
    match code {
        StorageCode::SchemaTooNew => {
            "upgrade ResearchOS, or restore this database from a rollback point taken before the newer version ran"
        }
        StorageCode::MigrationTampered => {
            "restore this database from a rollback point; never edit schema_migrations by hand"
        }
        StorageCode::WorkspaceCorrupt => {
            "restore the missing file (or its registry entry) from a backup, then reopen the workspace"
        }
        StorageCode::NotWorkspace => "open a ResearchOS workspace first",
        StorageCode::NotFound => "check the project id against workspace.projects.list",
        StorageCode::InvalidSettingKey => "use keys shaped like module.name",
        StorageCode::Conflict => {
            "close other writers, check paths and rollback-point space, then retry"
        }
        StorageCode::Internal => "retry; if it persists, collect diagnostics.integrity",
    }
}

impl WorkspacePort for WorkspaceSession {
    fn current(&self) -> Option<WorkspaceId> {
        WorkspaceSession::current(self)
    }

    fn status(&self) -> Result<WorkspaceStatus, AppError> {
        WorkspaceSession::status(self).map_err(|error| to_app_error(&error))
    }

    fn open(&self, root: &str) -> Result<WorkspaceStatus, AppError> {
        WorkspaceSession::open(self, Path::new(root)).map_err(|error| to_app_error(&error))
    }

    fn close(&self) -> Result<WorkspaceStatus, AppError> {
        WorkspaceSession::close(self).map_err(|error| to_app_error(&error))
    }
}

/// Current time in the storage layout, for reports.
pub fn now_timestamp() -> String {
    clock::format_timestamp(clock::now_ms())
}

/// `0001`-style version for messages built outside the storage module.
pub fn version_label(version: i64) -> String {
    pad_version(version)
}
