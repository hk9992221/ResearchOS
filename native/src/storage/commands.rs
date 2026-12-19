//! The ten pilot commands A1 owns.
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

/// Channels this module implements. Everything else in the shared catalog is a
/// declared gap, listed in `docs/tauri/runs/r01/A1/report.md`.
pub const CHANNELS: &[&str] = &[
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

pub struct StorageHandlers {
    session: Arc<WorkspaceSession>,
    flush: Option<Arc<dyn FlushPort>>,
}

impl StorageHandlers {
    pub fn new(session: Arc<WorkspaceSession>) -> Self {
        Self {
            session,
            flush: None,
        }
    }

    /// Wires the renderer flush handshake. Without it a switch or a close is
    /// refused, because neither may drop handles unconfirmed.
    pub fn with_flush(mut self, flush: Arc<dyn FlushPort>) -> Self {
        self.flush = Some(flush);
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
        // A request tagged with a generation that has been replaced must not
        // reach the new workspace.
        if let Some(id) = ctx.workspace() {
            self.session
                .ensure_generation(id)
                .map_err(|error| to_app_error(&error))?;
        }
        match channel {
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
