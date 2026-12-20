//! Workspace capture, local snapshots, and encrypted v1 S3 archives.
//! All registered databases and managed files are verified before publication.
//! Device settings, active jobs, plugin data and provider credentials are removed.
//! Local snapshots retain the original on-disk format for existing users.
mod attachments;
mod engine;
mod s3;
mod schedule;
mod vault;
pub(super) use attachments::{verify_attachments, verify_paper_references};
pub use s3::ObjectStore;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::contracts::{AppError, ErrorCode, JobPort, JobRequest, RequestContext, WorkspaceId};
use crate::services::jobs::{JobRunContext, JobRunner, JobTracker};
use crate::storage::session::to_app_error;
use crate::storage::{
    self, sha256, DatabaseKind, StorageCode, StorageError, WorkspaceSession, TARGET_GLOBAL,
    TARGET_PROJECT,
};

use crate::shell::flush::FlushReason;
use crate::shell::host::ShellHost;
use crate::shell::window::{await_flush, begin_flush, ShellState};

/// Job kind of one backup run.
pub const BACKUP_JOB: &str = "backup.save";
/// Manifest format this build writes and accepts.
pub const MANIFEST_FORMAT: u32 = 1;
const GLOBAL_SETTINGS_KEPT: &[&str] = &[
    "weekly.week_start_day",
    "weekly.max_digest_events",
    "weekly.default_period",
    "weekly.timezone",
    "weekly.skills",
    "weekly.skill_default",
];
const GLOBAL_PRIVATE_TABLES: &[&str] = &[
    "mcp_confirmation",
    "mcp_job",
    "mcp_client",
    "mcp_idempotency",
    "plugin_watched_dirs",
    "plugin_kv",
    "plugins",
    "plugin_registries",
    "role_assignments",
    "provider_models",
    "providers",
    "paper_index_jobs",
];
const PROJECT_PRIVATE_TABLES: &[&str] = &["index_jobs", "paper_reading_jobs"];
const EXCLUDED: &[&str] = &[
    "external-files",
    "exports",
    "device-settings",
    "credentials",
    "plugin-data",
    "active-jobs",
];

/// The renderer's `app.flush` confirmation for a backup. `Ok(())` means the
/// renderer confirmed *this exact* request; failed, stale and timed-out
/// handshakes are errors and no backup starts.
pub trait BackupFlush: Send + Sync {
    fn confirm_backup(&self) -> Result<(), AppError>;
}

/// The real A2 handshake: `begin_flush(Backup)` emits `app.flush` with a
/// `requestId`, `await_flush` only accepts an acknowledgement carrying that id.
pub struct ShellBackupFlush {
    state: Arc<ShellState>,
    host: Arc<dyn ShellHost>,
}

impl ShellBackupFlush {
    pub fn new(state: Arc<ShellState>, host: Arc<dyn ShellHost>) -> Self {
        Self { state, host }
    }
}

impl BackupFlush for ShellBackupFlush {
    fn confirm_backup(&self) -> Result<(), AppError> {
        let ticket = begin_flush(self.state.as_ref(), self.host.as_ref(), FlushReason::Backup)?;
        await_flush(self.state.as_ref(), &ticket)
    }
}

/// Deterministic failure-injection seam on the production path. Production uses
/// [`NoFault`]; tests substitute a plan that reports a small free-space value or
/// fails a write, and the engine reacts exactly as it does to the real OS error.
pub trait BackupFault: Send + Sync {
    /// Overrides the free-space probe. `None` keeps the real probe.
    fn free_bytes(&self, destination: &Path) -> Option<u64> {
        let _ = destination;
        None
    }

    /// Called before each write. An error aborts the backup before the bytes
    /// land, so a refused destination never produces a partial manifest.
    fn before_write(&self, logical: &str) -> Result<(), AppError> {
        let _ = logical;
        Ok(())
    }

    /// Called after one file was copied, for cancellation and mid-copy faults.
    fn after_copy(&self, logical: &str) {
        let _ = logical;
    }
}

/// Default seam: no injection at all.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoFault;

impl BackupFault for NoFault {}

/// One local backup destination, resolved from the shared remote shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub bucket: String,
    pub prefix: String,
    pub region: String,
    pub profile: String,
    pub endpoint: String,
}

/// Parsed `BackupRequest` (`remote` + `recovery`).
#[derive(Clone, Debug)]
pub struct Access {
    pub remote: Remote,
    pub recovery_hash: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub format: u32,
    pub id: String,
    pub workspace: String,
    pub root_name: String,
    pub app_version: String,
    pub created: String,
    pub days: u32,
    pub recovery_hash: String,
    pub bytes: u64,
    pub files: usize,
    pub global_version: i64,
    pub project_version: i64,
    pub databases: Vec<DatabaseEntry>,
    pub entries: Vec<FileEntry>,
    pub excluded: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabaseEntry {
    pub logical: String,
    pub kind: String,
    pub version: i64,
    pub bytes: u64,
    pub sha256: String,
    pub entry: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileEntry {
    pub logical: String,
    pub entry: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Default)]
struct RunState {
    owner: Option<WorkspaceId>,
    pending: Option<(String, vault::Vault)>,
    cancel: Option<crate::contracts::CancellationToken>,
    active: Option<String>,
    done: u64,
    total: u64,
    last: Option<String>,
    failed: bool,
}

/// Shared capture state: also the object the backup runner talks to.
pub struct BackupCore {
    session: Arc<WorkspaceSession>,
    fault: Arc<dyn BackupFault>,
    state: std::sync::Mutex<RunState>,
}

impl BackupCore {
    fn workspace(&self) -> Result<(WorkspaceId, PathBuf, String), AppError> {
        let id = self
            .session
            .current()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "工作区未打开，无法备份"))?;
        let root = self
            .session
            .root()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "工作区未打开，无法备份"))?;
        let status = self
            .session
            .status()
            .map_err(|error| to_app_error(&error))?;
        let name = if status.name.is_empty() {
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            status.name
        };
        Ok((id, root, name))
    }

    fn project_ids(&self, id: &WorkspaceId) -> Result<Vec<String>, AppError> {
        let projects = self
            .session
            .projects(id, true)
            .map_err(|error| to_app_error(&error))?;
        Ok(projects
            .into_iter()
            .map(|project| project.project_id)
            .collect())
    }

    fn free_bytes(&self, destination: &Path) -> Option<u64> {
        self.fault
            .free_bytes(destination)
            .or_else(|| real_free_bytes(destination))
    }

    /// Creates the destination and proves it is writable before a job exists.
    fn prepare_destination(&self, destination: &Path) -> Result<(), AppError> {
        if destination.exists() && !destination.is_dir() {
            return Err(backup_error(format!(
                "backup destination {} is a file, not a directory",
                destination.display()
            )));
        }
        fs::create_dir_all(destination).map_err(|error| {
            backup_error(format!(
                "backup destination {} cannot be created: {error}",
                destination.display()
            ))
        })?;
        let probe = destination.join(format!(".probe-{}", unique_id()));
        if let Err(error) = self.fault.before_write(".probe") {
            return Err(error);
        }
        let written = fs::File::create(&probe)
            .and_then(|mut file| {
                file.write_all(b"researchos-backup-probe")?;
                file.sync_all()
            })
            .and_then(|_| fs::remove_file(&probe));
        if let Err(error) = written {
            let _ = fs::remove_file(&probe);
            return Err(backup_error(format!(
                "backup destination {} is not writable: {error}",
                destination.display()
            )));
        }
        Ok(())
    }

    fn check_space(&self, destination: &Path, source_bytes: u64) -> Result<u64, AppError> {
        // Electron: `requireSpace(dir, bytes * 2)` and `+ 16 MiB` inside.
        let required = source_bytes
            .saturating_mul(2)
            .saturating_add(16 * 1024 * 1024);
        if let Some(free) = self.free_bytes(destination) {
            if free < required {
                return Err(backup_error(format!(
                    "Insufficient free space: need {required} bytes, {free} available at {}",
                    destination.display()
                )));
            }
        }
        Ok(required)
    }

    fn set_total(&self, total: u64) {
        self.lock().total = total;
        self.lock().done = 0;
    }

    fn add_done(&self, bytes: u64) {
        let mut state = self.lock();
        state.done = state.done.saturating_add(bytes);
    }

    fn finish_run(&self, created: Option<String>, failed: bool) {
        let mut state = self.lock();
        state.active = None;
        state.cancel = None;
        state.pending = None;
        if !failed && state.total != 0 {
            state.done = state.total;
        }
        if let Some(created) = created {
            state.last = Some(created);
        }
        state.failed = failed;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn save(
        &self,
        ctx: &JobRunContext,
        destination: &Path,
        recovery_hash: &str,
    ) -> Result<Value, AppError> {
        let (id, root, name) = self.workspace()?;
        // A backup belongs to the generation it was started for. If the session
        // moved on, the captured paths are a different workspace's and the run
        // must stop instead of writing them under this backup's name.
        if let Some(captured) = ctx.workspace() {
            if captured != id.as_str() {
                return Err(AppError::new(
                    ErrorCode::Interrupted,
                    "工作区已切换，备份已放弃",
                ));
            }
        }
        let projects = self.project_ids(&id)?;
        let files = collect_files(&root, &projects)?;
        let mut source_bytes = files.values().copied().sum::<u64>();
        source_bytes = source_bytes.saturating_add(file_len(&root.join("global.db")));
        for project in &projects {
            source_bytes = source_bytes.saturating_add(file_len(
                &root.join("projects").join(project).join("project.db"),
            ));
        }
        self.set_total(source_bytes);
        ctx.stage("准备备份", 1.0)?;

        let backup_id = unique_id();
        let staging = destination.join(format!(".partial-{backup_id}"));
        let previously_open = self.open_projects(&id)?;
        let outcome = self.write_backup(
            ctx,
            &staging,
            &root,
            &name,
            &id,
            &projects,
            &files,
            recovery_hash,
            &backup_id,
        );
        self.close_projects(&id, &previously_open);
        let summary = match outcome {
            Ok(summary) => summary,
            Err(error) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
        };
        let final_dir = destination.join(&backup_id);
        if final_dir.exists() {
            let _ = fs::remove_dir_all(&staging);
            return Err(backup_error(format!(
                "backup {} already exists at {}",
                backup_id,
                final_dir.display()
            )));
        }
        if let Err(error) = fs::rename(&staging, &final_dir) {
            let _ = fs::remove_dir_all(&staging);
            return Err(backup_error(format!("backup cannot be published: {error}")));
        }
        Ok(summary)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_backup(
        &self,
        ctx: &JobRunContext,
        staging: &Path,
        root: &Path,
        workspace_name: &str,
        id: &WorkspaceId,
        projects: &[String],
        files: &BTreeMap<String, u64>,
        recovery_hash: &str,
        backup_id: &str,
    ) -> Result<Value, AppError> {
        fs::create_dir_all(staging.join("db"))
            .map_err(|error| backup_error(format!("backup staging cannot be created: {error}")))?;
        fs::create_dir_all(staging.join("files"))
            .map_err(|error| backup_error(format!("backup staging cannot be created: {error}")))?;

        let total = self.lock().total.max(1);
        let mut done = 0u64;
        let cloud = ctx.payload().contains_key("transfer");
        let percent = |done: u64| -> f32 {
            1.0 + (if cloud { 42.0 } else { 88.0 }) * (done as f64 / total as f64) as f32
        };

        let mut databases = Vec::new();
        let mut capture = vec![("global.db".to_owned(), DatabaseKind::Global, None::<String>)];
        for project in projects {
            capture.push((
                format!("projects/{project}/project.db"),
                DatabaseKind::Project,
                Some(project.clone()),
            ));
        }

        for (logical, kind, project) in capture {
            ctx.stage(&format!("快照 {logical}"), percent(done))?;
            let handle = match &project {
                None => self
                    .session
                    .handle(id, DatabaseKind::Global)
                    .map_err(|error| to_app_error(&error))?,
                Some(project) => self.project_handle(id, project)?,
            };
            let db_path = handle.path().to_path_buf();
            // The staged copy is named by index, not by the workspace layout:
            // `VACUUM INTO` goes through SQLite's Win32 VFS, which still fails
            // past MAX_PATH (260), so the staging path must stay short. The
            // manifest keeps the workspace-relative name in `logical`.
            let staged = staging
                .join("db")
                .join(format!("db-{}.sqlite", databases.len()));
            let version = handle
                .with(|conn| {
                    let version: i64 = conn
                        .query_row("SELECT max(version) FROM schema_migrations", [], |row| {
                            row.get(0)
                        })
                        .map_err(storage_internal)?;
                    conn.execute("VACUUM INTO ?1", [staged.to_string_lossy().to_string()])
                        .map_err(storage_internal)?;
                    Ok::<i64, StorageError>(version)
                })
                .map_err(|error| to_app_error(&error))
                .map_err(|error| {
                    error
                        .detail("kind", kind.to_string())
                        .detail("path", db_path.display().to_string())
                })?;
            sanitize_copy(&staged, kind)?;
            verify_database(&staged, kind)?;
            let (bytes, digest) = sha256_file(&staged)?;
            let entry = relative_entry(staging, &staged)?;
            ctx.stage(&format!("已快照 {logical}"), percent(done))?;
            databases.push(DatabaseEntry {
                logical,
                kind: kind.to_string(),
                version,
                bytes,
                sha256: digest,
                entry,
            });
            done = done.saturating_add(bytes);
            self.add_done(bytes);
        }

        let mut entries = Vec::new();
        for (logical, size) in files {
            ctx.stage(&format!("复制 {logical}"), percent(done))?;
            self.fault.before_write(logical)?;
            let target = staging.join("files").join(logical);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    backup_error(format!("backup cannot write {logical}: {error}"))
                })?;
            }
            storage::workspace::ensure_inside(root, &root.join(logical))
                .map_err(|_| backup_error("Unsafe backup path"))?;
            fs::copy(root.join(logical), &target)
                .map_err(|error| backup_error(format!("backup cannot copy {logical}: {error}")))?;
            self.fault.after_copy(logical);
            ctx.check()?;
            let (bytes, digest) = sha256_file(&target)?;
            if bytes != *size {
                return Err(backup_error(format!(
                    "Missing or changed managed content: {logical} changed while it was copied"
                )));
            }
            let entry = relative_entry(staging, &target)?;
            entries.push(FileEntry {
                logical: logical.clone(),
                entry,
                bytes,
                sha256: digest,
            });
            done = done.saturating_add(*size);
            self.add_done(*size);
        }

        ctx.stage("验证备份", if cloud { 45.0 } else { 92.0 })?;
        verify_workspace(&staging.join("files"), &databases, &|database| {
            staging.join(&database.entry)
        })?;

        let global_version = version_of(&databases, DatabaseKind::Global)?;
        let project_version = version_of(&databases, DatabaseKind::Project)?;
        let files_count = databases.len() + entries.len();
        let bytes_total = databases.iter().map(|db| db.bytes).sum::<u64>()
            + entries.iter().map(|file| file.bytes).sum::<u64>();
        let manifest = Manifest {
            format: MANIFEST_FORMAT,
            id: backup_id.to_owned(),
            workspace: workspace_name.to_owned(),
            root_name: root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            created: crate::services::jobs::now_timestamp(),
            days: 0,
            recovery_hash: recovery_hash.to_owned(),
            bytes: bytes_total,
            files: files_count,
            global_version,
            project_version,
            databases,
            entries,
            excluded: EXCLUDED.iter().map(|name| (*name).to_owned()).collect(),
        };
        ctx.stage("写入清单", if cloud { 47.0 } else { 96.0 })?;
        let manifest_path = staging.join("manifest.json");
        let encoded = serde_json::to_vec(&manifest)
            .map_err(|error| backup_error(format!("backup manifest cannot be encoded: {error}")))?;
        write_synced(&manifest_path, &encoded)?;
        ctx.stage("完成快照", if cloud { 49.0 } else { 99.0 })?;
        self.session
            .ensure_generation(id)
            .map_err(|e| to_app_error(&e))?;

        Ok(json!({
            "id": manifest.id,
            "workspace": manifest.root_name,
            "created": manifest.created,
            "bytes": manifest.bytes,
            "files": manifest.files,
            "appVersion": manifest.app_version,
            "compatible": manifest.global_version <= TARGET_GLOBAL && manifest.project_version <= TARGET_PROJECT
        }))
    }

    fn open_projects(&self, id: &WorkspaceId) -> Result<Vec<String>, AppError> {
        let projects = self
            .session
            .projects(id, true)
            .map_err(|error| to_app_error(&error))?;
        Ok(projects
            .into_iter()
            .filter(|project| project.open)
            .map(|project| project.project_id)
            .collect())
    }

    fn close_projects(&self, id: &WorkspaceId, keep_open: &[String]) {
        let Ok(projects) = self.session.projects(id, true) else {
            return;
        };
        for project in projects {
            if project.open && !keep_open.contains(&project.project_id) {
                let _ = self.session.close_project(id, &project.project_id);
            }
        }
    }

    fn project_handle(
        &self,
        id: &WorkspaceId,
        project: &str,
    ) -> Result<Arc<storage::DbHandle>, AppError> {
        match self.session.project_handle(id, project) {
            Ok(handle) => Ok(handle),
            Err(_) => {
                self.session
                    .open_project(id, project)
                    .map_err(|error| to_app_error(&error))?;
                self.session
                    .project_handle(id, project)
                    .map_err(|error| to_app_error(&error))
            }
        }
    }
}

/// `backup.*` command surface: save/list/restore/cancel/status.
pub struct BackupEngine {
    core: Arc<BackupCore>,
    tracker: Arc<JobTracker>,
    flush: Option<Arc<dyn BackupFlush>>,
    store: Arc<dyn ObjectStore>,
    schedule: Arc<schedule::Schedule>,
}
impl BackupEngine {
    pub fn new(
        session: Arc<WorkspaceSession>,
        tracker: Arc<JobTracker>,
        flush: Option<Arc<dyn BackupFlush>>,
        fault: Arc<dyn BackupFault>,
    ) -> Self {
        let engine = Self {
            core: Arc::new(BackupCore {
                session,
                fault,
                state: std::sync::Mutex::new(RunState::default()),
            }),
            tracker,
            flush,
            store: Arc::new(s3::Aws),
            schedule: Arc::new(schedule::Schedule::new()),
        };
        engine.start_timer();
        engine
    }
    pub fn core(&self) -> Arc<BackupCore> {
        self.core.clone()
    }

    fn list_local(&self, payload: &Map<String, Value>) -> Result<Value, AppError> {
        let access = parse_access(payload, &[])?;
        let destination = resolve_destination(&access.remote)?;
        if !destination.is_dir() {
            return Ok(Value::Array(Vec::new()));
        }
        let mut points = Vec::new();
        let mut rejected = 0usize;
        let reader = fs::read_dir(&destination).map_err(|error| {
            backup_error(format!(
                "backup directory {} cannot be read: {error}",
                destination.display()
            ))
        })?;
        for entry in reader {
            let Ok(entry) = entry else {
                rejected += 1;
                continue;
            };
            if !entry.path().is_dir() {
                continue;
            }
            let manifest_path = entry.path().join("manifest.json");
            if !manifest_path.is_file() {
                continue;
            }
            match read_manifest(&manifest_path) {
                Ok(manifest) => {
                    if manifest.recovery_hash != access.recovery_hash {
                        // Another recovery key's backup; not ours to list.
                        continue;
                    }
                    points.push(point_json(&manifest));
                }
                Err(_) => rejected += 1,
            }
        }
        if points.is_empty() && rejected > 0 {
            return Err(backup_error("No verified restore point"));
        }
        points.sort_by(|a, b| {
            let left = a.get("created").and_then(Value::as_str).unwrap_or("");
            let right = b.get("created").and_then(Value::as_str).unwrap_or("");
            right.cmp(left)
        });
        Ok(Value::Array(points))
    }

    fn restore_local(&self, payload: &Map<String, Value>) -> Result<Value, AppError> {
        let access = parse_access(payload, &["id", "target"])?;
        let id = payload
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "id is required"))?;
        if id.len() != 36 || uuid::Uuid::parse_str(id).is_err() {
            return Err(AppError::new(ErrorCode::InvalidArgument, "id is invalid"));
        }
        let target_text = payload
            .get("target")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|target| !target.is_empty())
            .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "target is required"))?;
        let destination = resolve_destination(&access.remote)?;
        let source = destination.join(id);
        let manifest = read_manifest(&source.join("manifest.json"))?;
        if manifest.recovery_hash != access.recovery_hash {
            return Err(backup_error("Backup verification failed"));
        }
        if manifest.global_version > TARGET_GLOBAL || manifest.project_version > TARGET_PROJECT {
            return Err(backup_error("Newer application required"));
        }
        let target = PathBuf::from(target_text);
        if !target.is_absolute() {
            return Err(backup_error("Choose an empty directory"));
        }
        if !target.is_dir() {
            return Err(backup_error("Choose an empty directory"));
        }
        if fs::read_dir(&target)
            .map_err(|error| backup_error(format!("target cannot be read: {error}")))?
            .next()
            .is_some()
        {
            return Err(backup_error("Choose an empty directory"));
        }
        check_path(&target)?;
        let real = target.canonicalize().map_err(engine::io_error)?;
        if real.starts_with(destination.canonicalize().map_err(engine::io_error)?) {
            return Err(backup_error("Choose a separate empty directory"));
        }
        if let Some(active) = self.core.session.root() {
            let active = active.canonicalize().map_err(engine::io_error)?;
            if real.starts_with(&active) || active.starts_with(&real) {
                return Err(backup_error("Choose a separate empty directory"));
            }
        }
        self.core.check_space(&target, manifest.bytes)?;
        self.core.set_total(manifest.bytes);
        let temp = tempfile::Builder::new()
            .prefix(".restoring-")
            .tempdir_in(&target)
            .map_err(engine::io_error)?;
        self.extract(&source, temp.path(), &manifest)?;
        verify_workspace(temp.path(), &manifest.databases, &|database| {
            temp.path().join(&database.logical)
        })?;
        let root = target.join(format!("ResearchOS-{id}"));
        self.check_transfer()?;
        if root.exists() || fs::read_dir(&target).map_err(engine::io_error)?.count() != 1 {
            return Err(backup_error("Choose a separate empty directory"));
        }
        fs::rename(temp.path(), &root).map_err(engine::io_error)?;
        Ok(json!({"root":root}))
    }
    fn check_transfer(&self) -> Result<(), AppError> {
        let owner = self.core.session.current();
        let state = self.core.lock();
        if state.owner != owner || state.cancel.as_ref().is_some_and(|t| t.is_cancelled()) {
            return Err(engine::interrupted());
        }
        Ok(())
    }

    fn extract(&self, source: &Path, temp: &Path, manifest: &Manifest) -> Result<(), AppError> {
        for database in &manifest.databases {
            self.check_transfer()?;
            let from = source.join(&database.entry);
            let to = temp.join(&database.logical);
            copy_verified(&from, &to, database.bytes, &database.sha256)?;
            let kind = kind_of(&database.kind)?;
            verify_database(&to, kind)?;
            sanitize_copy(&to, kind)?;
            self.core.add_done(database.bytes);
        }
        for entry in &manifest.entries {
            self.check_transfer()?;
            let from = source.join(&entry.entry);
            let to = temp.join(&entry.logical);
            copy_verified(&from, &to, entry.bytes, &entry.sha256)?;
            self.core.add_done(entry.bytes);
        }
        let projects = manifest
            .databases
            .iter()
            .filter(|database| database.kind == "project")
            .filter_map(|database| database.logical.strip_prefix("projects/"))
            .filter_map(|rest| rest.split('/').next())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        for project in projects {
            for dir in ["notes", "attachments"] {
                let path = temp.join("projects").join(&project).join(dir);
                fs::create_dir_all(&path).map_err(|error| {
                    backup_error(format!("restore cannot create {}: {error}", path.display()))
                })?;
            }
        }
        for dir in ["library/papers", "projects"] {
            let path = temp.join(dir);
            fs::create_dir_all(&path).map_err(|error| {
                backup_error(format!("restore cannot create {}: {error}", path.display()))
            })?;
        }
        Ok(())
    }
}

/// Registers the `backup.save` job kind. Kept separate so A4/A6 can register
/// more kinds on the same tracker without touching the engine.
pub struct BackupRunner {
    core: Arc<BackupCore>,
}

impl BackupRunner {
    pub fn new(core: Arc<BackupCore>) -> Self {
        Self { core }
    }
}

impl JobRunner for BackupRunner {
    fn kind(&self) -> &'static str {
        BACKUP_JOB
    }

    fn run(&self, ctx: &JobRunContext) -> Result<Value, AppError> {
        if let Some(ticket) = ctx.payload().get("transfer").and_then(Value::as_str) {
            let vault = {
                let mut state = self.core.lock();
                if !state.pending.as_ref().is_some_and(|(id, _)| id == ticket) {
                    return Err(backup_error("Backup transfer has expired"));
                }
                state
                    .pending
                    .take()
                    .ok_or_else(|| backup_error("Missing backup transfer"))?
                    .1
            };
            return vault.capture(&self.core, ctx);
        }
        let destination = ctx
            .payload()
            .get("destination")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AppError::new(ErrorCode::InvalidArgument, "backup destination is missing")
            })?;
        let recovery_hash = ctx
            .payload()
            .get("recoveryHash")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::InvalidArgument,
                    "backup recovery hash is missing",
                )
            })?;
        self.core.save(ctx, Path::new(destination), recovery_hash)
    }
}

fn point_json(manifest: &Manifest) -> Value {
    json!({
        "id": manifest.id,
        "workspace": manifest.root_name,
        "created": manifest.created,
        "bytes": manifest.bytes,
        "files": manifest.files,
        "appVersion": manifest.app_version,
        "compatible": manifest.format == MANIFEST_FORMAT
            && manifest.global_version <= TARGET_GLOBAL
            && manifest.project_version <= TARGET_PROJECT
    })
}

fn parse_access(payload: &Map<String, Value>, extra: &[&str]) -> Result<Access, AppError> {
    let mut allowed = vec!["remote", "recovery"];
    allowed.extend_from_slice(extra);
    check_keys(payload, &allowed)?;
    let remote = parse_remote(payload.get("remote"))?;
    let recovery = payload
        .get("recovery")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "recovery is required"))?;
    if recovery.len() != 64 || !recovery.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AppError::new(
            ErrorCode::InvalidArgument,
            "recovery must be 64 hexadecimal characters",
        ));
    }
    let canonical = recovery.to_ascii_lowercase();
    Ok(Access {
        remote,
        // Only the digest is kept; the key itself never leaves this function.
        recovery_hash: sha256::hex_digest(canonical.as_bytes()),
    })
}

fn parse_save(payload: &Map<String, Value>) -> Result<(Access, Option<u32>), AppError> {
    check_keys(payload, &["remote", "recovery", "days"])?;
    let access = parse_access(payload, &["days"])?;
    let days = match payload.get("days") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_u64() {
            Some(1) => Some(1),
            Some(7) => Some(7),
            _ => {
                return Err(AppError::new(
                    ErrorCode::InvalidArgument,
                    "days must be 1 or 7",
                ))
            }
        },
    };
    Ok((access, days))
}

fn check_keys(payload: &Map<String, Value>, allowed: &[&str]) -> Result<(), AppError> {
    for key in payload.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                format!("unexpected field {key}"),
            ));
        }
    }
    Ok(())
}

fn parse_remote(value: Option<&Value>) -> Result<Remote, AppError> {
    let object = value
        .and_then(Value::as_object)
        .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "remote is required"))?;
    check_keys(
        object,
        &["bucket", "prefix", "region", "profile", "endpoint"],
    )?;
    let field = |key: &str| -> Result<String, AppError> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_owned)
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::InvalidArgument,
                    format!("remote.{key} is required"),
                )
            })
    };
    let bucket = field("bucket")?;
    if bucket.is_empty() || bucket.len() > 63 {
        return Err(AppError::new(
            ErrorCode::InvalidArgument,
            "remote.bucket is invalid",
        ));
    }
    let prefix = field("prefix")?;
    if prefix.len() > 180 {
        return Err(AppError::new(
            ErrorCode::InvalidArgument,
            "remote.prefix is invalid",
        ));
    }
    let region = field("region")?;
    let profile = field("profile")?;
    let endpoint = field("endpoint")?;
    if region.eq_ignore_ascii_case("local") && endpoint.is_empty() {
        return Err(backup_error("backup destination must be an absolute path"));
    }

    Ok(Remote {
        bucket,
        prefix,
        region,
        profile,
        endpoint,
    })
}

fn resolve_destination(remote: &Remote) -> Result<PathBuf, AppError> {
    let raw = remote.endpoint.trim();
    let text = raw
        .strip_prefix("file://")
        .or_else(|| raw.strip_prefix("file:"))
        .unwrap_or(raw);
    if text.contains("://") {
        return Err(backup_error("Invalid backup destination"));
    }
    let base = Path::new(text);
    if !base.is_absolute() {
        return Err(backup_error("backup destination must be an absolute path"));
    }
    if base.exists() && !base.is_dir() {
        return Err(backup_error(format!(
            "backup destination {} is a file, not a directory",
            base.display()
        )));
    }
    let mut destination = base.to_path_buf();
    for (label, value) in [("bucket", &remote.bucket), ("prefix", &remote.prefix)] {
        for segment in value.split('/') {
            if segment.is_empty() {
                continue;
            }
            if segment == "."
                || segment == ".."
                || segment.contains('\\')
                || segment.contains(':')
                || segment.chars().any(|c| c.is_control())
            {
                return Err(AppError::new(
                    ErrorCode::InvalidArgument,
                    format!("remote.{label} contains an unsafe path segment"),
                ));
            }
            destination.push(segment);
        }
    }
    check_path(&destination)?;
    Ok(destination)
}

fn collect_files(root: &Path, projects: &[String]) -> Result<BTreeMap<String, u64>, AppError> {
    let mut files = BTreeMap::new();
    walk_required(root, ".researchos", &mut files)?;
    walk_optional(root, "library/papers", &mut files)?;
    for project in projects {
        walk_optional(root, &format!("projects/{project}/notes"), &mut files)?;
        walk_optional(root, &format!("projects/{project}/attachments"), &mut files)?;
    }
    Ok(files)
}

fn walk_required(
    root: &Path,
    name: &str,
    files: &mut BTreeMap<String, u64>,
) -> Result<(), AppError> {
    walk(root, name, files, false)
}

fn walk_optional(
    root: &Path,
    name: &str,
    files: &mut BTreeMap<String, u64>,
) -> Result<(), AppError> {
    walk(root, name, files, true)
}

fn walk(
    root: &Path,
    name: &str,
    files: &mut BTreeMap<String, u64>,
    optional: bool,
) -> Result<(), AppError> {
    managed(name)?;
    let path = root.join(name);
    storage::workspace::ensure_inside(root, &path)
        .map_err(|_| backup_error("Unsafe backup path"))?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(backup_error(format!(
                "Missing or unsafe workspace file: {name} ({error})"
            )))
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(backup_error(format!(
            "Missing or unsafe workspace file: {name} is a symbolic link"
        )));
    }
    if metadata.is_dir() {
        let mut children = fs::read_dir(&path)
            .map_err(|error| backup_error(format!("cannot read {name}: {error}")))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| backup_error(format!("cannot read {name}: {error}")))?;
        children.sort_by_key(|child| child.file_name());
        for child in children {
            let child_name = child.file_name().to_string_lossy().into_owned();
            walk(root, &format!("{name}/{child_name}"), files, false)?;
        }
        return Ok(());
    }
    if !metadata.is_file() {
        return Err(backup_error(format!(
            "Missing or unsafe workspace file: {name} is not a regular file"
        )));
    }
    files.insert(name.to_owned(), metadata.len());
    Ok(())
}

/// `managed()` from `capture.ts`: the only paths a backup may contain.
fn managed(name: &str) -> Result<(), AppError> {
    if name.len() > 2048 {
        return Err(backup_error("Unsafe backup path"));
    }
    let shaped = if name == ".researchos" || name == "global.db" || name == "library/papers" {
        true
    } else if let Some(rest) = name.strip_prefix("library/papers/") {
        !rest.is_empty()
    } else if let Some(rest) = name.strip_prefix("projects/") {
        let mut parts = rest.splitn(2, '/');
        let id = parts.next().unwrap_or("");
        let tail = parts.next().unwrap_or("");
        let id_ok = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        id_ok
            && (tail == "project.db"
                || tail == "notes"
                || tail == "attachments"
                || tail
                    .strip_prefix("notes/")
                    .is_some_and(|rest| !rest.is_empty())
                || tail
                    .strip_prefix("attachments/")
                    .is_some_and(|rest| !rest.is_empty()))
    } else {
        false
    };
    if !shaped {
        return Err(backup_error(format!("Unsafe backup path: {name}")));
    }
    for part in name.split('/') {
        if part.is_empty() || part.len() > 255 {
            return Err(backup_error(format!("Unsafe backup path: {name}")));
        }
        if part
            .chars()
            .any(|c| matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())
            || part.ends_with('.')
            || part.ends_with(' ')
        {
            return Err(backup_error(format!("Unsafe backup path: {name}")));
        }
        let upper = part.to_ascii_lowercase();
        let stem = upper.split('.').next().unwrap_or("");
        if matches!(stem, "con" | "prn" | "aux" | "nul")
            || (stem.len() == 4
                && (stem.starts_with("com") || stem.starts_with("lpt"))
                && stem.as_bytes()[3].is_ascii_digit())
        {
            return Err(backup_error(format!("Unsafe backup path: {name}")));
        }
    }
    Ok(())
}

/// `cleanCopy()` from `capture.ts`: drop runtime/credential tables and the
/// settings that are device state, then compact the file.
pub(super) fn sanitize_copy(path: &Path, kind: DatabaseKind) -> Result<(), AppError> {
    let migration = storage::preflight(path, kind)
        .and_then(|report| report.plan())
        .map_err(|e| to_app_error(&e))?;
    let conn = storage::open_for_write(path, kind).map_err(|e| to_app_error(&e))?;
    // An old archive can predate the settings or job tables. Upgrade only
    // the verified staging copy, keeping rollback files outside user snapshots.
    if !migration.is_empty() {
        let scratch = tempfile::Builder::new()
            .prefix(".upgrade-")
            .tempdir_in(
                path.parent()
                    .ok_or_else(|| backup_error("Invalid staging path"))?,
            )
            .map_err(engine::io_error)?;
        storage::upgrade::upgrade_database(
            &conn,
            path,
            kind,
            &migration,
            Some(scratch.path()),
            None,
        )
        .map_err(|e| to_app_error(&e))?;
    }
    let cleanup = (|| -> Result<(), StorageError> {
        // The copies are disposable, so nothing here waits on another
        // connection; foreign keys are off only while the sanitized tables are
        // emptied, in an order that would trip them.
        conn.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA secure_delete = ON")
            .map_err(storage_internal)?;
        let private: &[&str] = match kind {
            DatabaseKind::Global => GLOBAL_PRIVATE_TABLES,
            DatabaseKind::Project => PROJECT_PRIVATE_TABLES,
        };
        for table in private {
            conn.execute(&format!("DELETE FROM {table}"), [])
                .map_err(storage_internal)?;
        }
        if kind == DatabaseKind::Global {
            let kept = GLOBAL_SETTINGS_KEPT
                .iter()
                .map(|key| format!("'{key}'"))
                .collect::<Vec<_>>()
                .join(", ");
            conn.execute(
                &format!("DELETE FROM settings WHERE key NOT IN ({kept})"),
                [],
            )
            .map_err(storage_internal)?;
        } else {
            conn.execute(
                "DELETE FROM project_settings WHERE key NOT IN ('research.sessions')",
                [],
            )
            .map_err(storage_internal)?;
        }
        conn.execute_batch("VACUUM").map_err(storage_internal)?;
        Ok(())
    })();
    let journal: Result<String, StorageError> = conn
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .map_err(storage_internal);
    drop(conn);
    cleanup.map_err(|error| to_app_error(&error))?;
    journal.map_err(|error| to_app_error(&error))?;
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let _ = fs::remove_file(PathBuf::from(sidecar));
    }
    Ok(())
}

pub(super) fn verify_database(path: &Path, kind: DatabaseKind) -> Result<(), AppError> {
    storage::preflight(path, kind).map_err(|error| to_app_error(&error))?;
    let conn = storage::open_read_only(path, kind).map_err(|error| to_app_error(&error))?;
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|error| {
            backup_error(format!("Backup database integrity check failed: {error}"))
        })?;
    if integrity != "ok" {
        return Err(backup_error(format!(
            "Backup database integrity check failed: {integrity}"
        )));
    }
    let violations: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .map_err(|error| {
            backup_error(format!("Backup database integrity check failed: {error}"))
        })?;
    if violations != 0 {
        return Err(backup_error("Backup database integrity check failed"));
    }
    drop(conn);
    Ok(())
}

fn table_exists(conn: &rusqlite::Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [table],
        |r| r.get(0),
    )
}

/// The captured copy must still be a workspace: marker present, every
/// referenced managed file present with its recorded hash, databases openable.
///
/// `files_root` is the workspace root that holds `.researchos` and the managed
/// files; `db_path` maps a manifest entry to where its database actually sits
/// (a staging layout in a backup, the workspace layout after a restore).
fn verify_workspace(
    files_root: &Path,
    databases: &[DatabaseEntry],
    db_path: &dyn Fn(&DatabaseEntry) -> PathBuf,
) -> Result<(), AppError> {
    if storage::workspace::read_marker(files_root)
        .map_err(|e| to_app_error(&e))?
        .state
        != storage::workspace::MarkerState::Present
    {
        return Err(backup_error("Invalid workspace marker"));
    }
    for db in databases {
        verify_database(&db_path(db), kind_of(&db.kind)?)?;
    }
    let entry = databases
        .iter()
        .find(|db| db.logical == "global.db")
        .ok_or_else(|| backup_error("Backup is missing global.db"))?;
    let global = storage::open_read_only(&db_path(entry), DatabaseKind::Global)
        .map_err(|e| to_app_error(&e))?;
    let registry = |_: rusqlite::Error| backup_error("Invalid backup registry");
    let projects = global
        .prepare("SELECT id FROM projects")
        .map_err(registry)?
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(registry)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(registry)?;
    if databases.len() != projects.len() + 1 {
        return Err(backup_error("Unexpected project database count"));
    }
    let mut statement = global
        .prepare("SELECT file_path,file_hash FROM papers WHERE COALESCE(file_path,'')<>''")
        .map_err(registry)?;
    let papers = statement
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(registry)?;
    for row in papers {
        let (path, hash) = row.map_err(registry)?;
        check_content(files_root, &path, "library/papers/", hash.as_deref())?;
    }
    let graph = regex::Regex::new(r"!?\[[^\]]*\]\(\s*<?([^)>\s]+)>?[^)]*\)")
        .map_err(|_| backup_error("Invalid attachment pattern"))?;
    for id in projects {
        let logical = format!("projects/{id}/project.db");
        managed(&logical)?;
        let db = databases
            .iter()
            .find(|db| db.logical == logical)
            .ok_or_else(|| backup_error("Backup is missing a registered project database"))?;
        let project = storage::open_read_only(&db_path(db), DatabaseKind::Project)
            .map_err(|e| to_app_error(&e))?;
        let mut linked = project
            .prepare("SELECT project_id,paper_id FROM project_papers")
            .map_err(registry)?;
        for row in linked
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(registry)?
        {
            let (owner, paper) = row.map_err(registry)?;
            if owner != id
                || !global
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM papers WHERE id=?)",
                        [paper],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(registry)?
            {
                return Err(backup_error("Unresolved paper reference"));
            }
        }
        verify_attachments(files_root, &id, &project, |_, path| sha256_file(path))?;
        let mut notes = project
            .prepare("SELECT id,file_path,file_hash FROM notes")
            .map_err(registry)?;
        let rows = notes
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(registry)?;
        for row in rows {
            let (note, path, hash) = row.map_err(registry)?;
            check_content(
                files_root,
                &path,
                &format!("projects/{id}/notes/"),
                hash.as_deref(),
            )?;
            let text = fs::read_to_string(files_root.join(&path)).map_err(engine::io_error)?;
            let marker = format!("attachments/{note}/");
            for capture in graph.captures_iter(&text) {
                let raw = capture[1]
                    .replace('+', "%2B")
                    .replace('&', "%26")
                    .replace('=', "%3D");
                let decoded = url::form_urlencoded::parse(raw.as_bytes())
                    .next()
                    .map(|(value, _)| value.into_owned())
                    .unwrap_or_default();
                let Some((_, name)) = decoded.split_once(&marker) else {
                    continue;
                };
                if name.starts_with('.') || name.contains(['\\', '/']) || name.is_empty() {
                    return Err(backup_error("Invalid attachment reference"));
                }
                let reference = format!("projects/{id}/{marker}{name}");
                check_content(
                    files_root,
                    &reference,
                    &format!("projects/{id}/attachments/"),
                    None,
                )?;
            }
        }
    }
    Ok(())
}
fn check_content(
    root: &Path,
    logical: &str,
    prefix: &str,
    hash: Option<&str>,
) -> Result<(), AppError> {
    managed(logical)?;
    if !logical.starts_with(prefix) {
        return Err(backup_error("Invalid managed file reference"));
    }
    let file = root.join(logical);
    storage::workspace::ensure_inside(root, &file)
        .map_err(|_| backup_error("Unsafe backup path"))?;
    let missing = || backup_error(format!("Missing or changed managed content: {logical}"));
    if !file.is_file() {
        return Err(missing());
    }
    if let Some(hash) = hash.filter(|h| !h.is_empty()) {
        if !sha256_file(&file)?
            .1
            .eq_ignore_ascii_case(hash.trim_start_matches("sha256:"))
        {
            return Err(missing());
        }
    }
    Ok(())
}

fn check_path(path: &Path) -> Result<(), AppError> {
    let root = path
        .ancestors()
        .filter(|p| p.is_absolute())
        .last()
        .ok_or_else(|| backup_error("Expected an absolute path"))?;
    storage::workspace::ensure_inside(root, path).map_err(|_| backup_error("Unsafe backup path"))
}
fn read_manifest(path: &Path) -> Result<Manifest, AppError> {
    use unicode_normalization::UnicodeNormalization;
    let error = || backup_error("No verified restore point");
    check_path(path)?;
    let raw = fs::File::open(path).map_err(|_| error())?;
    if raw.metadata().map_err(|_| error())?.len() > 32 * 1024 * 1024 {
        return Err(error());
    }
    let m: Manifest = serde_json::from_reader(raw).map_err(|_| error())?;
    if m.format != MANIFEST_FORMAT
        || m.files != m.entries.len() + m.databases.len()
        || m.files > 250000
        || path
            .parent()
            .and_then(Path::file_name)
            .and_then(|v| v.to_str())
            != Some(m.id.as_str())
        || uuid::Uuid::parse_str(&m.id).is_err()
    {
        return Err(error());
    }
    let mut names = std::collections::HashSet::new();
    let mut total = 0u64;
    let mut check = |logical: &str, entry: &str, size: u64, digest: &str| -> Result<(), AppError> {
        managed(logical)?;
        if !names.insert(logical.nfc().collect::<String>().to_lowercase())
            || digest.len() != 64
            || !digest.bytes().all(|x| x.is_ascii_hexdigit())
        {
            return Err(error());
        }
        total = total.checked_add(size).ok_or_else(error)?;
        check_path(&path.parent().ok_or_else(error)?.join(entry))
    };
    for (i, d) in m.databases.iter().enumerate() {
        if d.entry != format!("db/db-{i}.sqlite")
            || !match d.kind.as_str() {
                "global" => d.logical == "global.db",
                "project" => {
                    d.logical.starts_with("projects/")
                        && d.logical.ends_with("/project.db")
                        && d.logical.split('/').count() == 3
                }
                _ => false,
            }
        {
            return Err(error());
        }
        check(&d.logical, &d.entry, d.bytes, &d.sha256)?
    }
    for f in &m.entries {
        if f.entry != format!("files/{}", f.logical)
            || f.logical == "global.db"
            || f.logical.ends_with("/project.db")
        {
            return Err(error());
        }
        check(&f.logical, &f.entry, f.bytes, &f.sha256)?
    }
    if total != m.bytes || !names.contains("global.db") || !names.contains(".researchos") {
        return Err(error());
    }
    Ok(m)
}

fn copy_verified(from: &Path, to: &Path, bytes: u64, digest: &str) -> Result<(), AppError> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            backup_error(format!(
                "restore cannot create {}: {error}",
                parent.display()
            ))
        })?;
    }
    fs::copy(from, to)
        .map_err(|error| backup_error(format!("Backup verification failed: {error}")))?;
    let (copied, actual) = sha256_file(to)?;
    if copied != bytes || actual != digest {
        return Err(backup_error("Backup verification failed"));
    }
    Ok(())
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let mut file = fs::File::create(path).map_err(|error| {
        backup_error(format!("backup cannot write {}: {error}", path.display()))
    })?;
    file.write_all(bytes).map_err(|error| {
        backup_error(format!("backup cannot write {}: {error}", path.display()))
    })?;
    file.sync_all()
        .map_err(|error| backup_error(format!("backup cannot sync {}: {error}", path.display())))?;
    Ok(())
}

fn relative_entry(staging: &Path, path: &Path) -> Result<String, AppError> {
    let relative = path
        .strip_prefix(staging)
        .map_err(|_| backup_error("backup file escaped the staging directory"))?;
    let text = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    Ok(text)
}

fn version_of(databases: &[DatabaseEntry], kind: DatabaseKind) -> Result<i64, AppError> {
    let logical = match kind {
        DatabaseKind::Global => "global.db",
        DatabaseKind::Project => {
            return Ok(databases
                .iter()
                .filter(|database| database.kind == "project")
                .map(|database| database.version)
                .max()
                .unwrap_or(0))
        }
    };
    databases
        .iter()
        .find(|database| database.logical == logical)
        .map(|database| database.version)
        .ok_or_else(|| backup_error("Backup is missing global.db"))
}

fn kind_of(kind: &str) -> Result<DatabaseKind, AppError> {
    match kind {
        "global" => Ok(DatabaseKind::Global),
        "project" => Ok(DatabaseKind::Project),
        other => Err(backup_error(format!("unknown database kind {other}"))),
    }
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn unique_id() -> String {
    // UUIDv4-shaped from the clock, a process counter and a hashed timestamp so
    // an id is unique without adding a `uuid` dependency.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seed = format!("{}:{}:{}", now.as_nanos(), counter, std::process::id());
    let digest = sha256::digest(seed.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    let variant = (u8::from_str_radix(&hex[16..18], 16).unwrap_or(0) & 0x3f) | 0x80;
    format!(
        "{}-{}-4{}-{:02x}{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        variant,
        &hex[18..20],
        &hex[20..32]
    )
}

pub fn backup_error(message: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message)
}

fn storage_internal(error: rusqlite::Error) -> StorageError {
    StorageError::new(StorageCode::Internal, error.to_string())
}

fn real_free_bytes(_directory: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                directory: *const u16,
                available: *mut u64,
                total: *mut u64,
                free: *mut u64,
            ) -> i32;
        }
        let mut wide: Vec<u16> = _directory.as_os_str().encode_wide().collect();
        wide.push(0);
        let mut available = 0u64;
        let mut total = 0u64;
        let mut free = 0u64;
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        if ok != 0 {
            return Some(available);
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Streaming SHA-256. `storage::sha256` hashes whole buffers; a backup must
/// hash PDFs without loading them into memory, and adding a crate is not
/// allowed in this round.
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    length: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0; 64],
            buffered: 0,
            length: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.buffered > 0 {
            let take = (64 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffered = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().expect("64 bytes");
            self.compress(block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffered = data.len();
        }
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bit_len = self.length.wrapping_mul(8);
        let mut tail = [0u8; 128];
        let rest = self.buffered;
        tail[..rest].copy_from_slice(&self.buffer[..rest]);
        tail[rest] = 0x80;
        let tail_len = if rest < 56 { 64 } else { 128 };
        tail[tail_len - 8..tail_len].copy_from_slice(&bit_len.to_be_bytes());
        for block in tail[..tail_len].chunks_exact(64) {
            let block: &[u8; 64] = block.try_into().expect("64 bytes");
            self.compress(block);
        }
        let mut out = [0u8; 32];
        for (chunk, word) in out.chunks_exact_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (index, word) in block.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        let mut f = self.state[5];
        let mut g = self.state[6];
        let mut h = self.state[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha256_file(path: &Path) -> Result<(u64, String), AppError> {
    let mut file = fs::File::open(path)
        .map_err(|error| backup_error(format!("cannot read {}: {error}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| backup_error(format!("cannot read {}: {error}", path.display())))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finish();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok((total, hex))
}
