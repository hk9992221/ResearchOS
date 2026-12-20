//! Record values are keyed by field id. A linked note, record title, tag
//! membership and relation edges change together in the same transaction.
use super::{
    database::{database, fields, reorder},
    domain::{sql_error, Args, Domain},
    filter,
    ids::new_id,
    metadata, notes,
    support::*,
};
use rusqlite::{params, Connection, OptionalExtension, Params};
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn records(c: &Connection, clause: &str, args: impl Params) -> Result<Vec<Value>> {
    let mut rows=query(c,&format!("SELECT id,database_id databaseId,note_id noteId,title,data,sort_order sortOrder,created_at createdAt,updated_at updatedAt,deleted_at deletedAt FROM db_records WHERE {clause} ORDER BY sort_order,id"),args)?;
    for row in &mut rows {
        row["data"] = parsed(text(row, "data"));
        if !row["data"].is_object() {
            row["data"] = json!({})
        }
    }
    Ok(rows)
}
fn get(c: &Connection, db: &str, id: &str, live: bool) -> Result<Value> {
    let r = records(c, "id=? AND database_id=?", params![id, db])?
        .pop()
        .ok_or_else(|| missing(id))?;
    if live && !r["deletedAt"].is_null() {
        return Err(deleted(id));
    }
    Ok(r)
}
fn value(c: &Connection, f: &Value, v: &Value) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    let kind = text(f, "type");
    let bad = || invalid(text(f, "name"));
    let option = |v: &Value| {
        array(&f["config"]["options"])
            .iter()
            .find(|opt| opt["id"] == *v || opt["name"] == *v)
            .map(|opt| opt["id"].clone())
            .ok_or_else(bad)
    };
    match kind {
        "text" | "url" if v.is_string() => Ok(v.clone()),
        "number" if v.is_number() => Ok(v.clone()),
        "checkbox" if v.is_boolean() => Ok(v.clone()),
        "date" if valid_date(v.as_str().unwrap_or_default()) => Ok(v.clone()),
        "select" if v.is_string() => option(v),
        "multi_select" | "tags" | "relation" => {
            let mut items = vec![];
            for item in v.as_array().ok_or_else(bad)? {
                let normalized = match kind {
                    "tags" => {
                        let label = item.as_str().ok_or_else(bad)?;
                        let tag=c.query_row("SELECT id FROM tags WHERE deleted_at IS NULL AND (id=?1 OR name=?1 COLLATE NOCASE) ORDER BY id=?1 DESC LIMIT 1",[label],|r|r.get::<_,String>(0)).optional().map_err(sql_error)?.ok_or_else(bad)?;
                        json!(tag)
                    }
                    "relation" => {
                        let target = text(item, "type");
                        let id = text(item, "id");
                        if uuid::Uuid::parse_str(id).is_err()
                            || !array(&f["config"]["targets"]).contains(&json!(target))
                        {
                            return Err(bad());
                        }
                        let sql = if target == "paper" {
                            "SELECT EXISTS(SELECT 1 FROM project_papers WHERE paper_id=?)"
                                .to_owned()
                        } else {
                            format!(
                                "SELECT EXISTS(SELECT 1 FROM {} WHERE id=? AND deleted_at IS NULL)",
                                entity_table(target)?
                            )
                        };
                        if !c
                            .query_row(&sql, [id], |r| r.get::<_, bool>(0))
                            .map_err(sql_error)?
                        {
                            return Err(bad());
                        }
                        json!({"type":target,"id":id})
                    }
                    _ => option(item)?,
                };
                if items.contains(&normalized) {
                    if kind == "relation" {
                        continue;
                    }
                    return Err(bad());
                }
                items.push(normalized)
            }
            Ok(Value::Array(items))
        }
        _ => Err(bad()),
    }
}
fn membership(fields: &[Value], data: &Value) -> BTreeSet<(String, String)> {
    let mut set = BTreeSet::new();
    for f in fields {
        for v in array(&data[text(f, "id")]) {
            match text(f, "type") {
                "tags" if v.is_string() => {
                    set.insert(("tag".into(), v.as_str().unwrap_or_default().into()));
                }
                "relation" if v.is_object() => {
                    set.insert((text(v, "type").into(), text(v, "id").into()));
                }
                _ => {}
            }
        }
    }
    set
}
fn sync(
    e: &mut Edit,
    record: &str,
    note: Option<&str>,
    fields: &[Value],
    before: &Value,
    after: &Value,
) -> Result<()> {
    let old = membership(fields, before);
    let new = membership(fields, after);
    for (kind, id) in old.symmetric_difference(&new) {
        let insert = new.contains(&(kind.clone(), id.clone()));
        if kind == "tag" {
            if insert{e.c.execute("INSERT OR IGNORE INTO entity_tags(tag_id,entity_type,entity_id,created_at) VALUES(?,'db_record',?,?)",params![id,record,now()])}
            else{e.c.execute("DELETE FROM entity_tags WHERE tag_id=? AND entity_type='db_record' AND entity_id=?",params![id,record])}.map_err(sql_error)?;
            continue;
        }
        let note = note.ok_or_else(|| invalid("noteId"))?;
        if (kind == "db_record" && id == record) || (kind == "note" && id == note) {
            return Err(invalid("relation"));
        }
        let rel = if matches!(kind.as_str(), "note" | "paper") {
            "references"
        } else {
            "related_to"
        };
        let data =
            json!({"src_type":"note","src_id":note,"relation":rel,"dst_type":kind,"dst_id":id});
        if insert {
            let n=e.c.execute("INSERT OR IGNORE INTO entity_relations(id,src_type,src_id,relation,dst_type,dst_id,created_at) VALUES(?,'note',?,?,?,?,?)",params![new_id(),note,rel,kind,id,now()]).map_err(sql_error)?;
            if n > 0 {
                e.event_data(
                    "relation.added",
                    "note",
                    note,
                    "建立关系",
                    json!({"new":data}),
                )?;
            }
        } else {
            let n=e.c.execute("DELETE FROM entity_relations WHERE src_type='note' AND src_id=? AND relation=? AND dst_type=? AND dst_id=?",params![note,rel,kind,id]).map_err(sql_error)?;
            if n > 0 {
                e.event_data(
                    "relation.removed",
                    "note",
                    note,
                    "解除关系",
                    json!({"old":data}),
                )?;
            }
        }
    }
    Ok(())
}
fn save(e: &mut Edit, a: &Args, db: &str, update: bool, promote: bool) -> Result<Value> {
    let fields = fields(e.c, db)?;
    let title_field = fields
        .iter()
        .find(|f| f["role"] == "title")
        .ok_or_else(|| invalid("databaseId"))?;
    let key = text(title_field, "id");
    let id = if update {
        a.required_str("recordId")?
    } else {
        new_id()
    };
    let mut old = json!({});
    let mut at = now();
    let mut note = if update {
        let row = get(e.c, db, &id, true)?;
        check_version(a, &row)?;
        at = next_stamp(text(&row, "updatedAt"));
        old = row["data"].clone();
        row["noteId"].as_str().map(str::to_owned)
    } else if promote {
        Some(a.required_str("noteId")?)
    } else {
        a.opt_str("noteId")?
    };
    let mut data = old.clone();
    let patch = if update {
        Some(a.nested("patch")?)
    } else {
        None
    };
    let input = patch.as_ref().unwrap_or(a);
    if !promote {
        if let Some(values) = input.get("values") {
            for (field, v) in values.as_object().ok_or_else(|| invalid("values"))? {
                let f = fields
                    .iter()
                    .find(|f| f["id"] == *field)
                    .or_else(|| {
                        fields
                            .iter()
                            .find(|f| text(f, "name").to_lowercase() == field.to_lowercase())
                    })
                    .ok_or_else(|| invalid(field))?;
                let k = text(f, "id");
                if update && v.is_null() {
                    if let Some(map) = data.as_object_mut() {
                        map.remove(k);
                    }
                } else {
                    data[k] = value(e.c, f, v)?;
                }
            }
        }
        if let Some(title) = input.opt_str("title")? {
            if update || data.get(key).is_none() {
                data[key] = json!(limited("title", &title, 200)?);
            }
        }
    }
    if data[key].is_null() {
        data[key] = json!("")
    }
    if !update {
        if let Some(n) = &note {
            let row = metadata::live(e.c, n)?;
            if e.c.query_row("SELECT EXISTS(SELECT 1 FROM db_records WHERE note_id=? AND deleted_at IS NULL)",[n],|r|r.get::<_,bool>(0)).map_err(sql_error)?{return Err(invalid("noteId"))}
            if data[key] == "" {
                data[key] = json!(row.title)
            }
        } else {
            note = Some(metadata::create(
                e,
                "db_record",
                text(&data, key),
                "",
                None,
            )?);
        }
    }
    let title = limited("title", text(&data, key), 200)?;
    if update {
        e.c.execute(
            "UPDATE db_records SET title=?,data=?,updated_at=? WHERE id=? AND database_id=?",
            params![title, data.to_string(), at, id, db],
        )
        .map_err(sql_error)?;
    } else {
        e.c.execute("INSERT INTO db_records(id,database_id,note_id,title,data,sort_order,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,(SELECT coalesce(max(sort_order)+1,0) FROM db_records WHERE database_id=?2),?6,?6)",
           params![id,db,note,title,data.to_string(),at]).map_err(sql_error)?;
    }
    sync(e, &id, note.as_deref(), &fields, &old, &data)?;
    if let Some(n) = note {
        if let Some(row) = notes::load_note(e.c, &n)?.filter(|r| r.deleted_at.is_none()) {
            if row.title != title {
                e.c.execute(
                    "UPDATE notes SET title=?,updated_at=? WHERE id=?",
                    params![title, next_stamp(&row.updated_at), n],
                )
                .map_err(sql_error)?;
                metadata::rewrite(e, &n)?;
            }
            if row.title != title || update {
                e.event("note.updated", "note", &n, "更新记录字段")?;
            }
        }
    } else if update {
        e.event("entity.updated", "db_record", &id, "更新记录字段")?;
    }
    if !update {
        e.event("entity.created", "db_record", &id, "创建记录")?;
    }
    get(e.c, db, &id, true)
}
pub(super) fn handle(d: &Domain, a: &Args, ch: &str) -> Result<Value> {
    let pid = a.required_str("projectId")?;
    if ch == "notes.linkedRecord" {
        let id = a.required_str("noteId")?;
        return read(d, &pid, |c| {
            Ok(records(c, "note_id=? AND deleted_at IS NULL", [&id])?
                .pop()
                .unwrap_or_default())
        });
    }
    if ch == "notes.detach" || ch == "notes.databases.records.delete" {
        return edit(d, &pid, |e| {
            let id = a.required_str("recordId")?;
            let row = if ch == "notes.detach" {
                records(e.c, "id=?", [&id])?
                    .pop()
                    .ok_or_else(|| missing(&id))?
            } else {
                let db = a.required_str("databaseId")?;
                database(e.c, &db, true)?;
                get(e.c, &db, &id, true)?
            };
            soft_delete(e, "db_record", &id, false)?;
            if a.opt_bool("deleteNote")?.unwrap_or(false) {
                if let Some(n) = row["noteId"].as_str() {
                    soft_delete(e, "note", n, false)?;
                }
            }
            Ok(json!({"deleted":true}))
        });
    }
    let db = a.required_str("databaseId")?;
    match ch {
        "notes.databases.records.get" => read(d, &pid, |c| {
            get(c, &db, &a.required_str("recordId")?, false)
        }),
        "notes.databases.records.list" => read(d, &pid, |c| {
            database(c, &db, true)?;
            let rows = records(
                c,
                "database_id=? AND (? OR deleted_at IS NULL)",
                params![db, a.opt_bool("includeDeleted")?.unwrap_or(false)],
            )?;
            filter::page(rows, &fields(c, &db)?, a)
        }),
        _ => edit(d, &pid, |e| {
            database(e.c, &db, true)?;
            if ch.ends_with(".reorder") {
                let clause = "database_id=? AND deleted_at IS NULL";
                reorder(e, &db, a, &records(e.c, clause, [&db])?, false)?;
                return Ok(Value::Array(records(e.c, clause, [&db])?));
            }
            save(e, a, &db, ch.ends_with(".update"), ch == "notes.promote")
        }),
    }
}
