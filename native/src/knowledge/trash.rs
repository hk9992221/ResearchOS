//! The trash view is read at planning and again under the write transaction.
//! An item restored after a preview can never be permanently deleted by it.
use super::{
    confirm::{mismatch, Tokens},
    domain::{sql_error, Args, Domain},
    support::*,
    write,
};
use crate::contracts::{AppError, ErrorCode};
use crate::storage::workspace::is_valid_id;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
type Item = (String, String);
// The desktop TrashEntry contract is narrower than v_trash. MCP and
// empty-bin previews must still account for every row that can be purged.
fn desktop_type(kind: &str) -> bool {
    matches!(
        kind,
        "note" | "paper" | "idea" | "experiment" | "run" | "task" | "weekly_report"
    )
}
fn requested(a: &Args, desktop: bool) -> Result<BTreeSet<Item>> {
    let mut items = BTreeSet::new();
    let values = a.array("items")?;
    if values.len() > 500 {
        return Err(invalid("items"));
    }
    for obj in values {
        let item = Args::object(obj, "items")?;
        let kind = item.required_str("type")?;
        let id = item.required_str("id")?;
        if desktop && (!desktop_type(&kind) || obj.as_object().is_some_and(|v| v.len() != 2)) {
            return Err(invalid("items"));
        }
        entity_table(&kind)?;
        if kind == "db_field" || !is_valid_id(&id) {
            return Err(invalid("items"));
        }
        items.insert((kind, id));
    }
    if items.is_empty() {
        return Err(invalid("items"));
    }
    Ok(items)
}
fn trash(c: &Connection) -> Result<Vec<Value>> {
    query(c,"SELECT v.entity_type type,v.id,v.title,v.deleted_at deletedAt,coalesce(n.file_state,'ok') fileState FROM v_trash v LEFT JOIN notes n ON v.entity_type='note' AND n.id=v.id ORDER BY v.deleted_at DESC,v.entity_type,v.id",[])
}
fn key(v: &Value) -> Item {
    (text(v, "type").to_owned(), text(v, "id").to_owned())
}
fn targets(c: &Connection, selected: Option<&BTreeSet<Item>>) -> Result<Vec<Value>> {
    let mut rows = trash(c)?;
    if let Some(keys) = selected {
        rows.retain(|v| keys.contains(&key(v)));
        if rows.len() != keys.len() {
            return Err(mismatch());
        }
    }
    for row in &rows {
        entity_table(text(row, "type"))?;
        if !is_valid_id(text(row, "id")) {
            return Err(invalid("items"));
        }
    }
    Ok(rows)
}
pub(super) fn handle(d: &Domain, a: &Args, ch: &str, tokens: &Tokens) -> Result<Value> {
    let empty = ch.starts_with("trash.empty.");
    let scope = if empty { "empty" } else { "purge" };
    if ch.ends_with(".confirm") {
        let plan = tokens.take(d, &a.required_str("token")?, scope, None)?;
        return purge(d, &plan.pid, &plan.impact, empty);
    }
    let pid = a.required_str("projectId")?;
    let desktop = d.actor != "mcp";
    if ch == "trash.list" {
        return read(d, &pid, |c| {
            let mut rows = trash(c)?;
            if desktop {
                rows.retain(|v| desktop_type(text(v, "type")));
                rows.truncate(500);
            }
            Ok(Value::Array(rows))
        });
    }
    d.require_writable(&pid)?;
    if ch == "trash.restore" {
        let refs = requested(a, desktop)?;
        return edit(d, &pid, |e| {
            let mut count = 0;
            for (kind, id) in &refs {
                if soft_delete(e, kind, id, true)? {
                    count += 1;
                }
            }
            Ok(json!({"restored":count}))
        });
    }
    let requested = if empty {
        None
    } else {
        Some(requested(a, desktop)?)
    };
    let targets = read(d, &pid, |c| targets(c, requested.as_ref()))?;
    let count = targets.len();
    let mut warnings = vec![];
    if desktop && empty && targets.iter().any(|v| !desktop_type(text(v, "type"))) {
        warnings.push("清空范围包含列表未显示的已删除数据库、记录或证据")
    }
    if targets.iter().any(|v| v["type"] == "note") {
        warnings.push("笔记正文和附件将永久删除")
    }
    if targets
        .iter()
        .any(|v| matches!(text(v, "type"), "experiment" | "idea" | "research_database"))
    {
        warnings.push("下属记录也将被永久删除")
    }
    let token = tokens.issue(d, scope, &pid, Value::Array(targets));
    Ok(json!({"token":token,"count":count,"warnings":warnings}))
}
fn purge(d: &Domain, pid: &str, impact: &Value, empty: bool) -> Result<Value> {
    let refs: BTreeSet<_> = array(impact).iter().map(key).collect();
    let (count, files) = edit(d, pid, |e| {
        let rows = targets(e.c, (!empty).then_some(&refs))?;
        if array(impact) != rows.as_slice() {
            return Err(mismatch());
        }
        let mut files = vec![];
        // Process children first so cascading foreign keys cannot skip them.
        let mut list: Vec<_> = refs.iter().collect();
        list.sort_by_key(|(kind, _)| {
            matches!(kind.as_str(), "idea" | "experiment" | "research_database")
        });
        for (kind, id) in list {
            let table = entity_table(kind)?;
            if kind == "note" {
                let path: String =
                    e.c.query_row("SELECT file_path FROM notes WHERE id=?", [id], |r| r.get(0))
                        .map_err(sql_error)?;
                files.push((
                    write::note_path(e.root, e.pid, &path)?,
                    write::abs_path(e.root, &format!("projects/{}/attachments/{id}", e.pid))?,
                ));
            }
            for edge in query(e.c,"SELECT id,src_type,src_id,dst_type,dst_id,relation FROM entity_relations WHERE (src_type=?1 AND src_id=?2) OR (dst_type=?1 AND dst_id=?2)",params![kind,id])? {
                e.c.execute("DELETE FROM entity_relations WHERE id=?",[text(&edge,"id")]).map_err(sql_error)?;
                e.event_data("relation.removed",text(&edge,"src_type"),text(&edge,"src_id"),"解除关系",json!({"old":edge}))?;
            }
            e.c.execute(
                "DELETE FROM entity_tags WHERE entity_type=? AND entity_id=?",
                params![kind, id],
            )
            .map_err(sql_error)?;
            e.c.execute(
                "DELETE FROM external_refs WHERE owner_type=? AND owner_id=?",
                params![kind, id],
            )
            .map_err(sql_error)?;
            let n =
                e.c.execute(
                    &format!("DELETE FROM {table} WHERE id=? AND deleted_at IS NOT NULL"),
                    [id],
                )
                .map_err(sql_error)?;
            if n != 1 {
                return Err(mismatch());
            }
            e.event("entity.purged", kind, id, "永久删除")?;
        }
        Ok((rows.len(), files))
    })?;
    for (file, dir) in files {
        for (path, is_dir) in [(file, false), (dir, true)] {
            crate::storage::workspace::ensure_inside(d.root(), &path)
                .map_err(|e| crate::storage::session::to_app_error(&e))?;
            let result = if is_dir {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            if let Err(err) = result {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(AppError::new(
                        ErrorCode::Internal,
                        "rows deleted, but file cleanup failed",
                    )
                    .detail("purged", count as u64)
                    .detail("cause", err.to_string()));
                }
            }
        }
    }
    Ok(if empty {
        json!({"emptied":count})
    } else {
        json!({"purged":count})
    })
}
