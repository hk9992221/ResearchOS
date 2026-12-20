use std::fmt::{self, Display};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::contracts::error::{AppError, ErrorCode};

/// Label of the only window allowed to call commands. Matches
/// `native/tauri.conf.json` and `capabilities/main-window.json`.
pub const MAIN_WINDOW_LABEL: &str = "main";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPolicy {
    main_label: &'static str,
}

impl WindowPolicy {
    pub const fn new(main_label: &'static str) -> Self {
        Self { main_label }
    }

    pub const fn main_label(&self) -> &'static str {
        self.main_label
    }
}

impl Default for WindowPolicy {
    fn default() -> Self {
        Self::new(MAIN_WINDOW_LABEL)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowRole {
    Main,
    Plugin,
    Auxiliary,
}

/// A window identity that has been checked against the platform label. There is
/// no public constructor: this can only be produced by [`VerifiedWindow::verify`]
/// with a label the caller read from Tauri itself. Renderer-supplied window,
/// workspace, permission or plugin identities are never trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWindow {
    label: String,
    role: WindowRole,
}

impl VerifiedWindow {
    pub fn verify(label: &str, policy: &WindowPolicy) -> Result<Self, AppError> {
        let label = label.trim();
        if label.is_empty() {
            return Err(AppError::new(
                ErrorCode::Forbidden,
                "Command rejected: missing window identity",
            ));
        }
        if label == policy.main_label() {
            return Ok(Self {
                label: label.to_owned(),
                role: WindowRole::Main,
            });
        }
        let role = if label.starts_with("plugin") {
            WindowRole::Plugin
        } else {
            WindowRole::Auxiliary
        };
        Err(AppError::new(
            ErrorCode::Forbidden,
            "Command rejected: sender is not the main window",
        )
        .detail("window", label)
        .detail("role", role_name(role))
        .detail("mainWindow", policy.main_label()))
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn role(&self) -> WindowRole {
        self.role
    }

    pub fn is_main(&self) -> bool {
        self.role == WindowRole::Main
    }
}

fn role_name(role: WindowRole) -> &'static str {
    match role {
        WindowRole::Main => "main",
        WindowRole::Plugin => "plugin",
        WindowRole::Auxiliary => "auxiliary",
    }
}

/// Opaque workspace generation code assigned by A1's workspace session. It is
/// used to discard results from a previous workspace; it is not a filesystem
/// permission and cannot be supplied by the renderer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct WorkspaceId(String);

impl WorkspaceId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for WorkspaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestId(String);

impl RequestId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Monotonic per process, unique enough for logs and cancellation wiring.
    pub fn next() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        Self(format!("req-{nanos:x}-{sequence}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Cancellation signal shared by a request, its job and its I/O. Clones share
/// the same flag; cancelling any clone cancels all of them.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<(), AppError> {
        if self.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::Interrupted,
                "Request was cancelled",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct RequestContext {
    request_id: RequestId,
    window: VerifiedWindow,
    workspace: Option<WorkspaceId>,
    cancellation: CancellationToken,
    mcp: Option<(String, String, bool)>,
}

impl RequestContext {
    pub fn new(
        window: VerifiedWindow,
        workspace: Option<WorkspaceId>,
        request_id: RequestId,
        cancellation: CancellationToken,
    ) -> Self {
        Self {
            request_id,
            window,
            workspace,
            cancellation,
            mcp: None,
        }
    }

    pub(crate) fn with_mcp(mut self, client: &str, tool: &str, read_only: bool) -> Self {
        self.mcp = Some((client.to_string(), tool.to_string(), read_only));
        self
    }
    pub fn actor(&self) -> &'static str {
        if self.mcp.is_some() {
            "mcp"
        } else {
            "user"
        }
    }
    pub fn mcp_principal(&self) -> Option<(&str, &str, bool)> {
        self.mcp
            .as_ref()
            .map(|(client, tool, read)| (client.as_str(), tool.as_str(), *read))
    }
    pub fn with_cancellation(mut self, cancellation: CancellationToken) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub fn with_workspace(mut self, workspace: Option<WorkspaceId>) -> Self {
        self.workspace = workspace;
        self
    }

    pub fn request_id(&self) -> &RequestId {
        &self.request_id
    }

    pub fn window(&self) -> &VerifiedWindow {
        &self.window
    }

    pub fn workspace(&self) -> Option<&WorkspaceId> {
        self.workspace.as_ref()
    }

    pub fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }

    pub fn check_cancelled(&self) -> Result<(), AppError> {
        self.cancellation.check()
    }
}
