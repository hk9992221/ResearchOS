use super::*;
fn map(v: &Value, fun: fn(&Value) -> Value) -> Value {
    Value::Array(v.as_array().into_iter().flatten().map(fun).collect())
}
fn idea(v: &Value) -> Value {
    remap(
        &output(v),
        &[("id", "idea_id"), ("description", "description_md")],
    )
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
        "idea_list" => "ideas.list",
        "idea_create" => "ideas.create",
        "idea_get" => "ideas.get",
        "idea_delete" => "ideas.delete",
        "idea_history" => "ideas.history",
        "idea_change_status" => "ideas.changeStatus",
        "idea_derive" => {
            args = remap(p, &[("parentId", "parentIdeaId")]);
            "ideas.derive"
        }
        "idea_update" => {
            args = patch(p, &["projectId", "ideaId", "expectedUpdatedAt"]);
            "ideas.update"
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
    Ok(match n {
        "idea_get" => {
            let evidence_page = call(
                "ideas.evidence.list",
                json!({"projectId":p["projectId"],"ideaId":p["ideaId"],"limit":200}),
            )?;
            json!({"idea":idea(&drop_keys(&v,&["history","relations"])),"summary":v["evidence"],"evidence":map(&evidence_page["items"],evidence),"relations":output(&v["relations"]),"history":output(&v["history"])})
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
