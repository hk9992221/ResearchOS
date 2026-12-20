//! Workspace lifecycle, project settings, diagnostics and relocation.
//!
//! Every one is a real implementation over the workspace session. Channels this
//! module does not own stay unregistered, so an unexpected `workspace.*`,
//! `settings.*` or `diagnostics.*` request is rejected as an unknown channel
//! instead of answering an empty success.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::contracts::context::{RequestContext, WorkspaceId};
use crate::contracts::error::{AppError, ErrorCode};
use crate::contracts::payload::{CommandOutcome, Payload};
use crate::dispatch::DomainHandler;

use super::diagnostics;
use super::session::{
    is_valid_setting_key, to_app_error, ProjectView, SettingEntry, WorkspaceSession,
};
use super::workspace;
use super::StorageError;

/// Workspace and settings commands registered with the dispatcher.
pub const CHANNELS: &[&str] = &[
    "workspace.create",
    "workspace.migrate.plan",
    "workspace.migrate.start",
    "workspace.migrate.cancel",
    "workspace.migrate.progress",
    "settings.workspace.list",
    "settings.workspace.set",
    "settings.workspace.delete",
    "settings.project.list",
    "settings.project.set",
    "settings.project.delete",
    "settings.priority.resolve",
    "workspace.status",
    "workspace.open",
    "workspace.close",
    "workspace.scan",
    "workspace.projects.list",
    "workspace.projects.open",
    "workspace.projects.close",
    "settings.workspace.get",
    "settings.project.get",
    "diagnostics.integrity",
    "diagnostics.storage",
    "diagnostics.externalRefs",
];

/// Why a `app.flush` handshake is being started before A1 drops handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushReason {
    /// `workspace.close`.
    Close,
    /// `workspace.open` on a workspace that is already open.
    SwitchWorkspace,
}

impl FlushReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::SwitchWorkspace => "switch-workspace",
        }
    }
}

/// The renderer flush handshake, supplied by the shell (A2's `ShellState` +
/// `begin_flush`).
///
/// A1 must not release the old workspace's handles on a guess: `confirm` has to
/// emit `app.flush`, wait for the acknowledgement that matches the request id,
/// and return `Ok` only for a confirmed flush. A failed or timed-out flush is an
/// `Err`, which keeps the current workspace and its handles exactly as they
/// were.
pub trait FlushPort: Send + Sync {
    fn confirm(&self, reason: FlushReason) -> Result<(), AppError>;
}

pub(super) type ValidateTarget =
    Arc<dyn Fn(&std::path::Path) -> Result<(), AppError> + Send + Sync>;
pub(super) type RememberRoot = Arc<dyn Fn(&WorkspaceSession) -> Result<(), AppError> + Send + Sync>;

pub struct StorageHandlers {
    migrations: super::relocate::Jobs,
    validate_target: Option<ValidateTarget>,
    remember_root: Option<RememberRoot>,
    session: Arc<WorkspaceSession>,
    flush: Option<Arc<dyn FlushPort>>,
}

impl StorageHandlers {
    pub fn new(session: Arc<WorkspaceSession>) -> Self {
        Self {
            session,
            flush: None,
            migrations: Default::default(),
            validate_target: None,
            remember_root: None,
        }
    }

    /// Wires the renderer flush handshake. Without it a switch or a close is
    /// refused, because neither may drop handles unconfirmed.
    pub fn with_flush(mut self, flush: Arc<dyn FlushPort>) -> Self {
        self.flush = Some(flush);
        self
    }

    /// Apply the same host path rules and startup setting used by workspace.open.
    pub fn with_migration_profile(
        mut self,
        validate: impl Fn(&std::path::Path) -> Result<(), AppError> + Send + Sync + 'static,
        remember: impl Fn(&WorkspaceSession) -> Result<(), AppError> + Send + Sync + 'static,
    ) -> Self {
        self.validate_target = Some(Arc::new(validate));
        self.remember_root = Some(Arc::new(remember));
        self
    }

    pub fn session(&self) -> &Arc<WorkspaceSession> {
        &self.session
    }

    fn confirm_flush(&self, reason: FlushReason) -> Result<(), AppError> {
        match &self.flush {
            Some(port) => port.confirm(reason),
            None => Err(AppError::new(
                ErrorCode::Internal,
                format!(
                    "no app.flush channel is wired; refusing to {} without a confirmed flush",
                    reason.as_str()
                ),
            )),
        }
    }

    fn create(&self, root: &std::path::Path) -> Result<CommandOutcome, AppError> {
        use std::fs;
        let conflict = |m: &str| AppError::new(ErrorCode::Conflict, m);
        let io = |e: std::io::Error| AppError::new(ErrorCode::Internal, e.to_string());
        if !root.is_absolute()
            || root.parent().is_none()
            || root
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "Expected an absolute workspace directory",
            ));
        }
        if !workspace::is_dir_empty(root).map_err(|e| to_app_error(&e))? {
            return Err(conflict("Choose an empty directory for the new workspace"));
        }
        if self.session.current().is_some() {
            self.confirm_flush(FlushReason::SwitchWorkspace)?;
        }
        fs::create_dir_all(root).map_err(io)?;
        let root = workspace::normalize_root(root).map_err(|e| to_app_error(&e))?;
        for name in ["projects", "library", "library/papers", "exports"] {
            fs::create_dir(root.join(name)).map_err(io)?;
        }
        super::initialize_database(&workspace::global_db(&root), super::DatabaseKind::Global)
            .map_err(|e| to_app_error(&e))?;
        workspace::write_marker(&root).map_err(|e| to_app_error(&e))?;
        let status = self.session.open(&root).map_err(|e| to_app_error(&e))?;
        Ok(CommandOutcome::data(json!(status)))
    }

    fn settings(
        &self,
        channel: &str,
        input: &Map<String, Value>,
    ) -> Result<CommandOutcome, AppError> {
        use super::{DatabaseKind, StorageCode};
        let id = self.current_id()?;
        let key = if channel.ends_with(".list") {
            String::new()
        } else {
            let key = require_string(input, "key")?;
            if !is_valid_setting_key(&key) {
                return Err(AppError::new(
                    ErrorCode::InvalidSettingKey,
                    "Invalid settings key",
                ));
            }
            key
        };
        let project = if channel.starts_with("settings.workspace.") {
            None
        } else {
            Some(require_string(input, "projectId")?)
        };
        if channel == "settings.priority.resolve" {
            if let Some(pid) = &project {
                if let Some(row) = self
                    .session
                    .project_setting(&id, pid, &key)
                    .map_err(|e| to_app_error(&e))?
                {
                    return Ok(CommandOutcome::data(
                        json!({"source":"project","value":row.value}),
                    ));
                }
            }
            let row = self
                .session
                .workspace_setting(&id, &key)
                .map_err(|e| to_app_error(&e))?;
            return Ok(CommandOutcome::data(match row {
                Some(row) => json!({"source":"workspace","value":row.value}),
                None => json!({"source":"default","value":null}),
            }));
        }
        let (db, table) = if let Some(pid) = project {
            self.session
                .open_project(&id, &pid)
                .map_err(|e| to_app_error(&e))?;
            (
                self.session
                    .project_handle(&id, &pid)
                    .map_err(|e| to_app_error(&e))?,
                "project_settings",
            )
        } else {
            (
                self.session
                    .handle(&id, DatabaseKind::Global)
                    .map_err(|e| to_app_error(&e))?,
                "settings",
            )
        };
        let prefix = optional_string(input, "prefix")?.unwrap_or_default();
        let err = |e: rusqlite::Error| StorageError::new(StorageCode::Internal, e.to_string());
        let invalid = || AppError::new(ErrorCode::InvalidArgument, "Invalid settings value");
        if channel.ends_with(".set") && !input.contains_key("value") {
            return Err(invalid());
        }
        let stamp = crate::services::now_timestamp();
        let data=db.with(|db|{
            if channel.ends_with(".list") {
                let mut stmt=db.prepare(&format!("SELECT key,value,updated_at FROM {table} WHERE substr(key,1,length(?1))=?1 ORDER BY key")).map_err(err)?;
                let rows=stmt.query_map([&prefix],|r|{
                    let text:String=r.get(1)?;
                    let value=serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
                    Ok(json!({"key":r.get::<_,String>(0)?,"value":value,"updatedAt":r.get::<_,String>(2)?}))
                }).map_err(err)?.collect::<Result<Vec<_>,_>>().map_err(err)?;
                return Ok(Value::Array(rows));
            }
            if channel.ends_with(".delete"){
                let changed=db.execute(&format!("DELETE FROM {table} WHERE key=?1"),[&key]).map_err(err)?;
                return Ok(json!({"deleted":changed>0}));
            }
            let value=&input["value"];
            db.execute(&format!("INSERT INTO {table}(key,value,updated_at) VALUES(?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at"),rusqlite::params![key,value.to_string(),stamp]).map_err(err)?;
            Ok(json!({"key":key,"value":value,"updatedAt":stamp}))
        }).map_err(|e|to_app_error(&e))?;
        Ok(CommandOutcome::data(data))
    }

    fn current_id(&self) -> Result<WorkspaceId, AppError> {
        self.session
            .current()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "no workspace is open"))
    }
}

impl DomainHandler for StorageHandlers {
    fn name(&self) -> &'static str {
        "storage"
    }

    fn channels(&self) -> &'static [&'static str] {
        CHANNELS
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome, AppError> {
        let _transition = if matches!(
            channel,
            "workspace.open" | "workspace.close" | "workspace.create"
        ) {
            Some(self.migrations.reserve()?)
        } else {
            None
        };
        // Job polling continues after the session has switched generations.
        if matches!(
            channel,
            "workspace.migrate.progress" | "workspace.migrate.cancel"
        ) {
            let input = payload.object()?;
            if input.len() != 1 {
                return Err(AppError::new(ErrorCode::InvalidArgument, "只能指定 jobId"));
            }
            let cancel = channel == "workspace.migrate.cancel";
            let data = self
                .migrations
                .lookup(&require_string(input, "jobId")?, cancel)?;
            return Ok(if cancel {
                CommandOutcome::Empty
            } else {
                CommandOutcome::data(data)
            });
        }
        // A request tagged with a generation that has been replaced must not
        // reach the new workspace.
        if let Some(id) = ctx.workspace() {
            self.session
                .ensure_generation(id)
                .map_err(|error| to_app_error(&error))?;
        }
        match channel {
            "workspace.migrate.plan" | "workspace.migrate.start" => {
                let input = payload.object()?;
                if input.len() != 1 {
                    return Err(AppError::new(
                        ErrorCode::InvalidArgument,
                        "只能指定 targetRoot",
                    ));
                }
                let target = require_string(input, "targetRoot")?;
                let host = super::relocate::Host {
                    session: self.session.clone(),
                    flush: self.flush.clone(),
                    validate: self.validate_target.clone(),
                    remember: self.remember_root.clone(),
                };
                let id = ctx
                    .workspace()
                    .cloned()
                    .map(Ok)
                    .unwrap_or_else(|| self.current_id())?;
                let data = self.migrations.prepare(
                    host,
                    id,
                    std::path::Path::new(&target),
                    channel == "workspace.migrate.start",
                )?;
                Ok(CommandOutcome::data(data))
            }
            "workspace.create" => self.create(std::path::Path::new(&require_string(
                payload.object()?,
                "root",
            )?)),
            "settings.workspace.list"
            | "settings.workspace.set"
            | "settings.workspace.delete"
            | "settings.project.list"
            | "settings.project.set"
            | "settings.project.delete"
            | "settings.priority.resolve" => self.settings(channel, payload.object()?),
            "workspace.status" => {
                let status = self
                    .session
                    .status()
                    .map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::data(json!(status)))
            }
            "workspace.open" => {
                let object = payload.object()?;
                let root = require_string(object, "root")?;
                // Switching workspaces drops the old generation's handles, so
                // the renderer has to confirm its flush first.
                if self.session.current().is_some() {
                    self.confirm_flush(FlushReason::SwitchWorkspace)?;
                }
                let status = self
                    .session
                    .open(std::path::Path::new(&root))
                    .map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::data(json!(status)))
            }
            "workspace.close" => {
                if self.session.current().is_some() {
                    self.confirm_flush(FlushReason::Close)?;
                }
                let status = self.session.close().map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::data(json!(status)))
            }
            "workspace.scan" => {
                // A directory walk has no checkpointable interior; the phase
                // boundaries are the contract (job progress belongs to A6).
                ctx.check_cancelled()?;
                let requested: Option<String> = match &payload {
                    Payload::Absent | Payload::Null => None,
                    Payload::Value(value) => {
                        let object = value.as_object().ok_or_else(|| {
                            AppError::new(
                                ErrorCode::InvalidArgument,
                                "workspace.scan: payload must be an object",
                            )
                        })?;
                        optional_string(object, "root")?
                    }
                };
                let report = match requested {
                    Some(root) => WorkspaceSession::scan_root(std::path::Path::new(&root)),
                    None => {
                        let id = self.current_id()?;
                        self.session.scan(&id)
                    }
                }
                .map_err(|error| to_app_error(&error))?;
                ctx.check_cancelled()?;
                Ok(CommandOutcome::data(scan_json(&report)))
            }
            "workspace.projects.list" => {
                // Legacy desktop listed every registered project: the trace
                // for a workspace with an archived project showed all three.
                // `includeArchived: false` is the explicit opt-out.
                let include_archived = match &payload {
                    Payload::Absent | Payload::Null => true,
                    Payload::Value(value) => {
                        let object = value.as_object().ok_or_else(|| {
                            AppError::new(
                                ErrorCode::InvalidArgument,
                                "workspace.projects.list: payload must be an object",
                            )
                        })?;
                        optional_bool(object, "includeArchived")?.unwrap_or(true)
                    }
                };
                let id = self.current_id()?;
                let projects = self
                    .session
                    .projects(&id, include_archived)
                    .map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::data(Value::Array(
                    projects.iter().map(project_json).collect(),
                )))
            }
            "workspace.projects.open" => {
                let object = payload.object()?;
                let project_id = require_string(object, "projectId")?;
                let id = self.current_id()?;
                let project = self
                    .session
                    .open_project(&id, &project_id)
                    .map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::data(project_json(&project)))
            }
            "workspace.projects.close" => {
                let object = payload.object()?;
                let project_id = require_string(object, "projectId")?;
                let id = self.current_id()?;
                self.session
                    .close_project(&id, &project_id)
                    .map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::empty())
            }
            "settings.workspace.get" => {
                let object = payload.object()?;
                let key = require_string(object, "key")?;
                if !is_valid_setting_key(&key) {
                    return Err(AppError::new(
                        ErrorCode::InvalidSettingKey,
                        format!("settings: invalid key {key:?}"),
                    ));
                }
                let id = self.current_id()?;
                let entry = self
                    .session
                    .workspace_setting(&id, &key)
                    .map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::data(entry_json(entry)))
            }
            "settings.project.get" => {
                let object = payload.object()?;
                let project_id = require_string(object, "projectId")?;
                let key = require_string(object, "key")?;
                if !is_valid_setting_key(&key) {
                    return Err(AppError::new(
                        ErrorCode::InvalidSettingKey,
                        format!("settings: invalid key {key:?}"),
                    ));
                }
                let id = self.current_id()?;
                let entry = self
                    .session
                    .project_setting(&id, &project_id, &key)
                    .map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::data(entry_json(entry)))
            }
            "diagnostics.storage" => {
                let data = diagnostics::storage(&self.session, &self.current_id()?)
                    .map_err(|e| to_app_error(&e))?;
                Ok(CommandOutcome::data(data))
            }
            "diagnostics.externalRefs" => {
                let input = payload.object()?;
                let project = require_string(input, "projectId")?;
                let refs = optional_string_array(input, "refIds")?.unwrap_or_default();
                let valid = |id: &str| !id.is_empty() && id.chars().count() <= 64;
                if !valid(&project)
                    || refs.len() > 500
                    || refs.iter().any(|id| !valid(id))
                    || input
                        .keys()
                        .any(|k| !matches!(k.as_str(), "projectId" | "refIds"))
                    || input.get("refIds").is_some_and(Value::is_null)
                {
                    return Err(AppError::new(
                        ErrorCode::InvalidArgument,
                        "无效的引用筛选条件",
                    ));
                }
                let data =
                    diagnostics::external_refs(&self.session, &self.current_id()?, &project, &refs)
                        .map_err(|e| to_app_error(&e))?;
                Ok(CommandOutcome::data(data))
            }
            "diagnostics.integrity" => {
                let (project_ids, include_file_scan) = match &payload {
                    Payload::Absent | Payload::Null => (None, false),
                    Payload::Value(value) => {
                        let object = value.as_object().ok_or_else(|| {
                            AppError::new(
                                ErrorCode::InvalidArgument,
                                "diagnostics.integrity: payload must be an object",
                            )
                        })?;
                        (
                            optional_string_array(object, "projectIds")?,
                            optional_bool(object, "includeFileScan")?.unwrap_or(false),
                        )
                    }
                };
                let id = self.current_id()?;
                let report = diagnostics::run(&self.session, &id, project_ids, include_file_scan)
                    .map_err(|error| to_app_error(&error))?;
                Ok(CommandOutcome::data(serde_json::to_value(report).map_err(
                    |error| {
                        AppError::new(
                            ErrorCode::Internal,
                            format!("cannot serialise diagnostics: {error}"),
                        )
                    },
                )?))
            }
            other => Err(AppError::new(
                ErrorCode::InvalidArgument,
                format!("storage: unknown channel {other}"),
            )),
        }
    }
}

fn project_json(project: &ProjectView) -> Value {
    json!({
        "projectId": project.project_id,
        "name": project.name,
        "dbPath": project.db_path.to_string_lossy(),
        "open": project.open,
    })
}

fn entry_json(entry: Option<SettingEntry>) -> Value {
    match entry {
        None => Value::Null,
        Some(entry) => json!({
            "key": entry.key,
            "value": entry.value,
            "updatedAt": entry.updated_at,
        }),
    }
}

fn scan_json(report: &workspace::ScanReport) -> Value {
    let entries: Vec<Value> = report
        .entries
        .iter()
        .map(|entry| {
            json!({
                "relativePath": entry.relative_path,
                "kind": entry.kind,
                "bytes": entry.bytes,
                "modifiedAt": entry.modified_at,
            })
        })
        .collect();
    json!({
        "root": report.root,
        "entries": entries,
        "totalBytes": report.total_bytes,
        "freeBytes": report.free_bytes,
        "dbBytes": report.db_bytes,
        "libraryBytes": report.library_bytes,
        "warnings": report.warnings,
    })
}

fn require_string(object: &Map<String, Value>, key: &str) -> Result<String, AppError> {
    match object.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("{key} must be a string"),
        )),
        None => Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("{key} is required"),
        )),
    }
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, AppError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("{key} must be a string"),
        )),
    }
}

fn optional_bool(object: &Map<String, Value>, key: &str) -> Result<Option<bool>, AppError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("{key} must be a boolean"),
        )),
    }
}

fn optional_string_array(
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, AppError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(value) => values.push(value.clone()),
                    _ => {
                        return Err(AppError::new(
                            ErrorCode::InvalidArgument,
                            format!("{key} must be an array of strings"),
                        ))
                    }
                }
            }
            Ok(Some(values))
        }
        Some(_) => Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("{key} must be an array of strings"),
        )),
    }
}

/// Path of the configured snapshot root, exposed for the wiring request.
pub fn default_snapshot_root() -> Option<PathBuf> {
    workspace::default_snapshot_root()
}

#[allow(dead_code)]
fn storage_error_to_app(error: StorageError) -> AppError {
    to_app_error(&error)
}
