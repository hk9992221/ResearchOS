//! In-process implementation of the frozen `DashboardPort` (A0, m00692).
//!
//! Electron answered the `dashboard.local` MessagePort from preload, reading
//! the renderer's own `localStorage`. Tauri has no `MessageChannelMain`, so the
//! port becomes a request/reply pair over the existing core event API: Rust
//! emits `researchos:dashboard:request`, the Tauri entry's responder
//! (`packages/desktop/tauri/dashboard.ts`) touches the same localStorage keys
//! the renderer already uses, and answers on `researchos:dashboard:reply`.
//! No Tauri command is added, and no path outside `/p/<id>` can be navigated.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{Emitter, Listener, Manager};

use crate::contracts::{
    AppError, DashboardPort, DashboardSnapshot, DashboardUpdate, ErrorCode, RequestId,
    MAIN_WINDOW_LABEL,
};

use super::dashboard::{window_not_ready, MATERIAL_PATH_PREFIX};

pub const DASHBOARD_REQUEST_EVENT: &str = "researchos:dashboard:request";
pub const DASHBOARD_REPLY_EVENT: &str = "researchos:dashboard:reply";
/// Same budget the Electron wire used before giving up.
pub const DASHBOARD_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_REPLY_BYTES: usize = 1 << 20;

pub struct TauriDashboard {
    app: tauri::AppHandle,
    timeout: Duration,
}

impl TauriDashboard {
    pub fn new(app: tauri::AppHandle) -> Self {
        Self {
            app,
            timeout: DASHBOARD_TIMEOUT,
        }
    }

    pub fn with_timeout(app: tauri::AppHandle, timeout: Duration) -> Self {
        Self { app, timeout }
    }

    fn main_window(&self) -> Result<tauri::WebviewWindow, AppError> {
        self.app
            .get_webview_window(MAIN_WINDOW_LABEL)
            .ok_or_else(window_not_ready)
    }

    /// Sends one request and waits for the reply carrying the same id.
    fn round_trip(&self, request: Value) -> Result<Value, AppError> {
        let window = self.main_window()?;
        let reply_id = request
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::new(ErrorCode::Internal, "Dashboard request lost its id"))?
            .to_owned();
        let slot = Arc::new((Mutex::new(None::<Value>), Condvar::new()));
        let waiter = Arc::clone(&slot);
        let listener = self.app.listen_any(DASHBOARD_REPLY_EVENT, move |event| {
            let payload = event.payload();
            if payload.len() > MAX_REPLY_BYTES {
                return;
            }
            let Ok(reply) = serde_json::from_str::<Value>(payload) else {
                return;
            };
            if reply.get("id").and_then(Value::as_str) != Some(reply_id.as_str()) {
                return;
            }
            let (lock, wake) = &*waiter;
            let mut ready = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            *ready = Some(reply);
            wake.notify_all();
        });

        let result = match window.emit(DASHBOARD_REQUEST_EVENT, request) {
            Err(error) => Err(AppError::new(
                ErrorCode::CapabilityInvalid,
                format!("Cannot reach the desktop window: {error}"),
            )),
            Ok(()) => {
                let (lock, wake) = &*slot;
                let ready = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let (ready, _) = wake
                    .wait_timeout(ready, self.timeout)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                ready.clone().ok_or_else(window_not_ready)
            }
        };
        self.app.unlisten(listener);
        result
    }
}

/// Trimmed, non-empty workspace root.
pub fn validate_root(root: &str) -> Result<&str, AppError> {
    let trimmed = root.trim();
    if trimmed.is_empty() {
        return Err(
            AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                .detail("field", "root"),
        );
    }
    Ok(trimmed)
}

/// Only `/p/<id>` is a legal material target; traversal and encoding tricks are
/// rejected before anything is navigated.
pub fn validate_material_path(path: &str) -> Result<&str, AppError> {
    let invalid =
        || AppError::new(ErrorCode::InvalidArgument, "Invalid material").detail("path", path);
    let Some(rest) = path.strip_prefix(MATERIAL_PATH_PREFIX) else {
        return Err(invalid());
    };
    if rest.is_empty() || rest.contains("..") || rest.to_ascii_lowercase().contains("%2e") {
        return Err(invalid());
    }
    if rest
        .chars()
        .any(|c| c.is_control() || c == '\\' || c == '"')
    {
        return Err(invalid());
    }
    Ok(path)
}

/// Parses the responder's `snapshot` object.
pub fn parse_dashboard_snapshot(reply: &Value) -> Result<DashboardSnapshot, AppError> {
    let snapshot = reply.get("snapshot").ok_or_else(|| {
        AppError::new(
            ErrorCode::Internal,
            "Desktop window returned no dashboard state",
        )
    })?;
    let strings = |name: &str| -> Result<Vec<String>, AppError> {
        match snapshot.get(name) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str().map(str::to_owned).ok_or_else(|| {
                        AppError::new(ErrorCode::Internal, "Invalid dashboard state")
                            .detail("field", name)
                    })
                })
                .collect(),
            Some(_) => Err(
                AppError::new(ErrorCode::Internal, "Invalid dashboard state").detail("field", name),
            ),
        }
    };
    let values = |name: &str| -> Result<Vec<Value>, AppError> {
        match snapshot.get(name) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => Ok(items.clone()),
            Some(_) => Err(
                AppError::new(ErrorCode::Internal, "Invalid dashboard state").detail("field", name),
            ),
        }
    };
    let capture = match snapshot.get("capture") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(
                AppError::new(ErrorCode::Internal, "Invalid dashboard state")
                    .detail("field", "capture"),
            )
        }
    };
    Ok(DashboardSnapshot {
        pinned: strings("pinned")?,
        capture,
        recent: values("recent")?,
        positions: values("positions")?,
    })
}

impl DashboardPort for TauriDashboard {
    fn read(&self, root: &str, project_id: Option<&str>) -> Result<DashboardSnapshot, AppError> {
        let root = validate_root(root)?;
        let id = RequestId::next();
        let mut request = json!({
            "id": id.as_str(),
            "op": "read",
            "root": root,
        });
        if let Some(project_id) = project_id {
            request["projectId"] = json!(project_id);
        }
        let reply = self.round_trip(request)?;
        parse_dashboard_snapshot(&reply)
    }

    fn update(&self, root: &str, update: DashboardUpdate) -> Result<(), AppError> {
        let root = validate_root(root)?;
        let body = serde_json::to_value(&update)
            .map_err(|error| AppError::new(ErrorCode::Internal, error.to_string()))?;
        let id = RequestId::next();
        let reply = self.round_trip(json!({
            "id": id.as_str(),
            "op": "update",
            "root": root,
            "update": body,
        }))?;
        if reply.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        let message = reply
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Desktop window rejected the dashboard update");
        Err(AppError::new(ErrorCode::InvalidArgument, message))
    }

    fn open(&self, path: &str) -> Result<(), AppError> {
        let target = validate_material_path(path)?;
        let window = self.main_window()?;
        // JSON string escaping, never bare interpolation.
        let literal = serde_json::to_string(target)
            .map_err(|error| AppError::new(ErrorCode::Internal, error.to_string()))?;
        window
            .eval(format!("window.location.hash = {literal};"))
            .map_err(|error| {
                AppError::new(
                    ErrorCode::CapabilityInvalid,
                    format!("Cannot route the desktop window: {error}"),
                )
            })
    }
}
