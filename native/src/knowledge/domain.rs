//! Shared request plumbing for the knowledge domain.
//!
//! One [`Domain`] is resolved per request: it pins the workspace generation the
//! caller was served by, so a request that outlived a workspace switch is
//! refused instead of reading the new workspace's databases.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::contracts::context::{RequestContext, WorkspaceId};
use crate::contracts::error::{AppError, ErrorCode};
use crate::contracts::payload::Payload;
use crate::contracts::ports::{AppEvent, EventPort};
use crate::storage::clock::{format_timestamp, now_ms};
use crate::storage::session::to_app_error;
use crate::storage::{DatabaseKind, DbHandle, StorageCode, WorkspaceSession};

/// Per-project statistics budget, matching the dashboard's §5.11 budget.
pub const STATS_BUDGET_MS: u128 = 200;

/// The resolved request scope.
pub struct Domain<'a> {
    session: &'a WorkspaceSession,
    events: &'a dyn EventPort,
    workspace: WorkspaceId,
    root: PathBuf,
    pub(super) actor: &'static str,
}

impl<'a> Domain<'a> {
    pub fn attach(
        session: &'a WorkspaceSession,
        events: &'a dyn EventPort,
        ctx: &RequestContext,
    ) -> Result<Self, AppError> {
        let workspace = ctx.workspace().cloned().ok_or_else(no_workspace)?;
        session
            .ensure_generation(&workspace)
            .map_err(|error| to_app_error(&error))?;
        let root = session.root().ok_or_else(no_workspace)?;
        Ok(Self {
            session,
            events,
            workspace,
            actor: ctx.actor(),
            root,
        })
    }

    pub fn generation(&self) -> &WorkspaceId {
        &self.workspace
    }
    pub fn close_project(&self, pid: &str) -> Result<(), AppError> {
        self.session
            .close_project(&self.workspace, pid)
            .map_err(|e| to_app_error(&e))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn project_dir(&self, project_id: &str) -> PathBuf {
        crate::storage::workspace::project_dir(&self.root, project_id)
    }

    pub fn global(&self) -> Result<Arc<DbHandle>, AppError> {
        self.session
            .handle(&self.workspace, DatabaseKind::Global)
            .map_err(|error| to_app_error(&error))
    }

    /// An open project handle. A project the session has not opened yet is
    /// opened through A1 (preflight, snapshot, upgrade) — never fabricated.
    pub fn project_handle(&self, project_id: &str) -> Result<Arc<DbHandle>, AppError> {
        match self.session.project_handle(&self.workspace, project_id) {
            Ok(handle) => Ok(handle),
            Err(error) if error.code() == StorageCode::NotWorkspace => {
                self.session
                    .open_project(&self.workspace, project_id)
                    .map_err(|error| to_app_error(&error))?;
                self.session
                    .project_handle(&self.workspace, project_id)
                    .map_err(|error| to_app_error(&error))
            }
            Err(error) => Err(to_app_error(&error)),
        }
    }

    /// Every registered project, archived included, in global.db order.
    pub fn all_projects(&self) -> Result<Vec<ProjectMeta>, AppError> {
        let global = self.global()?;
        with_db(&global, |conn| {
            let mut statement = conn
                .prepare(
                    "SELECT id, name, summary, goals, focus_md, status, archived_at,
                            created_at, updated_at
                       FROM projects",
                )
                .map_err(sql_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok(ProjectMeta {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        summary: row.get(2)?,
                        goals: row.get(3)?,
                        focus_md: row.get(4)?,
                        archived: row.get::<_, String>(5)? == "archived",
                        archived_at: row.get(6)?,
                        created_at: row.get(7)?,
                        updated_at: row.get(8)?,
                    })
                })
                .map_err(sql_error)?;
            let mut projects = Vec::new();
            for row in rows {
                projects.push(row.map_err(sql_error)?);
            }
            Ok(projects)
        })
    }

    pub fn project(&self, project_id: &str) -> Result<ProjectMeta, AppError> {
        let global = self.global()?;
        let found = with_db(&global, |conn| {
            conn.query_row(
                "SELECT id, name, summary, goals, focus_md, status, archived_at,
                        created_at, updated_at
                   FROM projects WHERE id = ?",
                [project_id],
                |row| {
                    Ok(ProjectMeta {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        summary: row.get(2)?,
                        goals: row.get(3)?,
                        focus_md: row.get(4)?,
                        archived: row.get::<_, String>(5)? == "archived",
                        archived_at: row.get(6)?,
                        created_at: row.get(7)?,
                        updated_at: row.get(8)?,
                    })
                },
            )
            .optional()
            .map_err(sql_error)
        })?;
        found.ok_or_else(|| project_not_found(project_id))
    }

    /// Whether A1 already holds an open handle for this project. Reads a
    /// handle, never opens one: the dashboard summary must not turn a listing
    /// into a side effect.
    pub fn is_project_open(&self, project_id: &str) -> bool {
        self.session
            .project_handle(&self.workspace, project_id)
            .is_ok()
    }

    /// The §5.8 read-only guard: only the archived status blocks a write.
    pub fn require_writable(&self, project_id: &str) -> Result<ProjectMeta, AppError> {
        let project = self.project(project_id)?;
        if project.archived {
            return Err(archived(project_id));
        }
        Ok(project)
    }

    pub fn stats(
        &self,
        project: &ProjectMeta,
        handle: &DbHandle,
    ) -> Result<ProjectStats, AppError> {
        let started = Instant::now();
        let stats = with_db(handle, |conn| {
            let scope = task_terminal_scope(conn)?;
            let notes = count(
                conn,
                "SELECT count(*) FROM notes WHERE deleted_at IS NULL",
                &[],
            )?;
            let ideas_active = count(
                conn,
                "SELECT count(*) FROM ideas WHERE status IN ('Researching','Validating') AND deleted_at IS NULL",
                &[],
            )?;
            let experiments = count(
                conn,
                "SELECT count(*) FROM experiments WHERE deleted_at IS NULL",
                &[],
            )?;
            let papers = count(conn, "SELECT count(*) FROM project_papers", &[])?;
            let tasks_open = count(
                conn,
                &format!("SELECT count(*) FROM tasks WHERE deleted_at IS NULL{scope}"),
                &[],
            )?;
            let tasks_blocked = count(
                conn,
                &format!(
                    "SELECT count(*) FROM tasks WHERE blocked = 1 AND deleted_at IS NULL{scope}"
                ),
                &[],
            )?;
            let trashed = count(conn, "SELECT count(*) FROM v_trash", &[])?;
            let last_activity_at: Option<String> = conn
                .query_row("SELECT max(created_at) FROM activities", [], |row| {
                    row.get(0)
                })
                .optional()
                .map_err(sql_error)?
                .flatten();
            Ok(ProjectStats {
                notes,
                ideas_active,
                experiments,
                papers,
                tasks_open,
                tasks_blocked,
                trashed,
                dir_bytes: 0,
                last_activity_at,
                degraded: false,
            })
        })?;
        Ok(ProjectStats {
            dir_bytes: directory_bytes(&self.project_dir(&project.id)),
            ..stats
        })
        .map(|mut stats| {
            stats.degraded = started.elapsed().as_millis() > STATS_BUDGET_MS;
            stats
        })
    }

    /// One activity window plus the trash set the route decision needs.
    pub fn activity_window(
        &self,
        project: &ProjectMeta,
        handle: &DbHandle,
        query: &ActivityQuery,
    ) -> Result<ActivityWindow, AppError> {
        with_db(handle, |conn| {
            let mut where_parts: Vec<String> = Vec::new();
            let mut args: Vec<rusqlite::types::Value> = Vec::new();
            where_parts.push("created_at >= ?".to_owned());
            args.push(query.from.clone().into());
            where_parts.push("created_at <= ?".to_owned());
            args.push(query.to.clone().into());
            if !query.entity_types.is_empty() {
                where_parts.push(format!(
                    "entity_type IN ({})",
                    placeholders(query.entity_types.len())
                ));
                args.extend(query.entity_types.iter().cloned().map(Into::into));
            }
            if !query.event_types.is_empty() {
                where_parts.push(format!(
                    "event_type IN ({})",
                    placeholders(query.event_types.len())
                ));
                args.extend(query.event_types.iter().cloned().map(Into::into));
            }
            if !query.actors.is_empty() {
                where_parts.push(format!("actor IN ({})", placeholders(query.actors.len())));
                args.extend(query.actors.iter().cloned().map(Into::into));
            }
            let clause = where_parts.join(" AND ");

            let mut offset = 0usize;
            if let Some(cursor) = &query.cursor {
                if cursor.offset > 0 {
                    let mut probe_args = args.clone();
                    probe_args.push(((cursor.offset - 1) as i64).into());
                    let probe: Option<String> = conn
                        .query_row(
                            &format!(
                                "SELECT id FROM activities WHERE {clause}
                                  ORDER BY created_at DESC, id DESC LIMIT 1 OFFSET ?"
                            ),
                            rusqlite::params_from_iter(probe_args.iter()),
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(sql_error)?;
                    if probe.as_deref() == Some(cursor.last_id.as_str()) {
                        offset = cursor.offset;
                    }
                }
            }

            let mut page_args = args.clone();
            page_args.push(((query.limit + 1) as i64).into());
            page_args.push((offset as i64).into());
            let mut statement = conn
                .prepare(&format!(
                    "SELECT id, event_type, entity_type, entity_id, payload, actor, created_at
                       FROM activities WHERE {clause}
                      ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?"
                ))
                .map_err(sql_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(page_args.iter()), |row| {
                    Ok(ActivityRow {
                        id: row.get(0)?,
                        event_type: row.get(1)?,
                        entity_type: row.get(2)?,
                        entity_id: row.get(3)?,
                        payload: row.get(4)?,
                        actor: row.get(5)?,
                        created_at: row.get(6)?,
                    })
                })
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?;

            let trashed = trashed_set(conn)?;
            let archived = project.archived;
            let mut items = Vec::with_capacity(rows.len());
            for row in rows {
                items.push(activity_item(project, row, archived, &trashed));
            }
            Ok(ActivityWindow {
                has_more: items.len() > query.limit,
                items,
                offset,
            })
        })
    }

    pub fn emit(&self, event_type: &str, payload: Map<String, Value>) -> Result<(), AppError> {
        let event = AppEvent::new(event_type, payload)?;
        self.events.emit(&event);
        Ok(())
    }
}

fn no_workspace() -> AppError {
    AppError::new(ErrorCode::NotWorkspace, "尚未打开工作区")
}

pub fn project_not_found(project_id: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, format!("项目不存在：{project_id}"))
        .detail("projectId", project_id)
}

pub fn archived(project_id: &str) -> AppError {
    AppError::new(ErrorCode::ArchivedReadOnly, "项目已归档，只读").detail("projectId", project_id)
}

pub fn sql_error(error: rusqlite::Error) -> AppError {
    AppError::new(ErrorCode::Internal, format!("sqlite: {error}"))
}

/// Runs `f` under the database lock and flattens the two error types.
pub fn with_db<T>(
    handle: &DbHandle,
    f: impl FnOnce(&Connection) -> Result<T, AppError>,
) -> Result<T, AppError> {
    match handle.with(|conn| Ok(f(conn))) {
        Ok(inner) => inner,
        Err(error) => Err(to_app_error(&error)),
    }
}

fn placeholders(count: usize) -> String {
    std::iter::repeat("?")
        .take(count)
        .collect::<Vec<_>>()
        .join(",")
}

fn count(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<i64, AppError> {
    conn.query_row(sql, args, |row| row.get(0))
        .map_err(sql_error)
}

/// `PRAGMA table_info` once per call; the table name is never user input.
fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>, AppError> {
    let mut statement = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sql_error)?;
    let mut columns = HashSet::new();
    for row in rows {
        columns.insert(row.map_err(sql_error)?);
    }
    Ok(columns)
}

/// Excludes done/archived tasks when this schema has the columns, exactly like
/// `taskTerminalScope` in the project service.
pub fn task_terminal_scope(conn: &Connection) -> Result<String, AppError> {
    let columns = table_columns(conn, "tasks")?;
    let mut scope = String::new();
    if columns.contains("completed_at") {
        scope.push_str(" AND completed_at IS NULL");
    }
    if columns.contains("archived_at") {
        scope.push_str(" AND archived_at IS NULL");
    }
    if table_columns(conn, "task_columns")?.contains("is_done") {
        scope.push_str(
            " AND NOT EXISTS (SELECT 1 FROM task_columns WHERE name = tasks.\"column\" AND is_done = 1)",
        );
    }
    Ok(scope)
}

fn trashed_set(conn: &Connection) -> Result<HashSet<(String, String)>, AppError> {
    let mut statement = conn
        .prepare("SELECT entity_type, id FROM v_trash")
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_error)?;
    let mut set = HashSet::new();
    for row in rows {
        set.insert(row.map_err(sql_error)?);
    }
    Ok(set)
}

/// Sums the regular files under a directory; a missing tree counts as zero.
pub fn directory_bytes(directory: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => total += directory_bytes(&path),
            Ok(kind) if kind.is_file() => {
                total += entry.metadata().map(|meta| meta.len()).unwrap_or(0)
            }
            _ => {}
        }
    }
    total
}

pub fn now_stamp() -> String {
    format_timestamp(now_ms())
}

/* ------------------------------------------------------------------ args */

/// One request payload, read through presence-aware accessors.
pub struct Args<'a> {
    map: Option<&'a Map<String, Value>>,
}

impl<'a> Args<'a> {
    pub fn new(payload: &'a Payload) -> Result<Self, AppError> {
        match payload {
            Payload::Absent => Ok(Self { map: None }),
            Payload::Null => Err(invalid_payload()),
            Payload::Value(Value::Object(map)) => Ok(Self { map: Some(map) }),
            Payload::Value(_) => Err(invalid_payload()),
        }
    }

    pub fn object(value: &'a Value, field: &str) -> Result<Self, AppError> {
        let map = value
            .as_object()
            .ok_or_else(|| field_error(field, "expected an object"))?;
        Ok(Self { map: Some(map) })
    }
    pub fn nested(&self, field: &str) -> Result<Self, AppError> {
        Self::object(
            self.get(field)
                .ok_or_else(|| field_error(field, "missing object"))?,
            field,
        )
    }
    pub fn array(&self, field: &str) -> Result<&'a Vec<Value>, AppError> {
        self.get(field)
            .and_then(Value::as_array)
            .ok_or_else(|| field_error(field, "expected an array"))
    }

    pub fn get(&self, field: &str) -> Option<&'a Value> {
        self.map.and_then(|map| map.get(field))
    }

    pub fn required_str(&self, field: &str) -> Result<String, AppError> {
        match self.get(field) {
            Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.trim().to_owned()),
            Some(Value::String(_)) | None => {
                Err(field_error(field, &format!("{field} is required")))
            }
            Some(_) => Err(field_error(field, &format!("{field} must be a string"))),
        }
    }

    pub fn opt_str(&self, field: &str) -> Result<Option<String>, AppError> {
        match self.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(field_error(field, &format!("{field} must be a string"))),
        }
    }

    pub fn opt_i64(&self, field: &str) -> Result<Option<i64>, AppError> {
        match self.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(number)) => number
                .as_i64()
                .map(Some)
                .ok_or_else(|| field_error(field, &format!("{field} must be an integer"))),
            Some(_) => Err(field_error(field, &format!("{field} must be an integer"))),
        }
    }

    pub fn opt_bool(&self, field: &str) -> Result<Option<bool>, AppError> {
        match self.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(field_error(field, &format!("{field} must be a boolean"))),
        }
    }

    pub fn opt_strings(&self, field: &str) -> Result<Vec<String>, AppError> {
        match self.get(field) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::String(text) => out.push(text.clone()),
                        _ => {
                            return Err(field_error(
                                field,
                                &format!("{field} must be an array of strings"),
                            ))
                        }
                    }
                }
                Ok(out)
            }
            Some(_) => Err(field_error(
                field,
                &format!("{field} must be an array of strings"),
            )),
        }
    }
}

fn invalid_payload() -> AppError {
    AppError::new(
        ErrorCode::InvalidArgument,
        "Command payload must be an object",
    )
    .detail("field", "payload")
}

pub fn field_error(field: &str, message: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message.to_owned()).detail("field", field)
}

/* ------------------------------------------------------------------ DTOs */

#[derive(Clone, Debug)]
pub struct ProjectMeta {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub goals: String,
    pub focus_md: String,
    pub archived: bool,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl ProjectMeta {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "summary": self.summary,
            "goals": self.goals,
            "focusMd": self.focus_md,
            "status": if self.archived { "archived" } else { "active" },
            "archivedAt": self.archived_at,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProjectStats {
    pub notes: i64,
    pub ideas_active: i64,
    pub experiments: i64,
    pub papers: i64,
    pub tasks_open: i64,
    pub tasks_blocked: i64,
    pub trashed: i64,
    pub dir_bytes: u64,
    pub last_activity_at: Option<String>,
    /// The read finished outside the per-project budget.
    pub degraded: bool,
}

impl ProjectStats {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "notes": self.notes,
            "ideasActive": self.ideas_active,
            "experiments": self.experiments,
            "papers": self.papers,
            "tasksOpen": self.tasks_open,
            "tasksBlocked": self.tasks_blocked,
            "trashed": self.trashed,
            "dirBytes": self.dir_bytes,
            "lastActivityAt": self.last_activity_at,
        })
    }
}

pub struct ActivityQuery {
    pub from: String,
    pub to: String,
    pub entity_types: Vec<String>,
    pub event_types: Vec<String>,
    pub actors: Vec<String>,
    pub cursor: Option<ActivityCursor>,
    pub limit: usize,
}

#[derive(Clone, Debug)]
pub struct ActivityCursor {
    pub offset: usize,
    pub last_id: String,
}

pub struct ActivityRow {
    pub id: String,
    pub event_type: String,
    pub entity_type: String,
    pub entity_id: String,
    pub payload: String,
    pub actor: String,
    pub created_at: String,
}

pub struct ActivityItem {
    pub id: String,
    pub created_at: String,
    pub value: Value,
}

pub struct ActivityWindow {
    pub items: Vec<ActivityItem>,
    pub offset: usize,
    pub has_more: bool,
}

fn activity_item(
    project: &ProjectMeta,
    row: ActivityRow,
    archived: bool,
    trashed: &HashSet<(String, String)>,
) -> ActivityItem {
    let summary = serde_json::from_str::<Value>(&row.payload)
        .ok()
        .and_then(|payload| {
            payload
                .get("summary")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let gone = archived
        || trashed.contains(&(row.entity_type.clone(), row.entity_id.clone()))
        || trashed.contains(&(row.entity_type.clone(), row.id.clone()));
    let route = if gone {
        json!({
            "kind": "trash",
            "projectId": project.id,
            "entityId": row.entity_id,
            "params": { "entity_type": row.entity_type },
        })
    } else {
        json!({
            "kind": route_kind(&row.entity_type),
            "projectId": project.id,
            "entityId": row.entity_id,
        })
    };
    ActivityItem {
        id: row.id.clone(),
        created_at: row.created_at.clone(),
        value: json!({
            "id": row.id,
            "eventType": row.event_type,
            "entityType": row.entity_type,
            "entityId": row.entity_id,
            "summary": summary,
            "actor": row.actor,
            "createdAt": row.created_at,
            "entityGone": gone,
            "route": route,
        }),
    }
}

fn route_kind(entity_type: &str) -> &'static str {
    match entity_type {
        "note" => "note",
        "idea" => "idea",
        "experiment" => "experiment",
        "run" => "run",
        "task" => "task",
        "paper" => "paper",
        "weekly_report" => "weekly_report",
        _ => "project",
    }
}
