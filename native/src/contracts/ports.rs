use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::context::{RequestContext, WorkspaceId};
use crate::contracts::error::{AppError, ErrorCode};

/// Runtime event relayed to the renderer, shape-compatible with the `AppEvent`
/// union in `packages/shared/src/ipc.ts` (`{type, ...payload}`).
#[derive(Debug, Clone, PartialEq)]
pub struct AppEvent {
    event_type: String,
    payload: Map<String, Value>,
}

impl AppEvent {
    /// `researchos:event:` prefix, matching `appEventChannel` in shared/ipc.ts.
    pub const CHANNEL_PREFIX: &'static str = "researchos:event:";

    pub fn new(
        event_type: impl Into<String>,
        payload: Map<String, Value>,
    ) -> Result<Self, AppError> {
        let event_type = event_type.into();
        if event_type.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "Event type must not be empty",
            ));
        }
        if payload.contains_key("type") {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "Event payload must not override the `type` field",
            )
            .detail("eventType", event_type));
        }
        Ok(Self {
            event_type,
            payload,
        })
    }

    pub fn event_type(&self) -> &str {
        &self.event_type
    }

    pub fn payload(&self) -> &Map<String, Value> {
        &self.payload
    }

    /// `{type: eventType, ...payload}`.
    pub fn to_json(&self) -> Value {
        let mut map = self.payload.clone();
        map.insert("type".to_owned(), Value::String(self.event_type.clone()));
        Value::Object(map)
    }

    /// Tauri v2 rejects `.` in event names (`only alphanumeric, '-', '/', ':',
    /// '_' permitted`), and a rejected emit is logged and dropped, so a raw
    /// `researchos:event:app.flush` never reaches the renderer. The type's dots
    /// therefore travel as `/`; `to_json()` still carries the literal type, so
    /// nothing has to reverse the mapping. `appEventChannel` in
    /// `packages/shared/src/ipc.ts` must encode identically.
    pub fn channel(&self) -> String {
        format!(
            "{}{}",
            Self::CHANNEL_PREFIX,
            encode_event_type(&self.event_type)
        )
    }
}

/// Wire spelling of an event type inside a Tauri event name.
pub fn encode_event_type(event_type: &str) -> String {
    event_type.replace('.', "/")
}

/// Event egress. The Tauri adapter forwards to `Emitter::emit`; tests and
/// headless builds use [`NoopEventPort`]. Emission is best-effort: a closed or
/// missing window must never fail the command that produced the event.
pub trait EventPort: Send + Sync {
    fn emit(&self, event: &AppEvent);
}

#[derive(Debug, Default)]
pub struct NoopEventPort;

impl EventPort for NoopEventPort {
    fn emit(&self, _event: &AppEvent) {}
}

/// Mirror of `WorkspaceStatus` in `packages/shared/src/types/workspace.ts`.
/// `null` fields serialise as `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceStatus {
    pub root: Option<String>,
    pub name: String,
    pub initialized: bool,
    pub marker_version: Option<u32>,
    pub schema_version: Option<u32>,
    pub open: bool,
    pub project_count: u32,
    pub warnings: Vec<String>,
}

impl WorkspaceStatus {
    /// The "no workspace open" answer. It is a real state, not an error.
    pub fn closed() -> Self {
        Self {
            root: None,
            name: String::new(),
            initialized: false,
            marker_version: None,
            schema_version: None,
            open: false,
            project_count: 0,
            warnings: Vec::new(),
        }
    }
}

/// A1 owns the implementation (`native/src/storage/`). Other domains read the
/// workspace through this port instead of opening their own database.
pub trait WorkspacePort: Send + Sync {
    /// Current workspace generation code, `None` when no workspace is open.
    fn current(&self) -> Option<WorkspaceId>;

    fn status(&self) -> Result<WorkspaceStatus, AppError>;

    /// Opens an existing workspace read/write session. Never initialises a
    /// missing workspace: that requires an explicit create.
    fn open(&self, root: &str) -> Result<WorkspaceStatus, AppError>;

    /// Releases the session and invalidates the generation code.
    fn close(&self) -> Result<WorkspaceStatus, AppError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// Opaque job identifier owned by A6.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(String);

impl JobId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRequest {
    pub kind: String,
    pub payload: Map<String, Value>,
}

/// Mirror of `JobRef` + progress fields used by `job.progress` events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSnapshot {
    pub job_id: String,
    pub state: JobState,
    pub percent: f32,
    pub stage: String,
    pub error: Option<String>,
}

/// A6 owns the implementation (`native/src/services/`). A single tracker owns
/// progress, cancellation and the terminal state of every job.
pub trait JobPort: Send + Sync {
    /// Starts a job bound to the requesting context; cancelling the context
    /// cancels the job.
    fn start(&self, ctx: &RequestContext, job_request: JobRequest) -> Result<JobId, AppError>;

    fn snapshot(&self, job_id: &str) -> Result<JobSnapshot, AppError>;

    fn cancel(&self, job_id: &str) -> Result<(), AppError>;
}

/// Home-screen state the dashboard MCP service reads: what the renderer keeps
/// in WebView localStorage today (`researchos.home.pinned:<root>`,
/// `researchos.home.capture:<root>`, `researchos.recent-work.v1:<root>`,
/// `researchos.positions.v1:[root, projectId]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSnapshot {
    #[serde(default)]
    pub pinned: Vec<String>,
    #[serde(default)]
    pub capture: Option<String>,
    #[serde(default)]
    pub recent: Vec<Value>,
    #[serde(default)]
    pub positions: Vec<Value>,
}

/// Mirrors the renderer's `DesktopRequest` update payload: an absent field is
/// unchanged, `capture: null` removes the capture, `pinned` replaces the list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<Option<String>>,
}

/// A2 owns the implementation over the live main window; A6's dashboard
/// service is the only consumer. In Tauri there is no `MessageChannelMain`, so
/// the old main-process -> preload `dashboard.local` port is replaced by this
/// in-process seam: it adds no second IPC channel and keeps the renderer's
/// localStorage reads exactly as they are.
pub trait DashboardPort: Send + Sync {
    /// `dashboard.desktop` `{op:'read'}`.
    fn read(&self, root: &str, project_id: Option<&str>) -> Result<DashboardSnapshot, AppError>;

    /// `dashboard.desktop` `{op:'update'}`. Writing does not navigate.
    fn update(&self, root: &str, update: DashboardUpdate) -> Result<(), AppError>;

    /// `dashboard.desktop` `{op:'open'}`: routes the main window to a material
    /// page. Only `/p/<id>` is legal; anything else is `INVALID_ARGUMENT` and
    /// must not navigate.
    fn open(&self, path: &str) -> Result<(), AppError>;
}

/// Convenience for domains that need an event sink and a job tracker together.
#[derive(Clone)]
pub struct ServicesPort {
    pub events: Arc<dyn EventPort>,
    pub jobs: Option<Arc<dyn JobPort>>,
    pub workspace: Option<Arc<dyn WorkspacePort>>,
}
