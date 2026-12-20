//! Shared access for workspace-bound services. Never create a file on read.
use crate::{
    contracts::{AppError, ErrorCode, WorkspaceId},
    storage::{session::to_app_error, DatabaseKind, DbHandle, WorkspaceSession},
};
use rusqlite::{Connection, Params, Row};
use serde_json::{Map, Value};
use std::sync::Arc;
pub type Result<T = Value> = std::result::Result<T, AppError>;
pub fn invalid(m: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, m)
}
pub fn missing(m: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::NotFound, m)
}
pub fn conflict(m: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::Conflict, m)
}
pub fn internal(m: impl ToString) -> AppError {
    AppError::new(ErrorCode::Internal, m.to_string())
}
pub fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or_else(|| invalid(format!("{key} is required")))
}
pub fn current(session: &WorkspaceSession) -> Result<WorkspaceId> {
    session
        .current()
        .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "Open a workspace first"))
}
pub fn global(session: &WorkspaceSession) -> Result<Arc<DbHandle>> {
    session
        .handle(&current(session)?, DatabaseKind::Global)
        .map_err(|e| to_app_error(&e))
}
pub fn project(session: &WorkspaceSession, id: &str, write: bool) -> Result<Arc<DbHandle>> {
    let generation = current(session)?;
    if write {
        let status = with(&global(session)?, |c| {
            c.query_row("SELECT status FROM projects WHERE id=?1", [id], |r| {
                r.get::<_, String>(0)
            })
        })?;
        if status == "archived" {
            return Err(AppError::new(
                ErrorCode::ArchivedReadOnly,
                "Project is archived",
            ));
        }
    }
    session
        .open_project(&generation, id)
        .map_err(|e| to_app_error(&e))?;
    session
        .project_handle(&generation, id)
        .map_err(|e| to_app_error(&e))
}
pub fn with<T>(
    db: &Arc<DbHandle>,
    f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> Result<T> {
    db.with(|c| Ok(f(c)))
        .map_err(|e| to_app_error(&e))?
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => missing("Record not found"),
            e if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) => {
                conflict("The record conflicts with existing data")
            }
            _ => internal(e),
        })
}
pub fn rows<P: Params>(
    db: &Arc<DbHandle>,
    sql: &str,
    params: P,
    map: fn(&Row<'_>) -> rusqlite::Result<Value>,
) -> Result<Vec<Value>> {
    with(db, |c| {
        let mut q = c.prepare(sql)?;
        let it = q.query_map(params, map)?;
        it.collect()
    })
}
pub fn parse(raw: Option<String>) -> Value {
    raw.as_deref()
        .and_then(|v| serde_json::from_str(v).ok())
        .unwrap_or(Value::Null)
}
pub fn event(events: &dyn crate::contracts::EventPort, kind: &str, data: Value) {
    if let Ok(event) =
        crate::contracts::AppEvent::new(kind, data.as_object().cloned().unwrap_or_else(Map::new))
    {
        events.emit(&event)
    }
}
pub fn id() -> String {
    uuid::Uuid::now_v7().to_string()
}
