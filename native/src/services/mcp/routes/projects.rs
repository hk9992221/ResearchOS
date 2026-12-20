use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
fn project_view(v: &Value) -> Value {
    output(&take(
        v,
        &[
            "id",
            "name",
            "summary",
            "goals",
            "focusMd",
            "status",
            "createdAt",
            "updatedAt",
            "archivedAt",
        ],
    ))
}
pub(super) fn trash_info(items: &Value) -> Result {
    let mut counts = json!({});
    let mut oldest: Option<&str> = None;
    for v in items
        .as_array()
        .ok_or_else(|| internal("Invalid trash list"))?
    {
        let key = required(v, "type")?;
        counts[key] = json!(counts[key].as_u64().unwrap_or(0) + 1);
        if let Some(at) = v["deletedAt"].as_str() {
            oldest = Some(oldest.map_or(at, |s| s.min(at)))
        }
    }
    Ok(json!({"counts":counts,"oldest_deleted_at":oldest}))
}
pub(super) fn cursor(v: &Value) -> Result<usize> {
    if v.is_null() || v == "" {
        return Ok(0);
    }
    v.as_str()
        .and_then(|s| B64.decode(s).ok())
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.strip_prefix("o:")?.parse::<usize>().ok())
        .ok_or_else(|| invalid("Invalid page cursor"))
}
fn lineage(tree: &Value) -> Value {
    fn branch(node: &Value) -> Value {
        let mut result = remap(
            &output(&drop_keys(node, &["children", "createdAt", "updatedAt"])),
            &[("id", "idea_id")],
        );
        result["children"] = Value::Array(
            node["children"]
                .as_array()
                .into_iter()
                .flatten()
                .map(branch)
                .collect(),
        );
        result
    }
    json!({"roots":tree["roots"].as_array().into_iter().flatten().map(branch).collect::<Vec<_>>()})
}
fn provenance(p: &Value, call: &Invoke) -> Result {
    let report = call("project.provenance", remap(p, &[("until", "to")]))?;
    if p["format"] == "markdown" {
        return Ok(output(&take(
            &report,
            &["projectId", "nodeCount", "markdown"],
        )));
    }
    let sections = report["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let mut item = take(s, &["key", "label", "at"]);
            item["node_ids"] = Value::Array(
                s["nodes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|n| n["id"].clone())
                    .collect(),
            );
            item
        })
        .collect::<Vec<_>>();
    let nodes = report["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| remap(&output(n), &[("id", "node_id")]))
        .collect::<Vec<_>>();
    let mut view = json!({"project_id":report["projectId"],"project_name":report["projectName"],"generated_at":report["generatedAt"],
        "node_count":report["nodeCount"],"from":report["from"],"until":report["to"],"granularity":p["granularity"].as_str().unwrap_or("week"),
        "sections":sections,"nodes":nodes,"lineage":lineage(&report["lineage"])});
    if !report["focusIdeaId"].is_null() {
        view["focused_lineage"] = lineage(&report["focusedLineage"])
    }
    Ok(view)
}
fn projects(p: &Value, call: &Invoke) -> Result {
    let start = cursor(&p["cursor"])?;
    let limit = p["limit"].as_u64().unwrap_or(50) as usize;
    let mut args = json!({"includeArchived":p["status"]!="active"});
    if let Some(q) = p.get("q") {
        args["query"] = q.clone()
    }
    let data = call("project.list", args)?;
    let items: Vec<_> = data
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| p["status"].is_null() || p["status"] == v["status"])
        .skip(start)
        .take(limit + 1)
        .map(project_view)
        .collect();
    let mut result = json!({"items":items.iter().take(limit).collect::<Vec<_>>()});
    if items.len() > limit {
        result["next_cursor"] = json!(B64.encode(format!("o:{}", start + limit)))
    }
    Ok(result)
}
impl Host {
    pub(super) fn project_tools(
        &self,
        g: &WorkspaceId,
        n: &str,
        p: &Value,
        call: &Invoke,
    ) -> Result {
        let pid = &p["projectId"];
        let key = || json!({"id":pid});
        match n {
            "project_list" => projects(p, call),
            "project_create" => {
                Ok(json!({"project":project_view(&call("project.create",p.clone())?)}))
            }
            "project_update" => {
                let mut args = take(p, &["expectedUpdatedAt"]);
                args["id"] = pid.clone();
                args["patch"] = take(p, &["name", "summary", "goals", "focusMd"]);
                Ok(json!({"project":project_view(&call("project.update",args)?)}))
            }
            "project_archive" | "project_unarchive" => Ok(
                json!({"project":project_view(&call(if n=="project_archive"{"project.archive"}else{"project.unarchive"},key())?)}),
            ),
            "project_get" => {
                let project = call("project.get", key())?;
                let stats = call("project.stats", key());
                let (status, counts) = match stats {
                    Ok(v) => ("ok", output(&v)),
                    Err(e)
                        if matches!(
                            e.code(),
                            ErrorCode::NotFound | ErrorCode::WorkspaceCorrupt
                        ) =>
                    {
                        ("missing", Value::Null)
                    }
                    Err(e) => return Err(e),
                };
                Ok(json!({"project":project_view(&project),"counts":counts,"dir_status":status}))
            }
            "project_overview" => call("project.overview", p.clone()),
            "project_readiness_check" => call("project.readiness", p.clone()),
            "project_task_suggestions" => {
                Ok(json!({"items":call("project.taskSuggestions",p.clone())?}))
            }
            "project_provenance" => provenance(p, call),
            "entity_context" => Ok(
                json!({"project_id":pid,"entity_type":p["entityType"],"entity_id":p["entityId"],"context":call("project.context",p.clone())?}),
            ),
            "activity_list" => {
                let mut filter = remap(
                    &take(p, &["since", "until", "eventTypes", "limit", "cursor"]),
                    &[("since", "from"), ("until", "to")],
                );
                if let Some(actor) = p.get("actor") {
                    filter["actors"] = json!([actor])
                }
                if let Some(kind) = p.get("entityType") {
                    filter["entityTypes"] = json!([kind])
                }
                let mut page = call("project.activity", json!({"projectId":pid,"filter":filter}))?;
                if let Some(id) = p.get("entityId") {
                    if let Some(rows) = page["items"].as_array_mut() {
                        rows.retain(|r| r["entityId"] == *id)
                    }
                }
                Ok(output(&page))
            }
            "trash_list" => {
                let all = pid.as_str().map_or(true, str::is_empty);
                let ids = if all {
                    let rows = call("project.list", json!({"includeArchived":true}))?;
                    let mut keys: Vec<String> = rows
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|row| row["id"].as_str().map(str::to_string))
                        .collect();
                    keys.sort();
                    keys
                } else {
                    vec![required(p, "projectId")?.to_string()]
                };
                let mut items = Vec::new();
                for id in ids {
                    let page = match call("trash.list", json!({"projectId":id})) {
                        Ok(value) => value,
                        Err(e)
                            if all
                                && matches!(
                                    e.code(),
                                    ErrorCode::NotFound | ErrorCode::WorkspaceCorrupt
                                ) =>
                        {
                            continue
                        }
                        Err(e) => return Err(e),
                    };
                    for row in page.as_array().into_iter().flatten() {
                        items.push(json!({"project_id":id,"entity_type":row["type"],"entity_id":row["id"],"title":row["title"],"deleted_at":row["deletedAt"]}))
                    }
                }
                Ok(json!({"items":items}))
            }
            "trash_restore" => {
                let v = call(
                    "trash.restore",
                    json!({"projectId":pid,"items":[{"id":p["entityId"],"type":p["entityType"]}]}),
                )?;
                Ok(json!({"restored":v["restored"].as_u64().unwrap_or(0)>0}))
            }
            "trash_empty_preview" | "trash_empty" => {
                let args = json!({"projectId":pid});
                let info = trash_info(&call("trash.list", args.clone())?)?;
                if n == "trash_empty_preview" {
                    return Ok(info);
                }
                if info["counts"] != p["expectedCounts"] {
                    return Err(conflict("Trash contents changed"));
                }
                let plan = call("trash.empty.plan", args)?;
                call("trash.empty.confirm", take(&plan, &["token"]))
            }
            _ => self.business(g, n, p, call),
        }
    }
}
