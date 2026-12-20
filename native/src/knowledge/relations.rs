//! Queries used by the plugin API when the desktop contract takes a different key.
use super::{
    domain::{sql_error, Args, Domain},
    ids::new_id,
    support::*,
};
use crate::{
    contracts::{AppError, ErrorCode, EventPort, RequestContext},
    storage::WorkspaceSession,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
pub(crate) fn plugin_query(
    session: &WorkspaceSession,
    events: &dyn EventPort,
    ctx: &RequestContext,
    op: &str,
    params: &Value,
) -> Result<Value> {
    let d = Domain::attach(session, events, ctx)?;
    let a = Args::object(params, "params")?;
    let pid = a.required_str("projectId")?;
    const SELECT:&str="SELECT src_type srcType,src_id srcId,relation,dst_type dstType,dst_id dstId FROM entity_relations";
    match op {
        "database_for_record" => read(&d, &pid, |c| {
            c.query_row(
                "SELECT database_id FROM db_records WHERE id=? AND deleted_at IS NULL",
                [a.required_str("recordId")?],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?
            .map(Value::String)
            .ok_or_else(|| missing("record"))
        }),
        "relations.page" => read(&d, &pid, |c| {
            let limit = a.opt_i64("limit")?.unwrap_or(100);
            let offset = a.opt_i64("offset")?.unwrap_or(0);
            if !(1..=200).contains(&limit) || offset < 0 {
                return Err(invalid("limit"));
            }
            let mut items = query(
                c,
                &format!("{SELECT} ORDER BY id LIMIT ? OFFSET ?"),
                params![limit + 1, offset],
            )?;
            let more = items.len() > limit as usize;
            items.truncate(limit as usize);
            Ok(json!({"items":items,"more":more}))
        }),
        "relations.list" => read(&d, &pid, |c| {
            let kind = a.required_str("entityType")?;
            let id = a.required_str("entityId")?;
            let edges = |side: &str| {
                query(
                    c,
                    &format!("{SELECT} WHERE {side}_type=? AND {side}_id=? ORDER BY created_at,id"),
                    params![kind, id],
                )
            };
            Ok(json!({"outgoing":edges("src")?,"incoming":edges("dst")?}))
        }),
        "relations.add" | "relations.remove" => edit(&d, &pid, |e| {
            let src = a.required_str("srcType")?;
            let key = a.required_str("srcId")?;
            let rel = a.required_str("relation")?;
            let dst = a.required_str("dstType")?;
            let end = a.required_str("dstId")?;
            if src == dst && key == end {
                return Err(AppError::new(
                    ErrorCode::SelfRelation,
                    "cannot link entity to itself",
                ));
            }
            if !matches!(
                (src.as_str(), rel.as_str(), dst.as_str()),
                ("note", "references", "paper" | "note")
                    | ("idea", "derived_from", "idea")
                    | ("experiment", "validates", "idea")
                    | (
                        "task",
                        "deliverable_of",
                        "note" | "idea" | "experiment" | "run" | "weekly_report"
                    )
                    | (_, "related_to", _)
            ) {
                return Err(AppError::new(
                    ErrorCode::RelationNotAllowed,
                    "invalid relation direction",
                ));
            }
            let existing=e.c.query_row("SELECT id FROM entity_relations WHERE src_type=? AND src_id=? AND relation=? AND dst_type=? AND dst_id=?",
                params![src,key,rel,dst,end],|r|r.get::<_,String>(0)).optional().map_err(sql_error)?;
            let data =
                json!({"src_type":src,"src_id":key,"relation":rel,"dst_type":dst,"dst_id":end});
            if op == "relations.remove" {
                if let Some(id) = existing {
                    e.c.execute("DELETE FROM entity_relations WHERE id=?", [id])
                        .map_err(sql_error)?;
                    e.event_data(
                        "relation.removed",
                        &src,
                        &key,
                        "解除关系",
                        json!({"old":data}),
                    )?;
                    return Ok(json!({"removed":true}));
                }
                return Ok(json!({"removed":false}));
            }
            for (kind, id) in [(&src, &key), (&dst, &end)] {
                live_endpoint(e.c, &pid, kind, id)?
            }
            if let Some(id) = existing {
                return Ok(json!({"relationId":id}));
            }
            let id = new_id();
            e.c.execute("INSERT INTO entity_relations(id,src_type,src_id,relation,dst_type,dst_id,created_at) VALUES(?,?,?,?,?,?,?)",
                params![id,src,key,rel,dst,end,now()]).map_err(sql_error)?;
            e.event_data(
                "relation.added",
                &src,
                &key,
                "建立关系",
                json!({"new":data}),
            )?;
            Ok(json!({"relationId":id}))
        }),
        _ => Err(invalid("method")),
    }
}
fn live_endpoint(c: &Connection, pid: &str, kind: &str, id: &str) -> Result<()> {
    let sql = match kind {
        "project" if id == pid => return Ok(()),
        "paper" => String::from("SELECT 0 FROM project_papers WHERE paper_id=?1 AND project_id=?2"),
        "snapshot" => String::from("SELECT 0 FROM snapshots WHERE id=?1"),
        "entity_relation" => String::from("SELECT 0 FROM entity_relations WHERE id=?1"),
        _ => format!(
            "SELECT deleted_at IS NOT NULL FROM {} WHERE id=?1",
            entity_table(kind)?
        ),
    };
    let row = |r: &rusqlite::Row| r.get::<_, bool>(0);
    let gone = if kind == "paper" {
        c.query_row(&sql, [id, pid], row)
    } else {
        c.query_row(&sql, [id], row)
    };
    if gone
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| missing(id))?
    {
        return Err(deleted(id));
    }
    Ok(())
}
