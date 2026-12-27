use super::*;
use crate::knowledge::html;
const COURSE: [(&str, &str); 4] = [
    ("course", "text"),
    ("session", "text"),
    ("date", "date"),
    ("reviewed", "checkbox"),
];
fn note(v: &Value) -> Value {
    let mut row = remap(
        &output(&take(
            v,
            &[
                "id",
                "kind",
                "title",
                "description",
                "filePath",
                "createdAt",
                "updatedAt",
                "deletedAt",
                "tags",
                "fileHash",
                "fileState",
                "paperId",
            ],
        )),
        &[
            ("id", "note_id"),
            ("file_hash", "body_hash"),
            ("file_state", "body_state"),
        ],
    );
    row["lecture"] = v["metaJson"]["lecture"].clone();
    if v["contentFormat"] == "html" {
        row["content_format"] = json!("html");
        row["is_projection"] = json!(true);
        if let Some(preview) = v.get("preview") {
            row["preview"] = preview.clone();
        }
    }
    row
}
fn database(v: &Value) -> Value {
    remap(&output(v), &[("id", "database_id")])
}
fn field(v: &Value) -> Value {
    let mut value = remap(&output(v), &[("id", "field_id")]);
    value["position"] = v["sortOrder"].clone();
    for k in ["options", "targets"] {
        value[k] = v["config"][k].clone()
    }
    value
}
fn record(v: &Value) -> Value {
    if v.is_null() {
        return Value::Null;
    }
    remap(&output(v), &[("id", "record_id"), ("data", "values")])
}
fn views(v: &Value, f: fn(&Value) -> Value) -> Vec<Value> {
    v.as_array().into_iter().flatten().map(f).collect()
}
fn anchor(p: &Value, call: &Invoke) -> Result {
    let body = call("notes.body.get", take(p, &["projectId", "noteId"]))?;
    if p["expectedHash"] != body["hash"] || body["state"] != "ok" {
        return Err(conflict("Note body changed or unavailable"));
    }
    let text = required(p, "text")?;
    if !html::text(body["markdown"].as_str().unwrap_or("")).contains(text) {
        return Err(invalid("Text not found in note"));
    }
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("q", &text.chars().take(240).collect::<String>());
    if let Some(offset) = p["offset"].as_u64() {
        query.append_pair("offset", &offset.to_string());
    }
    let href = format!("ros://note/{}#{}", required(p, "noteId")?, query.finish());
    if p.get("kind").is_none() {
        return Ok(json!({"href":href}));
    }
    let title = p["title"]
        .as_str()
        .unwrap_or(text)
        .chars()
        .take(200)
        .collect::<String>();
    let desc = format!("{text}\n\n[Source note]({href})");
    let created = match required(p, "kind")? {
        "task" => call(
            "kanban.tasks.create",
            json!({"projectId":p["projectId"],"title":title,"descriptionMd":desc}),
        )?,
        "idea" => call(
            "ideas.create",
            json!({"projectId":p["projectId"],"title":title,"description":desc}),
        )?,
        _ => return Err(invalid("Invalid target for question")),
    };
    Ok(json!({"kind":p["kind"],"entity_id":created["id"],"href":href}))
}
fn sync_course(p: &Value, call: &Invoke) -> Result {
    let note = call("notes.get", take(p, &["projectId", "noteId"]))?;
    if p.get("expectedUpdatedAt").is_some() && p["expectedUpdatedAt"] != note["updatedAt"] {
        return Err(conflict("Note changed"));
    }
    let lecture = &note["metaJson"]["lecture"];
    if !lecture.is_object() {
        return Err(invalid("Lecture metadata required"));
    }
    let fields = call(
        "notes.databases.fields.list",
        take(p, &["projectId", "databaseId"]),
    )?;
    let mut values = json!({});
    for (k, typ) in COURSE {
        let field = required(&p["mapping"], k)?;
        if values.get(field).is_some()
            || !fields
                .as_array()
                .into_iter()
                .flatten()
                .any(|f| f["id"] == field && f["type"] == typ && f["role"] != "title")
        {
            return Err(invalid("Invalid course field mapping"));
        }
        values[field] = lecture[k].clone()
    }
    let link = call("notes.linkedRecord", take(p, &["projectId", "noteId"]))?;
    let mut args = take(p, &["projectId", "databaseId"]);
    let r = if link.is_null() {
        args["noteId"] = p["noteId"].clone();
        args["values"] = values;
        call("notes.databases.records.create", args)?
    } else {
        if link["databaseId"] != p["databaseId"] {
            return Err(conflict("Note belongs to another database"));
        }
        args["recordId"] = link["id"].clone();
        args["expectedUpdatedAt"] = link["updatedAt"].clone();
        args["patch"] = json!({"values":values});
        call("notes.databases.records.update", args)?
    };
    Ok(json!({"record":record(&r)}))
}
pub(super) fn execute(h: &Host, g: &WorkspaceId, n: &str, p: &Value, call: &Invoke) -> Result {
    let reference = || take(p, &["projectId", "noteId"]);
    let mut args = p.clone();
    match n {
        "note_get" => {
            let meta = call(
                "notes.get",
                take(p, &["projectId", "noteId", "includeBody"]),
            )?;
            let mut result = json!({"note":note(&meta)});
            if p["includeBody"] != false {
                let body = call("notes.body.get", reference())?;
                let text = body["markdown"].as_str().unwrap_or_default();
                if documents::projected(p) {
                    if body["state"] != "ok" {
                        return Err(conflict("Note body unavailable"));
                    }
                    return documents::read(p, &meta, text, "body_hash", &body["hash"]);
                }
                if html::source(text).is_some() {
                    result["body_md"] = json!(html::preview(text));
                    result["note"]["content_format"] = json!("html");
                    result["note"]["is_projection"] = json!(true);
                    result["note"]["body_hash"] = body["hash"].clone();
                } else {
                    result["body_md"] = body["markdown"].clone();
                }
                result["body_hash"] = body["hash"].clone();
                result["body_state"] = body["state"].clone();
            } else if documents::projected(p) {
                let empty = if meta["contentFormat"] == "html" {
                    html::PREFIX
                } else {
                    ""
                };
                return documents::read(p, &meta, empty, "body_hash", &meta["fileHash"]);
            }
            if result["note"]["content_format"] == "html" {
                result["content_format"] = json!("html");
                result["is_projection"] = json!(true);
            }
            let files = call("notes.attachments.list", reference())?;
            result["attachments"]=json!(files.as_array().into_iter().flatten().map(|v|{
                let path=v["relativePath"].as_str().unwrap_or_default();let rel=path.split('/').skip(2).collect::<Vec<_>>().join("/");
                json!({"path":path,"markdown_path":format!("../{rel}"),"mime":v["contentType"],"sha256":v["sha256"],"bytes":v["bytes"]})
            }).collect::<Vec<_>>());
            Ok(result)
        }
        "note_create" => {
            if let Some(body) = documents::body(p, "bodyMd", "bodyHtml", None)? {
                args = drop_keys(p, documents::OPTIONS);
                args["bodyMd"] = Value::String(body);
            }
            if let Some(info) = p.get("lecture") {
                if args.get("bodyMd").is_none() {
                    let mut body = String::new();
                    for (k, title) in [
                        ("course", "Course"),
                        ("session", "Session"),
                        ("date", "Date"),
                        ("topic", "Topic"),
                    ] {
                        body.push_str(&format!("- {title}: {}\n", required(info, k)?))
                    }
                    if let Some(id) = info["handoutPaperId"].as_str() {
                        body.push_str(&format!("- [Handout](ros://paper/{id}#page=1)\n"))
                    }
                    body.push_str("\n## Concepts\n\n## Derivations\n\n## Examples\n\n## Questions\n\n## Recap\n");
                    args["bodyMd"] = json!(body)
                }
            }
            let created = call("notes.create", args)?;
            if p.get("bodyHtml").is_some() {
                return Ok(
                    json!({"note":{"note_id":created["id"],"title":created["title"],"content_format":"html","body_hash":created["fileHash"],"updated_at":created["updatedAt"]}}),
                );
            }
            Ok(json!({"note":note(&created)}))
        }
        "note_block_anchor" | "note_question_convert" => anchor(p, call),
        "note_course_record_upsert" => sync_course(p, call),
        "note_update_title" | "note_update_meta" => Ok(
            json!({"note":note(&call("notes.updateMeta",patch(p,&["projectId","noteId","expectedUpdatedAt"]))?)}),
        ),
        "note_save_body" => {
            let old = call("notes.body.get", reference())?;
            let current = old["markdown"].as_str().unwrap_or_default();
            let is_html = html::source(current).is_some()
                || p.get("bodyHtml").is_some()
                || p.get("edits").is_some();
            if is_html
                && (old["state"] != "ok"
                    || old["hash"] != p["expectedHash"]
                    || !p["expectedHash"].is_string())
            {
                return Err(conflict("Note body changed or unavailable")
                    .detail("current_hash", old["hash"].clone()));
            }
            let body = documents::body(p, "bodyMd", "bodyHtml", Some(current))?
                .ok_or_else(|| invalid("Missing note body"))?;
            let mut save = reference();
            save["markdown"] = Value::String(body);
            save["baseHash"] = p["expectedHash"].clone();
            let v = call("notes.saveBody", save)?;
            if is_html {
                let format = if p.get("bodyMd").is_some() {
                    "markdown"
                } else {
                    "html"
                };
                return Ok(
                    json!({"note":{"note_id":p["noteId"],"content_format":format,"body_hash":v["fileHash"],"updated_at":v["savedAt"]},"body_hash":v["fileHash"]}),
                );
            }
            Ok(json!({"note":note(&call("notes.get",reference())?),"body_hash":v["fileHash"]}))
        }
        "note_delete" => call("notes.delete", args),
        "note_linked_record" | "note_promote" => Ok(
            json!({"record":record(&call(if n=="note_promote"{"notes.promote"}else{"notes.linkedRecord"},args)?)}),
        ),
        "database_list" => {
            Ok(json!({"databases":views(&call("notes.databases.list",args)?,database)}))
        }
        "database_get" | "database_create" | "note_course_database_create" => {
            if n == "note_course_database_create" {
                let mut fields = vec![json!({"name":"Title","type":"text","role":"title"})];
                fields.extend(COURSE.map(|(name, typ)| json!({"name":name,"type":typ})));
                args["fields"] = json!(fields)
            }
            let db = call(
                if n == "database_get" {
                    "notes.databases.get"
                } else {
                    "notes.databases.create"
                },
                args,
            )?;
            let mut ids = json!({"projectId":p["projectId"],"databaseId":db["id"]});
            let fields = call("notes.databases.fields.list", ids.clone())?;
            let mut result = json!({"database":database(&db),"fields":views(&fields,field)});
            if n == "database_get" {
                ids["limit"] = json!(1);
                result["record_count"] = call("notes.databases.records.list", ids)?["total"].clone()
            }
            if n == "note_course_database_create" {
                let mut mapping = json!({});
                for f in fields
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| v["role"] != "title")
                {
                    mapping[required(f, "name")?] = f["id"].clone()
                }
                result["mapping"] = mapping;
            }
            Ok(result)
        }
        "database_update" => {
            Ok(json!({"database":database(&call("notes.databases.update",args)?)}))
        }
        "database_delete" => call("notes.databases.delete", args),
        "database_field_delete" => call("notes.databases.fields.delete", args),
        "database_field_create" | "database_field_update" => {
            let mut args = patch(
                p,
                &["projectId", "databaseId", "fieldId", "expectedUpdatedAt"],
            );
            let channel = if n == "database_field_create" {
                args = remap(&args, &[("patch", "field")]);
                "notes.databases.fields.create"
            } else {
                "notes.databases.fields.update"
            };
            Ok(json!({"field":field(&call(channel,args)?)}))
        }
        "note_list" | "record_list" => {
            let start = offset(&p["cursor"])?;
            args = drop_keys(p, &["cursor", "sort"]);
            args["offset"] = json!(start);
            if n == "note_list" && p["view"] == "summary" {
                documents::limit_summaries(&mut args);
            }
            if let Some(sort) = p["sort"].as_array() {
                let mut sorts = vec![];
                for key in sort {
                    let field = key["fieldId"]
                        .as_str()
                        .or_else(|| key["field"].as_str())
                        .ok_or_else(|| invalid("Missing sort field"))?;
                    sorts.push(json!({"field":field,"direction":if key["desc"]==true||key["direction"]=="desc"{"desc"}else{"asc"}}))
                }
                args["sorts"] = json!(sorts)
            }
            let page = call(
                if n == "note_list" {
                    "notes.list"
                } else {
                    "notes.databases.records.list"
                },
                args,
            )?;
            let mut items = views(&page["items"], if n == "note_list" { note } else { record });
            if n == "note_list" && p["view"] == "summary" {
                for item in &mut items {
                    *item = take(
                        item,
                        &[
                            "note_id",
                            "title",
                            "kind",
                            "content_format",
                            "is_projection",
                            "preview",
                            "body_hash",
                            "updated_at",
                        ],
                    );
                    item["title"] = documents::summary_text(&item["title"]);
                    if item["preview"].is_string() {
                        item["preview"] = documents::summary_text(&item["preview"]);
                    }
                    if item["content_format"].is_null() {
                        item["content_format"] = json!("markdown");
                    }
                }
            }
            Ok(
                json!({"items":items,"next_cursor":next(start,items.len(),page["total"].as_u64().unwrap_or(0))}),
            )
        }
        "record_create" => {
            let v = call("notes.databases.records.create", args)?;
            Ok(json!({"record":record(&v),"note_id":v["noteId"]}))
        }
        "record_update" | "record_get" | "record_delete" => {
            h.session
                .ensure_generation(g)
                .map_err(|e| to_app_error(&e))?;
            let db = project(&h.session, required(p, "projectId")?, n != "record_get")?;
            let id = required(p, "recordId")?;
            args["databaseId"] = json!(with(&db, |c| c.query_row(
                "SELECT database_id FROM db_records WHERE id=?1 AND deleted_at IS NULL",
                [id],
                |r| r.get::<_, String>(0)
            ))?);
            if n == "record_delete" {
                return call("notes.databases.records.delete", args);
            }
            if n == "record_update" {
                let v = call(
                    "notes.databases.records.update",
                    patch(
                        &args,
                        &["projectId", "databaseId", "recordId", "expectedUpdatedAt"],
                    ),
                )?;
                return Ok(json!({"record":record(&v)}));
            }
            let v = call("notes.databases.records.get", args)?;
            Ok(json!({"record":record(&v),"values":v["data"],"note_id":v["noteId"]}))
        }
        _ => Err(missing("Unknown note operation")),
    }
}
