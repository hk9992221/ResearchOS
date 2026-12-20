//! Primitives shared by knowledge commands. File undo and notifications are
//! tied to the same database transaction as the edit that produced them.
use super::{
    domain::{field_error, sql_error, with_db, Args, Domain},
    ids::new_id,
    write,
};
use crate::contracts::{AppError, ErrorCode};
use crate::storage::clock::{format_timestamp, now_ms, parse_timestamp};
use rusqlite::{params, types::ValueRef, Connection, Params};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

pub(super) type Result<T> = std::result::Result<T, AppError>;
pub(super) fn now() -> String {
    format_timestamp(now_ms())
}
pub(super) fn next_stamp(prev: &str) -> String {
    format_timestamp(now_ms().max(parse_timestamp(prev).unwrap_or(0).saturating_add(1)))
}
pub(super) fn io(error: std::io::Error) -> AppError {
    AppError::new(ErrorCode::Internal, error.to_string())
}
pub(super) fn invalid(field: &str) -> AppError {
    field_error(field, &format!("invalid {field}"))
}
pub(super) fn missing(id: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, format!("{id} not found"))
}
pub(super) fn deleted(id: &str) -> AppError {
    AppError::new(ErrorCode::EntityDeleted, format!("{id} is deleted")).detail("entityId", id)
}
pub(super) fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}
pub(super) fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub(super) fn parsed(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| json!({}))
}
pub(super) fn limited(field: &str, s: &str, max: usize) -> Result<String> {
    if s.chars().count() > max {
        return Err(invalid(field));
    }
    Ok(s.to_string())
}
pub(super) fn name(field: &str, s: &str, max: usize) -> Result<String> {
    let s = s.trim();
    if s.is_empty() || s.chars().any(char::is_control) {
        return Err(invalid(field));
    }
    limited(field, s, max)
}
pub(super) fn valid_date(s: &str) -> bool {
    s.len() == 10 && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}
pub(super) fn check_version(args: &Args, row: &Value) -> Result<()> {
    if let Some(expected) = args.opt_str("expectedUpdatedAt")? {
        if expected != text(row, "updatedAt") {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "entity was modified by another writer",
            )
            .detail("current", row.clone())
            .detail("currentUpdatedAt", row["updatedAt"].clone())
            .detail("expectedUpdatedAt", expected));
        }
    }
    Ok(())
}
pub(super) fn query(c: &Connection, sql: &str, params: impl Params) -> Result<Vec<Value>> {
    let mut stmt = c.prepare_cached(sql).map_err(sql_error)?;
    let names = stmt
        .column_names()
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
    let rows = stmt
        .query_map(params, |row| {
            let mut obj = Map::new();
            for (i, key) in names.iter().enumerate() {
                let val = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(i) => json!(i),
                    ValueRef::Real(r) => json!(r),
                    ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                    ValueRef::Blob(_) => {
                        return Err(rusqlite::Error::InvalidColumnType(
                            i,
                            key.to_string(),
                            rusqlite::types::Type::Blob,
                        ))
                    }
                };
                obj.insert(key.clone(), val);
            }
            Ok(Value::Object(obj))
        })
        .map_err(sql_error)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_error)
}
pub(super) fn read<T>(
    d: &Domain,
    pid: &str,
    f: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    d.project(pid)?;
    let h = d.project_handle(pid)?;
    with_db(&h, f)
}
pub(super) fn changed(d: &Domain, pid: &str, kind: &str, id: &str, op: &str) -> Result<()> {
    d.emit(
        "entity.changed",
        Map::from_iter([
            ("projectId".into(), json!(pid)),
            ("entityType".into(), json!(kind)),
            ("entityId".into(), json!(id)),
            ("op".into(), json!(op)),
        ]),
    )
}
pub(super) fn activity(
    c: &Connection,
    event: &str,
    kind: &str,
    id: &str,
    summary: &str,
    mut payload: Value,
    (actor, at): (&str, &str),
) -> Result<()> {
    payload["summary"] = json!(summary);
    payload["actor"] = json!(actor);
    payload["entity_type"] = json!(kind);
    payload["entity_id"] = json!(id);
    if event == "note.updated" {
        payload["save_count"] = json!(1);
        payload["last_saved_at"] = json!(at);
        c.execute("INSERT INTO activities(id,event_type,entity_type,entity_id,payload,actor,merge_key,created_at)
             VALUES (?,?,?,?,?,?,?,?) ON CONFLICT(merge_key) WHERE merge_key IS NOT NULL DO UPDATE SET actor=excluded.actor,
              payload=json_set(activities.payload,'$.save_count',coalesce(json_extract(activities.payload,'$.save_count'),0)+1,
                   '$.last_saved_at',excluded.created_at,'$.actor',excluded.actor,'$.summary',json_extract(excluded.payload,'$.summary'))",
             params![new_id(),event,kind,id,payload.to_string(),actor,format!("note.updated:{id}:{}",&at[..10]),at]).map_err(sql_error)?;
    } else {
        c.execute("INSERT INTO activities(id,event_type,entity_type,entity_id,payload,actor,created_at) VALUES (?,?,?,?,?,?,?)",
           params![new_id(),event,kind,id,payload.to_string(),actor,at]).map_err(sql_error)?;
    }
    Ok(())
}

pub(super) struct Edit<'a> {
    pub c: &'a Connection,
    pub root: &'a Path,
    pub pid: &'a str,
    actor: &'static str,
    changes: Vec<(String, String, String)>,
    undo: Vec<(PathBuf, Option<Vec<u8>>, String)>,
}
impl Edit<'_> {
    pub fn event(&mut self, event: &str, kind: &str, id: &str, summary: &str) -> Result<()> {
        self.event_data(event, kind, id, summary, json!({}))
    }
    pub fn event_data(
        &mut self,
        event: &str,
        kind: &str,
        id: &str,
        summary: &str,
        data: Value,
    ) -> Result<()> {
        activity(self.c, event, kind, id, summary, data, (self.actor, &now()))?;
        let op = match event {
            "entity.created" => "created",
            "entity.deleted" | "entity.purged" => "deleted",
            "entity.restored" => "restored",
            _ => "updated",
        };
        self.changes.push((kind.into(), id.into(), op.into()));
        Ok(())
    }
    pub fn write(
        &mut self,
        path: PathBuf,
        data: &[u8],
        previous: Option<Vec<u8>>,
    ) -> Result<write::FileStat> {
        if write::read_bytes(&path)? != previous {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "note file changed on disk",
            ));
        }
        let stat = write::write_atomic(&path, data)?;
        self.undo.push((path, previous, stat.hash.clone()));
        Ok(stat)
    }
    fn rollback(&mut self) -> Result<()> {
        for (path, prev, written) in self.undo.drain(..).rev() {
            if write::current_stat(&path)?.map(|v| v.hash) != Some(written) {
                return Err(AppError::new(
                    ErrorCode::Conflict,
                    "file changed during rollback",
                ));
            }
            if let Some(bytes) = prev {
                write::write_atomic(&path, &bytes)?;
            } else {
                std::fs::remove_file(path).map_err(io)?;
            }
        }
        Ok(())
    }
}
pub(super) fn edit<T>(d: &Domain, pid: &str, f: impl FnOnce(&mut Edit) -> Result<T>) -> Result<T> {
    d.require_writable(pid)?;
    let h = d.project_handle(pid)?;
    let (result, events) = with_db(&h, |c| {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let mut e = Edit {
            root: d.root(),
            actor: d.actor,
            pid,
            c,
            changes: vec![],
            undo: vec![],
        };
        let result = f(&mut e).and_then(|value| tx.commit().map_err(sql_error).map(|_| value));
        match result {
            Ok(v) => Ok((v, e.changes)),
            Err(error) => {
                e.rollback()
                    .map_err(|err| err.detail("restoreFailed", true))?;
                Err(error)
            }
        }
    })?;
    for (kind, id, op) in events {
        changed(d, pid, &kind, &id, &op)?;
    }
    Ok(result)
}
pub(super) fn entity_table(kind: &str) -> Result<&'static str> {
    Ok(match kind {
        "note" => "notes",
        "research_database" => "research_databases",
        "db_field" => "db_fields",
        "db_record" => "db_records",
        "idea" => "ideas",
        "evidence" => "evidence",
        "experiment" => "experiments",
        "run" => "runs",
        "task" => "tasks",
        "weekly_report" => "weekly_reports",
        _ => {
            return Err(AppError::new(
                ErrorCode::BadEntityType,
                "unknown entity type",
            ))
        }
    })
}
pub(super) fn soft_delete(e: &mut Edit, kind: &str, id: &str, restore: bool) -> Result<bool> {
    let table = entity_table(kind)?;
    let current =
        e.c.query_row(
            &format!("SELECT deleted_at FROM {table} WHERE id=?"),
            [id],
            |r| r.get::<_, Option<String>>(0),
        )
        .map_err(|err| {
            if matches!(err, rusqlite::Error::QueryReturnedNoRows) {
                missing(id)
            } else {
                sql_error(err)
            }
        })?;
    if current.is_some() != restore {
        return Ok(false);
    }
    e.c.execute(
        &format!("UPDATE {table} SET deleted_at=? WHERE id=?"),
        params![(!restore).then(now), id],
    )
    .map_err(sql_error)?;
    if restore && kind == "note" {
        let rel: String =
            e.c.query_row("SELECT file_path FROM notes WHERE id=?", [id], |r| r.get(0))
                .map_err(sql_error)?;
        let state = if write::note_path(e.root, e.pid, &rel)?.is_file() {
            "ok"
        } else {
            "missing"
        };
        e.c.execute("UPDATE notes SET file_state=? WHERE id=?", [state, id])
            .map_err(sql_error)?;
    }
    if restore {
        e.event("entity.restored", kind, id, "从回收站恢复")?;
    } else {
        e.event("entity.deleted", kind, id, "移入回收站")?;
    }
    Ok(true)
}
