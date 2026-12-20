//! Research databases, stable option ids and the single live title field.
use super::{
    domain::{sql_error, Args, Domain},
    ids::new_id,
    support::*,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashSet;

const DATABASE:&str="SELECT id,name,description,created_at createdAt,updated_at updatedAt,deleted_at deletedAt FROM research_databases";
pub(super) fn database(c: &Connection, id: &str, live: bool) -> Result<Value> {
    let row = query(c, &format!("{DATABASE} WHERE id=?"), [id])?
        .pop()
        .ok_or_else(|| missing(id))?;
    if live && !row["deletedAt"].is_null() {
        return Err(deleted(id));
    }
    Ok(row)
}
pub(super) fn fields(c: &Connection, id: &str) -> Result<Vec<Value>> {
    let mut rows=query(c,"SELECT id,database_id databaseId,name,type,config,role,sort_order sortOrder,created_at createdAt,updated_at updatedAt,deleted_at deletedAt FROM db_fields WHERE database_id=? AND deleted_at IS NULL ORDER BY sort_order,id",[id])?;
    for row in &mut rows {
        row["config"] = parsed(text(row, "config"));
    }
    Ok(rows)
}
const TARGETS: [&str; 5] = ["paper", "note", "idea", "experiment", "db_record"];
fn config(kind: &str, input: &Value, old: &Value) -> Result<Value> {
    let raw = &input["config"];
    if !raw.is_null() && !raw.is_array() && !raw.is_object() {
        return Err(invalid("config"));
    }
    let candidates = |key: &str| {
        input["options"]
            .get(key)
            .or_else(|| input.get(key))
            .or_else(|| raw.get(key))
            .or_else(|| raw.is_array().then_some(raw))
    };
    match kind {
        "select" | "multi_select" => {
            let Some(choices) = candidates("options") else {
                return Ok(if old.is_object() {
                    old.clone()
                } else {
                    json!({"options":[]})
                });
            };
            let mut options = vec![];
            let mut known = HashSet::new();
            for item in choices.as_array().ok_or_else(|| invalid("options"))? {
                let name = name(
                    "options",
                    item.as_str().unwrap_or_else(|| text(item, "name")),
                    200,
                )?;
                let supplied = text(item, "id");
                let id = if !supplied.is_empty()
                    && array(&old["options"]).iter().any(|v| v["id"] == supplied)
                    && known.insert(supplied)
                {
                    supplied.to_string()
                } else {
                    new_id()
                };
                options.push(json!({"id":id,"name":name,"color":text(item,"color").trim()}));
            }
            Ok(json!({"options":options}))
        }
        "relation" => {
            let mut targets = vec![];
            if let Some(items) = candidates("targets") {
                for item in items.as_array().ok_or_else(|| invalid("targets"))? {
                    let s = item.as_str().unwrap_or_default().trim();
                    if !TARGETS.contains(&s) {
                        return Err(invalid("targets"));
                    }
                    if !targets.contains(&s) {
                        targets.push(s)
                    }
                }
            } else if old["targets"].is_array() {
                return Ok(old.clone());
            }
            if targets.is_empty() {
                targets.extend(TARGETS)
            }
            Ok(json!({"targets":targets}))
        }
        "text" | "date" | "checkbox" | "url" | "number" | "tags" => {
            if raw.as_object().is_some_and(|v| {
                v.keys()
                    .any(|k| !matches!(k.as_str(), "options" | "targets"))
            }) {
                return Err(invalid("config"));
            }
            Ok(json!({}))
        }
        _ => Err(invalid("type")),
    }
}

fn validate_field(input: &Value, old: &Value) -> Result<Value> {
    let field = Args::object(input, "field")?;
    let title = name(
        "name",
        &field
            .opt_str("name")?
            .unwrap_or_else(|| text(old, "name").to_owned()),
        64,
    )?;
    let kind = if old.is_null() {
        field.required_str("type")?
    } else {
        text(old, "type").to_owned()
    };
    let role = field
        .opt_str("role")?
        .unwrap_or_else(|| old["role"].as_str().unwrap_or("plain").to_owned());
    if !matches!(role.as_str(), "plain" | "title") || role == "title" && kind != "text" {
        return Err(invalid("role"));
    }
    let data = config(&kind, input, &old["config"])?;
    Ok(json!({"type":kind,"name":title,"role":role,"config":data}))
}
fn insert_field(e: &Edit, db: &str, f: &Value, pos: i64) -> Result<String> {
    let id = new_id();
    e.c.execute("INSERT INTO db_fields(id,database_id,name,type,config,sort_order,role,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8)",
        params![id,db,text(f,"name"),text(f,"type"),f["config"].to_string(),pos,text(f,"role"),now()]).map_err(sql_error)?;
    Ok(id)
}
fn create(e: &mut Edit, a: &Args) -> Result<Value> {
    let db_name = name("name", &a.required_str("name")?, 200)?;
    let desc = limited(
        "description",
        &a.opt_str("description")?.unwrap_or_default(),
        4000,
    )?;
    let mut list = vec![];
    let mut names = HashSet::new();
    let mut title = false;
    if a.get("fields").is_some() {
        for v in a.array("fields")? {
            let f = validate_field(v, &Value::Null)?;
            if !names.insert(text(&f, "name").to_lowercase()) {
                return Err(invalid("name"));
            }
            if f["role"] == "title" {
                if title {
                    return Err(invalid("role"));
                }
                title = true
            }
            list.push(f);
        }
    }
    if !title {
        if names.contains("name") {
            return Err(invalid("name"));
        }
        list.insert(
            0,
            json!({"name":"Name","type":"text","role":"title","config":{}}),
        );
    }
    let id = new_id();
    e.c.execute("INSERT INTO research_databases(id,name,description,created_at,updated_at) VALUES(?1,?2,?3,?4,?4)",params![id,db_name,desc,now()]).map_err(sql_error)?;
    for (pos, f) in list.iter().enumerate() {
        insert_field(e, &id, f, pos as i64)?;
    }
    e.event(
        "entity.created",
        "research_database",
        &id,
        &format!("创建数据库：{db_name}"),
    )?;
    database(e.c, &id, true)
}

pub(super) fn reorder(e: &Edit, db: &str, a: &Args, rows: &[Value], fields: bool) -> Result<()> {
    let (key, table) = if fields {
        ("fieldIds", "db_fields")
    } else {
        ("recordIds", "db_records")
    };
    let order = a.nested("order")?;
    let ids = order.opt_strings(key)?;
    let known: HashSet<_> = rows.iter().map(|r| text(r, "id")).collect();
    if order.get(key).is_none()
        || rows.len() != ids.len()
        || ids.iter().map(String::as_str).collect::<HashSet<_>>() != known
    {
        return Err(invalid(key));
    }
    let stamp = now();
    let mut stmt=e.c.prepare_cached(&format!("UPDATE {table} SET sort_order=?,updated_at=? WHERE id=? AND database_id=? AND deleted_at IS NULL")).map_err(sql_error)?;
    for (i, id) in ids.iter().enumerate() {
        stmt.execute(params![i as i64, stamp, id, db])
            .map_err(sql_error)?;
    }
    Ok(())
}
fn field_edit(e: &mut Edit, a: &Args, id: &str, ch: &str) -> Result<Value> {
    let rows = fields(e.c, id)?;
    if ch.ends_with(".reorder") {
        reorder(e, id, a, &rows, true)?;
        return Ok(Value::Array(fields(e.c, id)?));
    }
    let create = ch.ends_with(".create");
    let old = if create {
        &Value::Null
    } else {
        let field = a.required_str("fieldId")?;
        let row = rows
            .iter()
            .find(|f| f["id"] == field)
            .ok_or_else(|| missing(&field))?;
        check_version(a, row)?;
        if ch.ends_with(".delete") {
            if row["role"] == "title" {
                return Err(invalid("role"));
            }
            soft_delete(e, "db_field", &field, false)?;
            return Ok(json!({"deleted":true}));
        }
        row
    };
    let input = a
        .get(if create { "field" } else { "patch" })
        .ok_or_else(|| invalid("field"))?;
    let f = validate_field(input, old)?;
    let name = text(&f, "name");
    if rows
        .iter()
        .any(|r| r["id"] != old["id"] && text(r, "name").to_lowercase() == name.to_lowercase())
    {
        return Err(invalid("name"));
    }
    let field = if create {
        if f["role"] == "title" {
            return Err(invalid("role"));
        }
        let pos =
            e.c.query_row(
                "SELECT coalesce(max(sort_order)+1,0) FROM db_fields WHERE database_id=?",
                [id],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let fid = insert_field(e, id, &f, pos)?;
        e.event(
            "entity.created",
            "db_field",
            &fid,
            &format!("新增字段：{name}"),
        )?;
        fid
    } else {
        if old["role"] == "title" && f["role"] != "title" {
            return Err(invalid("role"));
        }
        if ["name", "role", "config"].iter().all(|k| old[*k] == f[*k]) {
            return Ok(old.clone());
        }
        let stamp = next_stamp(text(old, "updatedAt"));
        if old["role"] != "title" && f["role"] == "title" {
            e.c.execute("UPDATE db_fields SET role='plain',updated_at=? WHERE database_id=? AND role='title' AND deleted_at IS NULL",params![stamp,id]).map_err(sql_error)?;
        }
        let fid = text(old, "id");
        e.c.execute(
            "UPDATE db_fields SET name=?,config=?,role=?,updated_at=? WHERE id=? AND database_id=?",
            params![
                name,
                f["config"].to_string(),
                text(&f, "role"),
                stamp,
                fid,
                id
            ],
        )
        .map_err(sql_error)?;
        e.event_data(
            "entity.updated",
            "db_field",
            fid,
            &format!("修改字段：{name}"),
            json!({"old":old,"new":f}),
        )?;
        fid.into()
    };
    fields(e.c, id)?
        .into_iter()
        .find(|v| v["id"] == field)
        .ok_or_else(|| missing(&field))
}
pub(super) fn handle(d: &Domain, a: &Args, ch: &str) -> Result<Value> {
    let pid = a.required_str("projectId")?;
    if ch == "notes.databases.list" {
        return read(d, &pid, |c| {
            Ok(Value::Array(query(
                c,
                &format!("{DATABASE} WHERE deleted_at IS NULL ORDER BY lower(name),id"),
                [],
            )?))
        });
    }
    if ch == "notes.databases.create" {
        return edit(d, &pid, |e| create(e, a));
    }
    let id = a.required_str("databaseId")?;
    match ch {
        "notes.databases.get" => read(d, &pid, |c| database(c, &id, false)),
        "notes.databases.fields.list" => read(d, &pid, |c| {
            database(c, &id, false)?;
            Ok(Value::Array(fields(c, &id)?))
        }),
        "notes.databases.delete" => edit(d, &pid, |e| {
            soft_delete(e, "research_database", &id, false)?;
            Ok(json!({"deleted":true}))
        }),
        "notes.databases.update" => edit(d, &pid, |e| {
            let old = database(e.c, &id, true)?;
            check_version(a, &old)?;
            let name = name(
                "name",
                &a.opt_str("name")?
                    .unwrap_or_else(|| text(&old, "name").into()),
                200,
            )?;
            let desc = limited(
                "description",
                &a.opt_str("description")?
                    .unwrap_or_else(|| text(&old, "description").into()),
                4000,
            )?;
            if old["name"] == name && old["description"] == desc {
                return Ok(old);
            }
            e.c.execute(
                "UPDATE research_databases SET name=?,description=?,updated_at=? WHERE id=?",
                params![name, desc, next_stamp(text(&old, "updatedAt")), id],
            )
            .map_err(sql_error)?;
            e.event_data(
                "entity.updated",
                "research_database",
                &id,
                "更新数据库",
                json!({"old":old,"new":{"name":name,"description":desc}}),
            )?;
            database(e.c, &id, true)
        }),
        _ => edit(d, &pid, |e| {
            database(e.c, &id, true)?;
            field_edit(e, a, &id, ch)
        }),
    }
}
