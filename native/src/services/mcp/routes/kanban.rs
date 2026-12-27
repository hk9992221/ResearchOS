use super::*;
use crate::knowledge::html;
fn map(v: &Value, fun: fn(&Value) -> Value) -> Value {
    Value::Array(v.as_array().into_iter().flatten().map(fun).collect())
}
fn idea(v: &Value) -> Value {
    let mut view = remap(
        &output(v),
        &[("id", "idea_id"), ("description", "description_md")],
    );
    let text = v["description"].as_str().unwrap_or_default();
    if html::source(text).is_some() {
        view["description_md"] = json!(html::preview(text));
        view["content_format"] = json!("html");
        view["is_projection"] = json!(true);
    }
    view
}
fn evidence(v: &Value) -> Value {
    remap(&output(v), &[("id", "evidence_id")])
}
fn item(v: &Value) -> Value {
    remap(&output(v), &[("id", "item_id")])
}
fn task(v: &Value) -> Value {
    let mut obj = remap(
        &output(v),
        &[("id", "task_id"), ("column_info", "column_detail")],
    );
    if let Some(links) = v["links"].as_array() {
        obj["link_count"] = json!(links.len());
        obj["subtasks"] = map(&v["subtasks"], task);
        obj["checklist"] = map(&v["checklist"], item)
    }
    obj
}
pub(super) fn execute(n: &str, p: &Value, call: &Invoke) -> Result {
    let mut args = p.clone();
    let channel = match n {
        "idea_list" => {
            args = drop_keys(p, &["view"]);
            if p["view"] == "summary" {
                documents::limit_summaries(&mut args);
            }
            "ideas.list"
        }
        "idea_get" => {
            args = take(p, &["projectId", "ideaId"]);
            "ideas.get"
        }
        "idea_delete" => "ideas.delete",
        "idea_history" => "ideas.history",
        "idea_change_status" => "ideas.changeStatus",
        "idea_create" | "idea_derive" | "idea_update" => {
            args = drop_keys(p, documents::OPTIONS);
            let change = n == "idea_update"
                && ["description", "descriptionHtml", "edits"]
                    .iter()
                    .any(|k| p.get(k).is_some());
            let previous = if change {
                Some(call("ideas.get", take(p, &["projectId", "ideaId"]))?)
            } else {
                None
            };
            let old = previous
                .as_ref()
                .map(|v| v["description"].as_str().unwrap_or(""));
            if let Some(before) = &previous {
                let is_html = old.and_then(html::source).is_some()
                    || p.get("descriptionHtml").is_some()
                    || p.get("edits").is_some();
                if is_html
                    && (p["expectedUpdatedAt"] != before["updatedAt"]
                        || !p["expectedUpdatedAt"].is_string())
                {
                    return Err(conflict("Idea version required or changed")
                        .detail("current_updated_at", before["updatedAt"].clone()));
                }
                // A concurrent conversion cannot be overwritten by a legacy Markdown request.
                if p.get("expectedUpdatedAt").is_none() {
                    args["expectedUpdatedAt"] = before["updatedAt"].clone();
                }
            }
            if let Some(body) = documents::body(p, "description", "descriptionHtml", old)? {
                args["description"] = Value::String(body);
            }
            match n {
                "idea_update" => {
                    args = patch(&args, &["projectId", "ideaId", "expectedUpdatedAt"]);
                    "ideas.update"
                }
                "idea_derive" => {
                    args = remap(&args, &[("parentId", "parentIdeaId")]);
                    "ideas.derive"
                }
                _ => "ideas.create",
            }
        }
        "evidence_list" => "ideas.evidence.list",
        "evidence_get" => "ideas.evidence.get",
        "evidence_discard" => "ideas.evidence.discard",
        "evidence_confirm" => "ideas.evidence.confirm",
        "evidence_delete" => "ideas.evidence.delete",
        "evidence_extract" => "ideas.evidence.extract",
        "evidence_create" => {
            args = drop_keys(p, &["sourceType", "sourceId", "locator"]);
            args["source"] = json!({"type":required(p,"sourceType")?,"id":required(p,"sourceId")?});
            if let Some(l) = p.get("locator") {
                args["source"]["locator"] = l.clone()
            }
            "ideas.evidence.create"
        }
        "evidence_update" => {
            args = patch(p, &["projectId", "evidenceId", "expectedUpdatedAt"]);
            "ideas.evidence.update"
        }
        "kanban_suggest_tasks" => "kanban.suggestTasks",
        "task_create" => {
            args = remap(p, &[("columnId", "column"), ("parentId", "parentTaskId")]);
            "kanban.tasks.create"
        }
        "task_list" => {
            args = remap(
                p,
                &[("columnId", "column"), ("deadlineBefore", "deadlineTo")],
            );
            "kanban.tasks.list"
        }
        "task_get" | "task_update" | "task_move" | "task_archive" | "task_unarchive"
        | "task_delete" => {
            args = remap(p, &[("columnId", "column"), ("taskId", "id")]);
            match n {
                "task_get" => "kanban.tasks.get",
                "task_move" => "kanban.tasks.move",
                "task_delete" => "kanban.tasks.delete",
                "task_archive" => "kanban.tasks.archive",
                "task_unarchive" => "kanban.tasks.unarchive",
                _ => {
                    args = patch(&args, &["projectId", "id", "expectedUpdatedAt"]);
                    "kanban.tasks.update"
                }
            }
        }
        "column_create" => "kanban.columns.create",
        "column_list" => "kanban.columns.list",
        "column_move" => {
            args = remap(p, &[("toPosition", "position")]);
            "kanban.columns.move"
        }
        "column_rename" => {
            args = remap(p, &[("oldName", "name")]);
            "kanban.columns.rename"
        }
        "column_set_done" => {
            args = remap(p, &[("done", "isDone")]);
            "kanban.columns.setDone"
        }
        "column_delete" => "kanban.columns.delete",
        "checklist_add" => "kanban.checklist.add",
        "checklist_remove" => "kanban.checklist.remove",
        "checklist_set_done" => "kanban.checklist.setDone",
        "checklist_list" => "kanban.checklist.list",
        "checklist_update" => "kanban.checklist.update",
        "checklist_reorder" => {
            args = remap(p, &[("orderedIds", "itemIds")]);
            "kanban.checklist.reorder"
        }
        _ => return Err(missing("Unknown task operation")),
    };
    let v = call(channel, args)?;
    if n == "idea_get" && documents::projected(p) {
        return documents::read(
            p,
            &v,
            v["description"].as_str().unwrap_or(""),
            "updated_at",
            &v["updatedAt"],
        );
    }
    if matches!(n, "idea_create" | "idea_derive" | "idea_update")
        && (v["description"].as_str().and_then(html::source).is_some()
            || p.get("targetFormat").is_some())
    {
        return Ok(
            json!({"idea":{"idea_id":v["id"],"title":v["title"],"content_format":if p["targetFormat"]=="markdown"{"markdown"}else{"html"},"updated_at":v["updatedAt"]}}),
        );
    }
    Ok(match n {
        "idea_get" => {
            let evidence_page = call(
                "ideas.evidence.list",
                json!({"projectId":p["projectId"],"ideaId":p["ideaId"],"limit":200}),
            )?;
            json!({"idea":idea(&drop_keys(&v,&["history","relations"])),"summary":v["evidence"],"evidence":map(&evidence_page["items"],evidence),"relations":output(&v["relations"]),"history":output(&v["history"])})
        }
        "idea_list" if p["view"] == "summary" => {
            let items: Vec<_> = v["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    let text = row["description"].as_str().unwrap_or_default();
                    json!({
                        "idea_id":row["id"], "title":documents::summary_text(&row["title"]),
                        "status":row["status"], "updated_at": row["updatedAt"],
                        "preview":documents::summary_text(&json!(html::preview(text))),
                        "content_format":if html::source(text).is_some(){"html"}else{"markdown"},
                        "is_projection":true
                    })
                })
                .collect();
            json!({"items":items,"next_cursor":v["nextCursor"]})
        }
        "idea_list" | "evidence_list" => {
            json!({"items":map(&v["items"],if n=="idea_list"{idea}else{evidence}),"next_cursor":v["nextCursor"]})
        }
        "idea_history"
        | "idea_delete"
        | "evidence_delete"
        | "evidence_discard"
        | "evidence_confirm"
        | "task_delete"
        | "column_delete"
        | "kanban_suggest_tasks" => output(&v),
        "evidence_extract" => job(&v)?,
        "column_list" | "column_move" => json!({"columns":output(&v)}),
        "task_list" => {
            json!({"items":map(&v["items"],task),"next_cursor":v["nextCursor"],"total":v["total"]})
        }
        "task_get" => task(&v),
        "checklist_remove" => json!({"removed":v["deleted"]}),
        "checklist_reorder" | "checklist_list" => json!({"items":map(&v,item)}),
        _ if n.starts_with("task_") => json!({"task":task(&v)}),
        _ if n.starts_with("column_") => json!({"column":output(&v)}),
        _ if n.starts_with("checklist_") => json!({"item":item(&v)}),
        _ if n.starts_with("idea_") => json!({"idea":idea(&v)}),
        _ => json!({"evidence":evidence(&v)}),
    })
}
