//! Shared SQL and validation for the literature commands.
pub(super) use super::{
    ids::new_id, invalid, now_iso, optional_i64, optional_string, optional_u64, reject_unknown,
    required_id, required_string, store::WithApp, LibraryHandlers, Literature,
};
pub(super) use crate::contracts::{AppError, ErrorCode, RequestContext, WorkspaceId};
pub(super) use rusqlite::{params, Connection, OptionalExtension};
pub(super) use serde_json::{json, Map, Value};
pub(super) type Result<T = Value> = std::result::Result<T, AppError>;
pub(super) type Args = Map<String, Value>;
pub(super) fn db(e: impl std::fmt::Display) -> AppError {
    AppError::new(ErrorCode::Internal, format!("文献库操作失败：{e}"))
}
pub(super) fn bad(s: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, s)
}
pub(super) fn absent(s: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, s)
}
pub(super) fn conflict(s: &str) -> AppError {
    AppError::new(ErrorCode::Conflict, s)
}
pub(super) fn external(e: impl std::fmt::Display) -> AppError {
    AppError::new(ErrorCode::ExternalUnavailable, e.to_string())
}
pub(super) fn arg<'a>(m: &'a Args, key: &str) -> Result<&'a Value> {
    m.get(key)
        .ok_or_else(|| invalid(format!("缺少 {key}"), key))
}
pub(super) fn obj<'a>(v: &'a Value, key: &str) -> Result<&'a Args> {
    v.as_object()
        .ok_or_else(|| invalid(format!("{key} 必须是对象"), key))
}
pub(super) fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
pub(super) fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}
pub(super) fn values<'a>(m: &'a Args, key: &str) -> Result<&'a [Value]> {
    arg(m, key)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(format!("{key} 必须是数组"), key))
}
pub(super) fn flag(m: &Args, key: &str, default: bool) -> Result<bool> {
    match m.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid(format!("{key} 必须是布尔值"), key)),
    }
}
pub(super) fn ids(m: &Args, key: &str) -> Result<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    let mut list = super::string_array(arg(m, key)?, key)?;
    if list.iter().any(|s| !super::ids::is_valid_id(s)) {
        return Err(invalid("ID 格式错误", key));
    }
    list.retain(|id| seen.insert(id.clone()));
    Ok(list)
}
pub(super) fn rows<T>(
    c: &Connection,
    sql: &str,
    p: impl rusqlite::Params,
    f: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = c.prepare(sql).map_err(db)?;
    let rows = stmt.query_map(p, f).map_err(db)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)
}
pub(super) fn read_setting(c: &Connection, table: &str, key: &str, default: Value) -> Result {
    let raw: Option<String> = c
        .query_row(
            &format!("SELECT value FROM {table} WHERE key=?"),
            [key],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    Ok(raw
        .map(|s| serde_json::from_str(&s).unwrap_or(Value::String(s)))
        .unwrap_or(default))
}
pub(super) fn setting(c: &Connection, table: &str, key: &str, v: &Value) -> Result<()> {
    let raw = v
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string());
    c.execute(&format!("INSERT INTO {table}(key,value,updated_at) VALUES(?,?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at"),params![key,raw,now_iso()]).map_err(db)?;
    Ok(())
}
pub(super) fn tx<T>(c: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let t = c.unchecked_transaction().map_err(db)?;
    let value = f(&t)?;
    t.commit().map_err(db)?;
    Ok(value)
}
pub(super) fn linked(c: &Connection, project: &str, paper: &str) -> Result<()> {
    c.query_row(
        "SELECT 1 FROM project_papers WHERE project_id=? AND paper_id=?",
        params![project, paper],
        |_| Ok(()),
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| absent("文献未关联到当前项目"))
}
pub(super) fn activity_as(
    c: &Connection,
    kind: &str,
    paper: &str,
    summary: &str,
    actor: &str,
) -> Result<()> {
    let data = json!({"entity_type":"paper","entity_id":paper,"summary":summary,"actor":actor});
    c.execute("INSERT INTO activities(id,event_type,entity_type,entity_id,payload,actor,created_at) VALUES(?,?,'paper',?,?,?,?)",params![new_id(),kind,paper,data.to_string(),actor,now_iso()]).map_err(db)?;
    Ok(())
}
impl Literature<'_> {
    pub(super) fn write<T>(&self, p: &str, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.require_active(p)?;
        self.project_handle(p)?.with_app(|c| tx(c, f))
    }
    pub(super) fn pages(&self, p: &str, filters: &Value) -> Result<Vec<Value>> {
        let parsed: super::literature::PaperFilters = serde_json::from_value(filters.clone())
            .map_err(|e| invalid(e.to_string(), "filters"))?;
        let mut out = Vec::new();
        let mut parsed = parsed;
        parsed.folder_id = filters.get("folderId").cloned();
        loop {
            let page = self.list_papers(p, &parsed, 200, out.len() as i64)?;
            let items = array(&page, "items");
            out.extend_from_slice(items);
            if items.is_empty() || out.len() >= page["total"].as_u64().unwrap_or(0) as usize {
                break;
            }
        }
        Ok(out)
    }
    pub(super) fn link(
        &self,
        project: &str,
        paper: &str,
        folders: &[String],
        actor: &str,
    ) -> Result<(bool, bool)> {
        self.require_paper(paper)?;
        self.write(project,|c|{
            let inserted=c.execute("INSERT INTO project_papers(project_id,paper_id,linked_at,linked_by) VALUES(?,?,?,?) ON CONFLICT DO NOTHING",params![project,paper,now_iso(),actor]).map_err(db)?>0;
            // A new link imports metadata only. Only a deliberate file selection may populate it.
            if inserted {c.execute("INSERT OR IGNORE INTO paper_sources(paper_id) VALUES(?)",[paper]).map_err(db)?;}
            let mut filed=false;
            for folder in folders {
                super::folders::require(c,folder)?;
                filed|=c.execute("INSERT INTO paper_folder_items(folder_id,project_id,paper_id) VALUES(?,?,?) ON CONFLICT DO NOTHING",params![folder,project,paper]).map_err(db)?>0;
            }
            if inserted{activity_as(c,"paper.imported",paper,"导入文献",actor)?}
            Ok((inserted,filed))
        })
    }
}
