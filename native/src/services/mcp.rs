//! `mcp.status` for the native build.
//!
//! The native build ships no MCP server yet, so the honest answer is: the
//! configuration is whatever the workspace says, the server is not running,
//! and `lastError` says why. The Electron renderer already handles exactly that
//! shape (`mcpStatusFrom` with a `null` runtime snapshot); it must never be
//! told "connected" when nothing is listening on the port.
//!
//! Configuration is read through A1's session so the same `global.db` rows the
//! Electron build wrote are the source of truth. Client and confirmation counts
//! are real rows from `mcp_client` / `mcp_confirmation`; tool count is 0 because
//! no tool catalog is served by this build.
//!
//! No socket is opened, no port is probed and no credential is touched.

use serde_json::{json, Value};

use crate::contracts::AppError;
use crate::storage::session::to_app_error;
use crate::storage::{DatabaseKind, StorageCode, StorageError, WorkspaceSession};

/// Defaults from `packages/core/src/modules/mcp/sdk-server.ts`.
pub const MCP_HOST: &str = "127.0.0.1";
pub const MCP_PORT: u16 = 39217;
pub const MCP_PATH: &str = "/mcp";
/// Default access mode (`mcp.access_mode`).
pub const MCP_ACCESS_MODE: &str = "read-write";
/// Reported when no workspace is open. Matches the Electron desktop handler.
pub const MCP_NO_WORKSPACE: &str = "工作区未打开，MCP 服务不可用";
/// Reported when a workspace is open but this build runs no server.
pub const MCP_NOT_SERVED: &str = "原生构建未启动 MCP 服务（无工具目录，未监听端口）";

pub fn status(session: &WorkspaceSession) -> Result<Value, AppError> {
    let Some(id) = session.current() else {
        return Ok(json!({
            "enabled": true,
            "httpEnabled": false,
            "running": false,
            "host": MCP_HOST,
            "port": MCP_PORT,
            "path": MCP_PATH,
            "accessMode": MCP_ACCESS_MODE,
            "aiAvailable": false,
            "toolsCount": 0,
            "clientCount": 0,
            "pendingConfirmations": 0,
            "startedAt": Value::Null,
            "lastError": MCP_NO_WORKSPACE
        }));
    };

    let enabled = read_bool(session, &id, "mcp.enabled", true)?;
    let host = read_string(session, &id, "mcp.http.host")?.unwrap_or_else(|| MCP_HOST.to_owned());
    let port = read_number(session, &id, "mcp.port")?.unwrap_or(f64::from(MCP_PORT));
    let port = if port.is_finite() && (1.0..=65535.0).contains(&port) {
        port as u16
    } else {
        MCP_PORT
    };
    let access_mode =
        read_string(session, &id, "mcp.access_mode")?.unwrap_or_else(|| MCP_ACCESS_MODE.to_owned());
    let access_mode = if access_mode == "read-only" || access_mode == "read-write" {
        access_mode
    } else {
        MCP_ACCESS_MODE.to_owned()
    };

    let handle = session
        .handle(&id, DatabaseKind::Global)
        .map_err(|error| to_app_error(&error))?;
    let (client_count, pending) = handle
        .with(|conn| {
            let clients: i64 = conn
                .query_row(
                    "SELECT count(*) FROM mcp_client WHERE enabled = 1",
                    [],
                    |row| row.get(0),
                )
                .map_err(storage_internal)?;
            let pending: i64 = conn
                .query_row(
                    "SELECT count(*) FROM mcp_confirmation WHERE state = 'requested'",
                    [],
                    |row| row.get(0),
                )
                .map_err(storage_internal)?;
            Ok((clients, pending))
        })
        .map_err(|error| to_app_error(&error))?;

    Ok(json!({
        "enabled": enabled,
        // Electron forces both flags off while no runtime exists, so the
        // renderer never shows "HTTP enabled" for a server that is not there.
        "httpEnabled": false,
        "running": false,
        "host": host,
        "port": port,
        "path": MCP_PATH,
        "accessMode": access_mode,
        "aiAvailable": false,
        "toolsCount": 0,
        "clientCount": client_count,
        "pendingConfirmations": pending,
        "startedAt": Value::Null,
        "lastError": MCP_NOT_SERVED
    }))
}

fn setting_value(
    session: &WorkspaceSession,
    id: &crate::contracts::WorkspaceId,
    key: &str,
) -> Result<Option<Value>, AppError> {
    session
        .workspace_setting(id, key)
        .map(|entry| entry.map(|entry| entry.value))
        .map_err(|error| to_app_error(&error))
}

fn read_bool(
    session: &WorkspaceSession,
    id: &crate::contracts::WorkspaceId,
    key: &str,
    default: bool,
) -> Result<bool, AppError> {
    let Some(value) = setting_value(session, id, key)? else {
        return Ok(default);
    };
    if let Some(flag) = value.as_bool() {
        return Ok(flag);
    }
    match value.as_str() {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Ok(default),
    }
}

fn read_number(
    session: &WorkspaceSession,
    id: &crate::contracts::WorkspaceId,
    key: &str,
) -> Result<Option<f64>, AppError> {
    let Some(value) = setting_value(session, id, key)? else {
        return Ok(None);
    };
    if let Some(number) = value.as_f64() {
        return Ok(Some(number));
    }
    Ok(value.as_str().and_then(|text| text.parse::<f64>().ok()))
}

fn read_string(
    session: &WorkspaceSession,
    id: &crate::contracts::WorkspaceId,
    key: &str,
) -> Result<Option<String>, AppError> {
    let Some(value) = setting_value(session, id, key)? else {
        return Ok(None);
    };
    Ok(match value {
        Value::String(text) => Some(text),
        Value::Null => None,
        other => Some(other.to_string()),
    })
}

fn storage_internal(error: rusqlite::Error) -> StorageError {
    StorageError::new(StorageCode::Internal, error.to_string())
}
