//! `dashboard.local`: the private request/reply channel the MCP dashboard
//! service uses to read and update the home page.
//!
//! Under Electron this was a `MessageChannelMain` port: the main process posted
//! `{root, request}` with `port2`, the preload answered
//! `{pinned, capture, recent, positions}` and closed the port. Tauri has no
//! MessagePort, so the shell resolves the same request from Rust and the
//! WebView only supplies the storage-backed values.
//!
//! This is deliberately **not** a `CommandChannel`: it is scoped to the main
//! window, carries a workspace root, and its `open` op drives the router. It
//! must never be reachable from a remote page, a plugin iframe or a plugin
//! script, and it must not appear in `COMMAND_CHANNELS`.

use serde_json::{json, Value};

use crate::contracts::{AppError, ErrorCode};

/// Renderer-side channel name. Kept for the preload parity tests.
pub const DASHBOARD_LOCAL_CHANNEL: &str = "dashboard.local";

/// Only material routes may be opened from the dashboard service.
pub const MATERIAL_PATH_PREFIX: &str = "/p/";

/// Draft keys written by `useBodyEditor.ts`. They are listed here because the
/// handoff out of the Electron WebView depends on the exact prefix.
pub const DRAFT_STORAGE_PREFIX: &str = "researchos.draft.v1:";

pub fn pinned_key(root: &str) -> String {
    format!("researchos.home.pinned:{root}")
}

pub fn capture_key(root: &str) -> String {
    format!("researchos.home.capture:{root}")
}

pub fn recent_key(root: &str) -> String {
    format!("researchos.recent-work.v1:{root}")
}

/// `JSON.stringify([root, projectId])`, as the renderer builds it.
pub fn position_key(root: &str, project_id: &str) -> String {
    format!(
        "researchos.positions.v1:{}",
        json!([root, project_id]).to_string()
    )
}

/// `capture` distinguishes "leave as is" from "clear" from "set", because the
/// preload treated a missing key and an explicit `null` differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureUpdate {
    Keep,
    Clear,
    Set(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardUpdate {
    pub pinned: Option<Vec<String>>,
    pub capture: CaptureUpdate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DashboardOp {
    Read,
    Update(DashboardUpdate),
    Open { path: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardRequest {
    pub root: String,
    pub op: DashboardOp,
}

impl DashboardRequest {
    /// Parses the `{root, request}` envelope the main process used to post.
    /// Unknown ops and non-material `open` targets are rejected, never
    /// clamped into a safe-looking default.
    pub fn parse(value: &Value) -> Result<Self, AppError> {
        let envelope = value.as_object().ok_or_else(|| {
            AppError::new(
                ErrorCode::InvalidArgument,
                "dashboard.local requires a request object",
            )
        })?;
        let root = envelope
            .get("root")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|root| !root.is_empty())
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::InvalidArgument,
                    "dashboard.local requires a workspace root",
                )
                .detail("field", "root")
            })?;
        let request = envelope
            .get("request")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::InvalidArgument,
                    "dashboard.local requires a request object",
                )
                .detail("field", "request")
            })?;
        let op = request.get("op").and_then(Value::as_str).ok_or_else(|| {
            AppError::new(ErrorCode::InvalidArgument, "dashboard.local requires an op")
                .detail("field", "op")
        })?;
        let op = match op {
            "read" => DashboardOp::Read,
            "update" => DashboardOp::Update(parse_update(request)?),
            "open" => DashboardOp::Open {
                path: parse_material_path(request)?,
            },
            other => {
                return Err(AppError::new(
                    ErrorCode::InvalidArgument,
                    format!("Unknown dashboard op: {other}"),
                )
                .detail("field", "op"))
            }
        };
        Ok(Self {
            root: root.to_owned(),
            op,
        })
    }
}

fn parse_update(request: &serde_json::Map<String, Value>) -> Result<DashboardUpdate, AppError> {
    let pinned = match request.get("pinned") {
        None => None,
        Some(Value::Array(items)) => {
            let mut pinned = Vec::with_capacity(items.len());
            for item in items {
                let id = item.as_str().ok_or_else(|| {
                    AppError::new(
                        ErrorCode::InvalidArgument,
                        "dashboard.local pinned ids must be strings",
                    )
                    .detail("field", "pinned")
                })?;
                pinned.push(id.to_owned());
            }
            Some(pinned)
        }
        Some(_) => {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "dashboard.local pinned must be an array of project ids",
            )
            .detail("field", "pinned"))
        }
    };
    let capture = match request.get("capture") {
        None => CaptureUpdate::Keep,
        Some(Value::Null) => CaptureUpdate::Clear,
        Some(Value::String(id)) => CaptureUpdate::Set(id.clone()),
        Some(_) => {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "dashboard.local capture must be a project id or null",
            )
            .detail("field", "capture"))
        }
    };
    Ok(DashboardUpdate { pinned, capture })
}

fn parse_material_path(request: &serde_json::Map<String, Value>) -> Result<String, AppError> {
    let path = request.get("path").and_then(Value::as_str).ok_or_else(|| {
        AppError::new(ErrorCode::InvalidArgument, "Invalid material").detail("field", "path")
    })?;
    if !path.starts_with(MATERIAL_PATH_PREFIX) {
        return Err(
            AppError::new(ErrorCode::InvalidArgument, "Invalid material").detail("path", path),
        );
    }
    Ok(path.to_owned())
}

/// The old main process threw `AppError(CAPABILITY_INVALID, '桌面窗口未就绪')`
/// when the dashboard service asked before the main window existed.
pub fn window_not_ready() -> AppError {
    AppError::new(ErrorCode::CapabilityInvalid, "桌面窗口未就绪")
}
