use serde_json::Value;

use crate::contracts::{AppError, ErrorCode, WorkspaceId};
use crate::storage::WorkspaceSession;

use super::store::storage_error;

// Matches the workspace setting used by core, including plugin ids with repeated dots.
pub fn key(id: &str) -> String {
    use std::fmt::Write;
    let mut key = String::from("plugins.activation.p");
    for byte in id.bytes() {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

pub struct Policy {
    pub mode: &'static str,
    pub background: bool,
    pub workspace: bool,
}

impl Policy {
    pub fn load(
        session: &WorkspaceSession,
        workspace: &WorkspaceId,
        id: &str,
        snapshot: &Value,
    ) -> Result<Self, AppError> {
        let setting = session
            .workspace_setting(workspace, &key(id))
            .map_err(storage_error)?;
        let value = setting.as_ref().and_then(|s| s.value.as_str());
        let mode = match value {
            Some("workspace") => "workspace",
            Some("onDemand") => "onDemand",
            _ => "developer",
        };
        let events = snapshot.get("activationEvents");
        let background = mode == "workspace"
            || (mode == "developer" && (events.is_none() || value == Some("approved")));
        let workspace = background
            && (mode == "workspace"
                || events.is_none()
                || events
                    .and_then(Value::as_array)
                    .is_some_and(|list| list.iter().any(|v| v == "onWorkspaceOpen")));
        Ok(Self {
            mode,
            background,
            workspace,
        })
    }

    pub fn setting(
        mode: &str,
        events: Option<&[String]>,
        confirmed: bool,
    ) -> Result<&'static str, AppError> {
        let needs_approval = mode == "workspace"
            || (mode == "developer"
                && events.map_or(true, |list| {
                    list.iter()
                        .any(|s| s == "onWorkspaceOpen" || s.starts_with("onEvent:"))
                }));
        if needs_approval && !confirmed {
            return Err(AppError::new(
                ErrorCode::UserConfirmationRequired,
                "background activation requires confirmation",
            ));
        }
        match mode {
            "workspace" => Ok("workspace"),
            "onDemand" => Ok("onDemand"),
            "developer" if confirmed => Ok("approved"),
            "developer" => Ok("developer"),
            _ => Err(AppError::new(
                ErrorCode::InvalidArgument,
                "unknown activation mode",
            )),
        }
    }

    pub fn matches_entry(&self, events: Option<&[String]>, kind: &str, id: &str) -> bool {
        if self.mode != "developer" {
            return true;
        }
        let name = if kind == "panel" {
            "onPanel"
        } else {
            "onCommand"
        };
        let target = format!("{name}:{id}");
        let mut explicit = false;
        for event in events.unwrap_or_default() {
            if event == name || event == &target {
                return true;
            }
            if event.starts_with("onPanel") || event.starts_with("onCommand") {
                explicit = true;
            }
        }
        !explicit
    }
}
