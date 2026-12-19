//! `project.*`: project cards, per-project statistics, activity pages and the
//! global dashboard read model.
//!
//! Everything here is read-only except the implicit A1 project open that a
//! statistics read needs; no navigation writes an Activity row.

use std::collections::HashSet;

use rusqlite::{params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::contracts::error::AppError;
use crate::storage::clock::{format_timestamp, now_ms, parse_timestamp};

use super::domain::{
    field_error, now_stamp, with_db, ActivityCursor, ActivityItem, ActivityQuery, Args, Domain,
    ProjectMeta, ProjectStats, STATS_BUDGET_MS,
};
use super::ids::base64url_decode;

const ACTIVITY_DEFAULT_LIMIT: usize = 50;
const ACTIVITY_MAX_LIMIT: usize = 200;
const ACTIVITY_DEFAULT_DAYS_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const DASHBOARD_ACTIVITY_DEFAULT: usize = 20;
const DASHBOARD_ACTIVITY_MAX: usize = 100;
const DASHBOARD_ACTIVITY_PER_PROJECT: usize = 50;
const DASHBOARD_MAX_PROJECTS: usize = 100;

/// Open tasks, verbatim from the dashboard's `OPEN_TASKS_CONDITION`.
const OPEN_TASKS: &str = "t.deleted_at IS NULL AND t.archived_at IS NULL \
     AND t.completed_at IS NULL AND NOT EXISTS \
     (SELECT 1 FROM task_columns c WHERE c.name=t.\"column\" AND c.is_done=1)";

/* -------------------------------------------------------------- project.list */

pub fn list(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let include_archived = args.opt_bool("includeArchived")?.unwrap_or(false);
    let needle = args
        .opt_str("query")?
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let mut projects = domain.all_projects()?;
    projects.retain(|project| include_archived || !project.archived);
    if !needle.is_empty() {
        projects.retain(|project| {
            project.name.to_lowercase().contains(&needle)
                || project.summary.to_lowercase().contains(&needle)
        });
    }
    // Archived projects sort last, then newest first, then id descending.
    projects.sort_by(|left, right| {
        left.archived
            .cmp(&right.archived)
            .then_with(|| right.created_at.cmp(&left.created_at))
            .then_with(|| right.id.cmp(&left.id))
    });
    let start = args.opt_i64("offset")?.unwrap_or(0).max(0) as usize;
    let page: Vec<_> = match args.opt_i64("limit")? {
        Some(limit) if limit > 0 => {
            let limit = limit as usize;
            projects.into_iter().skip(start).take(limit).collect()
        }
        _ => projects.into_iter().skip(start).collect(),
    };
    Ok(Value::Array(
        page.into_iter().map(|project| project.to_json()).collect(),
    ))
}

/* --------------------------------------------------------------- project.get */

pub fn get(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let id = args.required_str("id")?;
    Ok(domain.project(&id)?.to_json())
}

/* ---------------------------------------------------------- project.activity */

pub fn activity(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let project_id = args.required_str("projectId")?;
    let project = domain.project(&project_id)?;
    let handle = domain.project_handle(&project_id)?;
    let filter = match args.get("filter") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return Err(field_error("filter", "filter must be an object")),
    };

    let to = match filter.and_then(|map| map.get("to")) {
        None | Some(Value::Null) => now_stamp(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(field_error("to", "to must be a string")),
    };
    let default_from = parse_timestamp(&to)
        .map(|ms| format_timestamp(ms - ACTIVITY_DEFAULT_DAYS_MS))
        .unwrap_or_else(|| format_timestamp(0));
    let from = match filter.and_then(|map| map.get("from")) {
        None | Some(Value::Null) => default_from,
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(field_error("from", "from must be a string")),
    };

    let strings = |field: &str| -> Result<Vec<String>, AppError> {
        match filter.and_then(|map| map.get(field)) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| match item {
                    Value::String(text) => Ok(text.clone()),
                    _ => Err(field_error(
                        field,
                        &format!("{field} must be an array of strings"),
                    )),
                })
                .collect(),
            Some(_) => Err(field_error(
                field,
                &format!("{field} must be an array of strings"),
            )),
        }
    };
    let entity_types = strings("entityTypes")?;
    let event_types = strings("eventTypes")?;
    let actors = strings("actors")?;

    let cursor = match filter.and_then(|map| map.get("cursor")) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => parse_activity_cursor(text)?,
        Some(_) => return Err(field_error("cursor", "cursor must be a string")),
    };
    let limit = match filter.and_then(|map| map.get("limit")) {
        None | Some(Value::Null) => ACTIVITY_DEFAULT_LIMIT,
        Some(Value::Number(number)) => {
            let value = number
                .as_i64()
                .ok_or_else(|| field_error("limit", "limit must be an integer"))?;
            if value <= 0 {
                ACTIVITY_DEFAULT_LIMIT
            } else {
                (value as usize).min(ACTIVITY_MAX_LIMIT)
            }
        }
        Some(_) => return Err(field_error("limit", "limit must be an integer")),
    };

    let query = ActivityQuery {
        from,
        to,
        entity_types,
        event_types,
        actors,
        cursor,
        limit,
    };
    let window = domain.activity_window(&project, &handle, &query)?;
    let page: Vec<Value> = window
        .items
        .iter()
        .take(limit)
        .map(|item| item.value.clone())
        .collect();
    let next_cursor = if window.has_more {
        page.last().and_then(|last| {
            let id = last.get("id")?.as_str()?;
            Some(encode_activity_cursor(window.offset + page.len(), id))
        })
    } else {
        None
    };
    Ok(json!({ "items": page, "nextCursor": next_cursor }))
}

fn encode_activity_cursor(offset: usize, last_id: &str) -> String {
    super::ids::base64url_encode(
        &serde_json::to_vec(&json!({ "o": offset, "i": last_id })).unwrap_or_default(),
    )
}

fn parse_activity_cursor(raw: &str) -> Result<Option<ActivityCursor>, AppError> {
    let invalid = || field_error("cursor", "Invalid activity cursor");
    let bytes = base64url_decode(raw).ok_or_else(invalid)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let offset = value.get("o").and_then(Value::as_u64).ok_or_else(invalid)? as usize;
    let last_id = value
        .get("i")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?
        .to_owned();
    if !crate::storage::workspace::is_valid_id(&last_id) || offset == 0 {
        return Err(invalid());
    }
    Ok(Some(ActivityCursor { offset, last_id }))
}

/* --------------------------------------------------------- project.dashboard */

pub fn dashboard(domain: &Domain, _args: &Args) -> Result<Value, AppError> {
    // `project.list({includeArchived:true})` order, which is also what the
    // renderer renders: archived last, then newest, then id descending.
    let mut projects = domain.all_projects()?;
    projects.sort_by(|left, right| {
        left.archived
            .cmp(&right.archived)
            .then_with(|| right.created_at.cmp(&left.created_at))
            .then_with(|| right.id.cmp(&left.id))
    });
    let mut cards = Vec::with_capacity(projects.len());
    let mut degraded = Vec::new();
    let mut totals = Totals::default();

    for project in &projects {
        let (card, healthy) = card(domain, project);
        if !healthy {
            degraded.push(project.id.clone());
        }
        totals.add(project, &card);
        cards.push(card);
    }
    degraded.sort();

    let activity = merge_activity(domain, &projects, DASHBOARD_ACTIVITY_DEFAULT)?;
    let current = current_project_id(domain, &projects)?;
    let workspace = workspace_summary(domain, &projects);

    Ok(json!({
        "projects": cards,
        "currentProjectId": current,
        "workspace": workspace,
        "activity": activity,
        "totals": totals.to_json(),
        "degradedProjects": degraded,
        "generatedAt": now_stamp(),
    }))
}

fn card(domain: &Domain, project: &ProjectMeta) -> (Value, bool) {
    let started = std::time::Instant::now();
    let handle = match domain.project_handle(&project.id) {
        Ok(handle) => handle,
        Err(_) => return (degraded_card(project), false),
    };
    let stats = match domain.stats(project, &handle) {
        Ok(stats) => stats,
        Err(_) => return (degraded_card(project), false),
    };
    if started.elapsed().as_millis() > STATS_BUDGET_MS {
        return (degraded_card(project), false);
    }
    let mut card = Map::new();
    card.insert("project".into(), project.to_json());
    card.insert("stats".into(), stats.to_json());
    card.insert("lastActivityAt".into(), json!(stats.last_activity_at));
    card.insert("archived".into(), json!(project.archived));
    card.insert("degraded".into(), json!(false));

    if !project.archived {
        // A failed shortcut query must not erase valid statistics.
        if let Ok(resume) = read_resume(&handle) {
            card.insert("resume".into(), resume);
        }
    }
    (Value::Object(card), true)
}

fn degraded_card(project: &ProjectMeta) -> Value {
    json!({
        "project": project.to_json(),
        "stats": ProjectStats::empty().to_json(),
        "lastActivityAt": null,
        "archived": project.archived,
        "degraded": true,
    })
}

fn read_resume(handle: &crate::storage::DbHandle) -> Result<Value, AppError> {
    with_db(handle, |conn| Ok(resume_value(conn)))
}

fn resume_value(conn: &Connection) -> Value {
    let today = today_stamp();
    let end = day_after(&today, 7);
    let notes = rows_of(
        conn,
        "SELECT id, title, updated_at AS updatedAt FROM notes
          WHERE deleted_at IS NULL AND file_state = 'ok'
          ORDER BY updated_at DESC, id LIMIT 2",
    );
    let ideas = rows_of(
        conn,
        "SELECT id, title, updated_at AS updatedAt FROM ideas
          WHERE deleted_at IS NULL AND status IN ('New', 'Researching', 'Validating')
          ORDER BY updated_at DESC, id LIMIT 2",
    );
    let runs = rows_of(
        conn,
        "SELECT r.id, r.title, r.updated_at AS updatedAt, e.id AS experimentId,
                e.title AS experimentTitle
           FROM runs r JOIN experiments e ON e.id = r.experiment_id
          WHERE r.deleted_at IS NULL AND e.deleted_at IS NULL AND r.status = 'finished'
            AND NOT EXISTS (SELECT 1 FROM snapshots s
                             WHERE s.target_type = 'run' AND s.target_id = r.id)
          ORDER BY r.updated_at DESC, r.id LIMIT 2",
    );
    let tasks = rows_of_args(
        conn,
        &format!(
            "SELECT * FROM (SELECT t.id, t.title, t.deadline FROM tasks t
                              WHERE {OPEN_TASKS} AND t.deadline <> '' AND t.deadline < ?
                              ORDER BY t.deadline DESC, t.id LIMIT 1)
             UNION ALL
             SELECT * FROM (SELECT t.id, t.title, t.deadline FROM tasks t
                              WHERE {OPEN_TASKS} AND t.deadline BETWEEN ? AND ?
                              ORDER BY t.deadline, t.id LIMIT 2)"
        ),
        &[today.clone().into(), today.into(), end.into()],
    );
    json!({ "notes": notes, "ideas": ideas, "runs": runs, "tasks": tasks })
}

fn rows_of(conn: &Connection, sql: &str) -> Vec<Value> {
    rows_of_args(conn, sql, &[])
}

fn rows_of_args(conn: &Connection, sql: &str, args: &[rusqlite::types::Value]) -> Vec<Value> {
    let Ok(mut statement) = conn.prepare(sql) else {
        return Vec::new();
    };
    let names: Vec<String> = statement
        .column_names()
        .iter()
        .map(|n| n.to_string())
        .collect();
    let Ok(rows) = statement.query_map(params_from_iter(args.iter()), |row| {
        let mut map = Map::new();
        for (index, name) in names.iter().enumerate() {
            let value: rusqlite::types::Value = row.get(index)?;
            map.insert(name.clone(), sql_value(value));
        }
        Ok(Value::Object(map))
    }) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

fn sql_value(value: rusqlite::types::Value) -> Value {
    use rusqlite::types::Value as Sql;
    match value {
        Sql::Null => Value::Null,
        Sql::Integer(number) => json!(number),
        Sql::Real(number) => json!(number),
        Sql::Text(text) => Value::String(text),
        Sql::Blob(bytes) => Value::Array(bytes.into_iter().map(|byte| json!(byte)).collect()),
    }
}

fn merge_activity(
    domain: &Domain,
    projects: &[ProjectMeta],
    limit: usize,
) -> Result<Vec<Value>, AppError> {
    let mut candidates = projects.to_vec();
    candidates.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.id.cmp(&left.id))
    });
    candidates.truncate(DASHBOARD_MAX_PROJECTS);

    let to = now_stamp();
    let mut seen: HashSet<String> = HashSet::new();
    let mut all: Vec<ActivityItem> = Vec::new();
    for project in &candidates {
        let Ok(handle) = domain.project_handle(&project.id) else {
            continue;
        };
        let query = ActivityQuery {
            from: format_timestamp(0),
            to: to.clone(),
            entity_types: Vec::new(),
            event_types: Vec::new(),
            actors: Vec::new(),
            cursor: None,
            limit: DASHBOARD_ACTIVITY_PER_PROJECT,
        };
        let Ok(window) = domain.activity_window(project, &handle, &query) else {
            continue;
        };
        for item in window.items {
            if seen.insert(item.id.clone()) {
                all.push(item);
            }
        }
    }
    all.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.id.cmp(&left.id))
    });
    all.truncate(limit.min(DASHBOARD_ACTIVITY_MAX));
    Ok(all.into_iter().map(|item| item.value).collect())
}

fn current_project_id(
    domain: &Domain,
    projects: &[ProjectMeta],
) -> Result<Option<String>, AppError> {
    let global = domain.global()?;
    let stored = with_db(&global, |conn| {
        conn.query_row(
            "SELECT value FROM settings WHERE key = 'app.last_project_id'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(super::domain::sql_error)
    })?;
    let Some(id) = stored else {
        return Ok(None);
    };
    Ok(projects
        .iter()
        .any(|project| project.id == id)
        .then_some(id))
}

fn workspace_summary(domain: &Domain, projects: &[ProjectMeta]) -> Value {
    let archived = projects.iter().filter(|project| project.archived).count();
    // A cached handle means the session has this project open; asking for it
    // without opening one is a read-only probe.
    let open = projects
        .iter()
        .filter(|project| domain.is_project_open(&project.id))
        .count();
    json!({
        "root": domain.root().to_string_lossy().to_string(),
        "projectCount": projects.len(),
        "archivedCount": archived,
        "openProjects": open,
        // A1 ships rusqlite without sqlite-vec; reporting support would lie.
        "vectorAvailable": false,
    })
}

#[derive(Default)]
struct Totals {
    active: i64,
    archived: i64,
    notes: i64,
    papers: i64,
    open_tasks: i64,
}

impl Totals {
    fn add(&mut self, project: &ProjectMeta, card: &Value) {
        if project.archived {
            self.archived += 1;
        } else {
            self.active += 1;
        }
        let stats = card.get("stats").cloned().unwrap_or(Value::Null);
        self.notes += stats.get("notes").and_then(Value::as_i64).unwrap_or(0);
        self.papers += stats.get("papers").and_then(Value::as_i64).unwrap_or(0);
        self.open_tasks += stats.get("tasksOpen").and_then(Value::as_i64).unwrap_or(0);
    }

    fn to_json(&self) -> Value {
        json!({
            "active": self.active,
            "archived": self.archived,
            "notes": self.notes,
            "papers": self.papers,
            "openTasks": self.open_tasks,
        })
    }
}

/* --------------------------------------------------- project.dashboardTasks */

#[derive(Clone, Copy, PartialEq)]
enum Group {
    All,
    Overdue,
    Today,
    Upcoming,
    Future,
    Undated,
}

impl Group {
    fn parse(raw: Option<&str>) -> Result<Self, AppError> {
        match raw.unwrap_or("all") {
            "all" => Ok(Self::All),
            "overdue" => Ok(Self::Overdue),
            "today" => Ok(Self::Today),
            "upcoming" => Ok(Self::Upcoming),
            "future" => Ok(Self::Future),
            "undated" => Ok(Self::Undated),
            other => Err(field_error(
                "group",
                &format!("unknown task group {other:?}"),
            )),
        }
    }

    fn sql(self) -> &'static str {
        match self {
            Self::All => "1=1",
            Self::Overdue => "NULLIF(t.deadline,'') < ?",
            Self::Today => "t.deadline=?",
            Self::Upcoming => "t.deadline > ? AND t.deadline <= ?",
            Self::Future => "t.deadline > ?",
            Self::Undated => "NULLIF(t.deadline,'') IS NULL",
        }
    }
}

struct TaskCursor {
    as_of: String,
    flag: i64,
    deadline: String,
    project_id: String,
    id: String,
    filter: String,
}

pub fn dashboard_tasks(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let group = Group::parse(args.opt_str("group")?.as_deref())?;
    let blocked = args.opt_bool("blocked")?;
    let include_archived = args.opt_bool("includeArchived")?.unwrap_or(false);
    let project_ids = args.opt_strings("projectIds")?;
    let limit = match args.opt_i64("limit")? {
        None => 50,
        Some(value) => value.clamp(1, 200) as usize,
    };

    let filter_key = {
        let mut ids: Vec<String> = project_ids.clone();
        ids.sort();
        ids.dedup();
        serde_json::to_string(&json!([group_slug(group), blocked, ids, include_archived]))
            .unwrap_or_default()
    };
    let cursor = match args.opt_str("cursor")? {
        None => None,
        Some(raw) if raw.is_empty() => None,
        Some(raw) => Some(parse_task_cursor(&raw, &filter_key)?),
    };
    let as_of = cursor
        .as_ref()
        .map(|cursor| cursor.as_of.clone())
        .unwrap_or_else(today_stamp);
    let end = day_after(&as_of, 7);

    let mut projects: Vec<ProjectMeta> = domain.all_projects()?;
    projects.retain(|project| include_archived || !project.archived);
    if !project_ids.is_empty() {
        projects.retain(|project| project_ids.iter().any(|id| id == &project.id));
    }

    let mut counts = Counts::default();
    let mut total = 0i64;
    let mut items: Vec<Value> = Vec::new();
    let mut unavailable: Vec<Value> = Vec::new();

    let mut group_args: Vec<rusqlite::types::Value> = Vec::new();
    match group {
        Group::Overdue | Group::Today => group_args.push(as_of.clone().into()),
        Group::Upcoming => {
            group_args.push(as_of.clone().into());
            group_args.push(end.clone().into());
        }
        Group::Future => group_args.push(end.clone().into()),
        Group::All | Group::Undated => {}
    }

    for project in &projects {
        let handle = match domain.project_handle(&project.id) {
            Ok(handle) => handle,
            Err(_) => {
                unavailable.push(json!({ "id": project.id, "name": project.name }));
                continue;
            }
        };
        let read = with_db(&handle, |conn| {
            let numbers = conn
                .query_row(
                    &format!(
                        "SELECT count(*) AS n,
                                coalesce(sum(NULLIF(t.deadline,'') < ?),0) overdue,
                                coalesce(sum(t.deadline=?),0) today,
                                coalesce(sum(t.deadline > ? AND t.deadline <= ?),0) upcoming,
                                coalesce(sum(t.deadline > ?),0) future,
                                coalesce(sum(NULLIF(t.deadline,'') IS NULL),0) undated,
                                coalesce(sum(t.blocked=1),0) blocked
                           FROM tasks t WHERE {OPEN_TASKS}"
                    ),
                    rusqlite::params![as_of, as_of, as_of, end, end],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            [
                                row.get::<_, i64>(1)?,
                                row.get::<_, i64>(2)?,
                                row.get::<_, i64>(3)?,
                                row.get::<_, i64>(4)?,
                                row.get::<_, i64>(5)?,
                                row.get::<_, i64>(6)?,
                            ],
                        ))
                    },
                )
                .map_err(super::domain::sql_error)?;
            Ok(numbers)
        })?;
        counts.all += read.0;
        counts.overdue += read.1[0];
        counts.today += read.1[1];
        counts.upcoming += read.1[2];
        counts.future += read.1[3];
        counts.undated += read.1[4];
        counts.blocked += read.1[5];

        let mut scope = format!("{OPEN_TASKS} AND {}", group.sql());
        let mut args_for_scope = group_args.clone();
        if let Some(blocked) = blocked {
            scope.push_str(" AND t.blocked = ?");
            args_for_scope.push(if blocked { 1i64 } else { 0i64 }.into());
        }

        let filtered = with_db(&handle, |conn| {
            let count: i64 = conn
                .query_row(
                    &format!("SELECT count(*) FROM tasks t WHERE {scope}"),
                    params_from_iter(args_for_scope.iter()),
                    |row| row.get(0),
                )
                .map_err(super::domain::sql_error)?;
            let cursor_where = if cursor.is_some() {
                " AND (NULLIF(t.deadline,'') IS NULL,coalesce(t.deadline,''),?,t.id) > (?,?,?,?)"
            } else {
                ""
            };
            let mut rows_args = args_for_scope.clone();
            if let Some(cursor) = &cursor {
                rows_args.push(project.id.clone().into());
                rows_args.push(cursor.flag.into());
                rows_args.push(cursor.deadline.clone().into());
                rows_args.push(cursor.project_id.clone().into());
                rows_args.push(cursor.id.clone().into());
            }
            rows_args.push(((limit + 1) as i64).into());
            let mut statement = conn
                .prepare(&format!(
                    "SELECT id,title,NULLIF(deadline,'') deadline,blocked FROM tasks t
                      WHERE {scope}{cursor_where}
                      ORDER BY NULLIF(t.deadline,'') IS NULL,coalesce(t.deadline,''),t.id
                      LIMIT ?"
                ))
                .map_err(super::domain::sql_error)?;
            let rows = statement
                .query_map(params_from_iter(rows_args.iter()), |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })
                .map_err(super::domain::sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(super::domain::sql_error)?;
            Ok((count, rows))
        })?;
        total += filtered.0;
        for (id, title, deadline, blocked) in filtered.1 {
            items.push(json!({
                "id": id,
                "projectId": project.id,
                "projectName": project.name,
                "title": title,
                "deadline": deadline,
                "blocked": blocked == 1,
                "archivedProject": project.archived,
            }));
        }
    }

    items.sort_by(|left, right| {
        let deadline = |value: &Value| {
            value
                .get("deadline")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let left_deadline = deadline(left);
        let right_deadline = deadline(right);
        left_deadline
            .is_none()
            .cmp(&right_deadline.is_none())
            .then_with(|| {
                left_deadline
                    .unwrap_or_default()
                    .cmp(&right_deadline.unwrap_or_default())
            })
            .then_with(|| str_of(left, "projectId").cmp(&str_of(right, "projectId")))
            .then_with(|| str_of(left, "id").cmp(&str_of(right, "id")))
    });

    let next_cursor = if items.len() > limit {
        items
            .get(limit - 1)
            .map(|last| encode_task_cursor(&as_of, last, &filter_key))
    } else {
        None
    };
    let page: Vec<Value> = items.into_iter().take(limit).collect();

    Ok(json!({
        "items": page,
        "counts": counts.to_json(),
        "total": total,
        "nextCursor": next_cursor,
        "asOf": as_of,
        "unavailableProjects": unavailable,
    }))
}

fn str_of(value: &Value, field: &str) -> String {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn group_slug(group: Group) -> &'static str {
    match group {
        Group::All => "all",
        Group::Overdue => "overdue",
        Group::Today => "today",
        Group::Upcoming => "upcoming",
        Group::Future => "future",
        Group::Undated => "undated",
    }
}

fn encode_task_cursor(as_of: &str, last: &Value, filter: &str) -> String {
    let deadline = last.get("deadline").and_then(Value::as_str).unwrap_or("");
    let payload = json!({
        "asOf": as_of,
        "flag": if deadline.is_empty() { 1 } else { 0 },
        "deadline": deadline,
        "projectId": str_of(last, "projectId"),
        "id": str_of(last, "id"),
        "filter": filter,
    });
    super::ids::base64url_encode(&serde_json::to_vec(&payload).unwrap_or_default())
}

fn parse_task_cursor(raw: &str, filter: &str) -> Result<TaskCursor, AppError> {
    let invalid = || field_error("cursor", "Invalid task cursor");
    let bytes = base64url_decode(raw).ok_or_else(invalid)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let cursor = TaskCursor {
        as_of: value
            .get("asOf")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .to_owned(),
        flag: value
            .get("flag")
            .and_then(Value::as_i64)
            .ok_or_else(invalid)?,
        deadline: value
            .get("deadline")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .to_owned(),
        project_id: value
            .get("projectId")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .to_owned(),
        id: value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .to_owned(),
        filter: value
            .get("filter")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .to_owned(),
    };
    let date_ok = cursor.as_of.len() == 10
        && cursor
            .as_of
            .as_bytes()
            .iter()
            .enumerate()
            .all(|(index, byte)| {
                if index == 4 || index == 7 {
                    *byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            })
        && parse_timestamp(&format!("{}T00:00:00.000Z", cursor.as_of)).is_some();
    if cursor.filter != filter || !date_ok || !matches!(cursor.flag, 0 | 1) {
        return Err(invalid());
    }
    Ok(cursor)
}

#[derive(Default)]
struct Counts {
    all: i64,
    overdue: i64,
    today: i64,
    upcoming: i64,
    future: i64,
    undated: i64,
    blocked: i64,
}

impl Counts {
    fn to_json(&self) -> Value {
        json!({
            "all": self.all,
            "overdue": self.overdue,
            "today": self.today,
            "upcoming": self.upcoming,
            "future": self.future,
            "undated": self.undated,
            "blocked": self.blocked,
        })
    }
}

/* ------------------------------------------------------------------ dates */

/// `YYYY-MM-DD` of the current UTC day. The legacy host-local day is a
/// documented P1 deviation (no timezone database in the native shell yet).
pub fn today_stamp() -> String {
    format_timestamp(now_ms())[..10].to_owned()
}

fn day_after(day: &str, offset: i64) -> String {
    let base = parse_timestamp(&format!("{day}T00:00:00.000Z")).unwrap_or(0);
    format_timestamp(base + offset * 86_400_000)[..10].to_owned()
}

/* ---------------------------------------------------------------- helpers */
