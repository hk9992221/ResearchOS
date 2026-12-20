//! Workspace services exposed to the desktop dispatcher.
use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::contracts::{
    AppError, CommandOutcome, ErrorCode, EventPort, JobPort, Payload, RequestContext, WorkspacePort,
};
use crate::dispatch::DomainHandler;
use crate::services::backup::{BackupEngine, BackupFault, BackupFlush, BackupRunner, NoFault};
use crate::services::jobs::{JobProgressPort, JobTracker};
use crate::storage::session::to_app_error;
use crate::storage::{DatabaseKind, StorageCode, StorageError, WorkspaceSession};

/// Channels this handler answers. A0 passes this to `Dispatcher::build`.
pub const SERVICES_CHANNELS: &'static [&'static str] = &[
    "ai.availability",
    "ai.batch.dismiss",
    "ai.batch.set",
    "ai.batch.status",
    "ai.chat",
    "ai.models.addManual",
    "ai.models.list",
    "ai.models.refresh",
    "ai.models.remove",
    "ai.outputs.confirm",
    "ai.outputs.discard",
    "ai.outputs.get",
    "ai.outputs.list",
    "ai.outputs.update",
    "ai.probe",
    "ai.providers.create",
    "ai.providers.delete",
    "ai.providers.list",
    "ai.providers.test",
    "ai.providers.update",
    "ai.roles.clear",
    "ai.roles.list",
    "ai.roles.set",
    "ai.secrets.delete",
    "ai.secrets.set",
    "ai.secrets.status",
    "export.import.inspect",
    "export.import.start",
    "export.cancel",
    "export.import.status",
    "export.project.plan",
    "export.project.start",
    "export.project.status",
    "jobs.list",
    "jobs.get",
    "mcp.cli.install",
    "mcp.clients.create",
    "mcp.clients.delete",
    "mcp.clients.list",
    "mcp.clients.update",
    "mcp.confirmations.approve",
    "mcp.confirmations.cancel",
    "mcp.confirmations.get",
    "mcp.confirmations.list",
    "mcp.confirmations.reject",
    "mcp.jobs.cancel",
    "mcp.jobs.get",
    "mcp.jobs.list",
    "mcp.probe",
    "mcp.retention.get",
    "mcp.retention.set",
    "mcp.settings.update",
    "mcp.start",
    "mcp.status",
    "mcp.stop",
    "mcp.tools.list",
    "backup.disable",
    "backup.save",
    "backup.list",
    "backup.restore",
    "backup.cancel",
    "backup.status",
];

/// Composition inputs. A0 builds this from the Tauri app state:
/// the shared A1 session, the event port and the A2 flush handshake.
pub struct ServicesDeps {
    pub session: Arc<WorkspaceSession>,
    pub events: Arc<dyn EventPort>,
    /// `Some` only when `app.flush` is wired; without it a backup is refused
    /// instead of running without a confirmed flush.
    pub flush: Option<Arc<dyn BackupFlush>>,
    /// Failure-injection seam; production uses [`NoFault`].
    pub fault: Arc<dyn BackupFault>,
}

impl ServicesDeps {
    pub fn new(session: Arc<WorkspaceSession>, events: Arc<dyn EventPort>) -> Self {
        Self {
            session,
            events,
            flush: None,
            fault: Arc::new(NoFault),
        }
    }

    pub fn with_flush(mut self, flush: Arc<dyn BackupFlush>) -> Self {
        self.flush = Some(flush);
        self
    }

    pub fn with_fault(mut self, fault: Arc<dyn BackupFault>) -> Self {
        self.fault = fault;
        self
    }
}

/// The domain handler. One instance owns the job tracker, so every domain that
/// needs `JobPort` shares the same state machine through [`Self::job_port`].
pub struct ServicesHandlers {
    session: Arc<WorkspaceSession>,
    tracker: Arc<JobTracker>,
    backup: BackupEngine,
    export: super::export::ExportEngine,
    mcp: Arc<super::mcp::Host>,
}

impl ServicesHandlers {
    /// Composition cannot fail for a reason a caller could handle: the tracker is
    /// freshly created, so registering its first runner cannot be a duplicate.
    pub fn new(deps: ServicesDeps) -> Self {
        let workspace: Arc<dyn WorkspacePort> = deps.session.clone();
        let tracker = Arc::new(JobTracker::new(
            deps.events.clone(),
            Some(workspace),
            Some(deps.session.clone()),
        ));
        let export = super::export::ExportEngine::new(
            deps.session.clone(),
            tracker.clone(),
            deps.events.clone(),
            deps.flush.clone(),
        );
        let backup = BackupEngine::new(
            deps.session.clone(),
            tracker.clone(),
            deps.flush,
            deps.fault,
        );
        tracker
            .register_runner(Arc::new(BackupRunner::new(backup.core())))
            .expect("a fresh job tracker cannot already have a backup runner");
        Self {
            mcp: super::mcp::Host::new(deps.session.clone(), deps.events, tracker.clone()),
            session: deps.session,
            tracker,
            backup,
            export,
        }
    }

    /// The `JobPort` A0 puts in `ServicesPort` for A4 and any other domain.
    pub fn job_port(&self) -> Arc<dyn JobPort> {
        self.tracker.clone()
    }

    /// The same tracker as a [`JobProgressPort`], for domains that execute a
    /// job themselves and must publish progress through the one state machine.
    pub fn job_progress(&self) -> Arc<dyn JobProgressPort> {
        self.tracker.clone()
    }

    /// The concrete tracker, for domains that also wait on a job's value.
    pub fn set_dashboard(&self, port: Arc<dyn crate::contracts::DashboardPort>) {
        let _ = self.mcp.dashboard.set(port);
    }
    pub fn job_tracker(&self) -> Arc<JobTracker> {
        self.tracker.clone()
    }

    fn list_jobs(&self, payload: &Map<String, Value>) -> Result<Value, AppError> {
        let project = optional_string(payload, "projectId")?;
        let state = optional_string(payload, "state")?;
        let limit = match payload.get("limit") {
            None | Some(Value::Null) => 50i64,
            Some(value) => value
                .as_i64()
                .filter(|limit| (1..=200).contains(limit))
                .ok_or_else(|| {
                    AppError::new(
                        ErrorCode::InvalidArgument,
                        "limit must be an integer 1..200",
                    )
                })?,
        };
        check_keys(payload, &["projectId", "state", "limit"])?;
        let Some(id) = self.session.current() else {
            // Electron answers an empty list when the runtime is closed.
            return Ok(Value::Array(Vec::new()));
        };
        let handle = self
            .session
            .handle(&id, DatabaseKind::Global)
            .map_err(|error| to_app_error(&error))?;
        let rows = handle
            .with(|conn| {
                let mut sql = String::from(
                    "SELECT id, tool, project_id, client_id, state, progress, stage, read_only, \
                     params_json, result_json, error_json, created_at, started_at, finished_at, trace_id \
                     FROM mcp_job WHERE client_id = 'desktop'",
                );
                let mut values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
                if let Some(project) = project.as_deref() {
                    sql.push_str(" AND project_id = ?");
                    values.push(Box::new(project.to_owned()));
                }
                if let Some(state) = state.as_deref() {
                    if !matches!(
                        state,
                        "queued" | "running" | "succeeded" | "failed" | "cancelled"
                    ) {
                        return Err(StorageError::new(
                            StorageCode::Internal,
                            "invalid job state filter",
                        ));
                    }
                    sql.push_str(" AND state = ?");
                    values.push(Box::new(state.to_owned()));
                }
                sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?");
                values.push(Box::new(limit));
                let mut statement = conn.prepare(&sql).map_err(storage_internal)?;
                let mapped = statement
                    .query_map(
                        rusqlite::params_from_iter(values.iter().map(|value| value.as_ref())),
                        job_row,
                    )
                    .map_err(storage_internal)?;
                let mut jobs = Vec::new();
                for row in mapped {
                    jobs.push(row.map_err(storage_internal)?);
                }
                Ok(jobs)
            })
            .map_err(|error| to_app_error(&error))?;
        Ok(Value::Array(rows))
    }

    fn get_job(&self, payload: &Map<String, Value>) -> Result<Value, AppError> {
        check_keys(payload, &["jobId"])?;
        let job_id = payload
            .get("jobId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "jobId is required"))?;
        let Some(id) = self.session.current() else {
            return Err(AppError::new(
                ErrorCode::NotWorkspace,
                "job runtime is not open",
            ));
        };
        let handle = self
            .session
            .handle(&id, DatabaseKind::Global)
            .map_err(|error| to_app_error(&error))?;
        let row: Option<Value> = handle
            .with(|conn| {
                let row = conn
                    .query_row(
                        "SELECT id, tool, project_id, client_id, state, progress, stage, read_only, \
                         params_json, result_json, error_json, created_at, started_at, finished_at, trace_id \
                         FROM mcp_job WHERE id = ?1",
                        params![job_id],
                        job_row,
                    )
                    .optional()
                    .map_err(storage_internal)?;
                Ok(row)
            })
            .map_err(|error| to_app_error(&error))?;
        row.ok_or_else(|| {
            AppError::new(ErrorCode::NotFound, format!("job {job_id} was not found"))
                .detail("jobId", job_id.to_owned())
        })
    }
}

impl DomainHandler for ServicesHandlers {
    fn attach_registry(&self, registry: std::sync::Weak<crate::dispatch::DomainRegistry>) {
        self.mcp.attach(registry);
        super::ai::resume(&self.session);
    }
    fn workspace_changed(&self) {
        self.mcp.reconcile();
        super::ai::resume(&self.session);
    }
    fn name(&self) -> &'static str {
        "services"
    }

    fn channels(&self) -> &'static [&'static str] {
        SERVICES_CHANNELS
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome, AppError> {
        match channel {
            key if key.starts_with("ai.") => super::ai::command(
                &self.session,
                key,
                payload.as_value().unwrap_or(&Value::Null),
            ),
            "jobs.list" => {
                let object = empty_object(&payload)?;
                Ok(CommandOutcome::Data(self.list_jobs(&object)?))
            }
            "jobs.get" => {
                let object = payload.object()?;
                Ok(CommandOutcome::Data(self.get_job(object)?))
            }
            key if key.starts_with("mcp.") => Ok(CommandOutcome::Data(
                self.mcp
                    .command(key, payload.as_value().unwrap_or(&Value::Null))?,
            )),
            key if key.starts_with("export.") => self.export.command(ctx, key, payload),
            key if key.starts_with("backup.") => self.backup.command(ctx, key, payload),
            other => Err(AppError::new(
                ErrorCode::Unsupported,
                format!("services handler does not own {other}"),
            )),
        }
    }
}

/// Builds the handler from the same inputs the dispatcher gets, for A0's
/// `compose_handlers()`.
pub fn handlers(deps: ServicesDeps) -> Arc<dyn DomainHandler> {
    Arc::new(ServicesHandlers::new(deps))
}

fn empty_object(payload: &Payload) -> Result<Map<String, Value>, AppError> {
    match payload {
        Payload::Absent | Payload::Null | Payload::Value(Value::Null) => Ok(Map::new()),
        Payload::Value(Value::Object(map)) => Ok(map.clone()),
        Payload::Value(_) => Err(AppError::new(
            ErrorCode::InvalidArgument,
            "payload must be an object",
        )),
    }
}

fn optional_string(payload: &Map<String, Value>, key: &str) -> Result<Option<String>, AppError> {
    match payload.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("{key} must be a string"),
        )),
    }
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

pub(super) fn job_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let params_json: Option<String> = row.get(8)?;
    let result_json: Option<String> = row.get(9)?;
    let error_json: Option<String> = row.get(10)?;
    let read_only: i64 = row.get(7)?;
    Ok(json!({
        "id": row.get::<_, String>(0)?,
        "tool": row.get::<_, String>(1)?,
        "projectId": row.get::<_, Option<String>>(2)?,
        "clientId": row.get::<_, String>(3)?,
        "state": row.get::<_, String>(4)?,
        "progress": row.get::<_, i64>(5)?,
        "stage": row.get::<_, String>(6)?,
        "readOnly": read_only != 0,
        "params": decode(params_json),
        "result": decode(result_json),
        "error": decode(error_json),
        "createdAt": row.get::<_, String>(11)?,
        "startedAt": row.get::<_, Option<String>>(12)?,
        "finishedAt": row.get::<_, Option<String>>(13)?,
        "traceId": row.get::<_, Option<String>>(14)?
    }))
}

fn decode(raw: Option<String>) -> Value {
    match raw {
        None => Value::Null,
        Some(raw) => serde_json::from_str(&raw).unwrap_or(Value::String(raw)),
    }
}

fn storage_internal(error: rusqlite::Error) -> StorageError {
    StorageError::new(StorageCode::Internal, error.to_string())
}
