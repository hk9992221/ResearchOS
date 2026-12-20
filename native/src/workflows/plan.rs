//! Retries reuse the application stored against the exact draft version.
//! Task edits share the same transaction and event queue as confirmation.
use super::*;
fn changed() -> AppError {
    conflict("计划已变更，请刷新后再确认").detail("reason", "weekly.plan_conflict")
}
pub(super) fn previous(p: &Project, k: &str, input: &Value) -> Result<Option<Value>> {
    let Some(entry) = find(
        p.db,
        "SELECT request,result FROM weekly_plan_applications WHERE report_id=? AND version=?",
        [k, req(input, "expectedUpdatedAt")?],
    )?
    else {
        return Ok(None);
    };
    if &parse(&entry, "request", Value::Null) != input {
        return Err(changed());
    }
    Ok(Some(parse(&entry, "result", Value::Null)))
}
pub(super) fn review(p: &Project, r: &Value) -> Result {
    let start = req(r, "periodStart")?;
    let week = digest::week(kanban::date(start)?);
    let entry=find(p.db,"SELECT meta FROM weekly_reports WHERE status='confirmed' AND deleted_at IS NULL AND period_end<? AND json_valid(meta) AND json_extract(meta,'$.plan.targetWeek')=? ORDER BY period_end DESC,confirmed_at DESC LIMIT 1",[start,week.as_str()])?;
    let mut list = vec![];
    if let Some(entry) = entry {
        let meta = parse(&entry, "meta", Value::Null);
        for item in meta["plan"]["items"].as_array().into_iter().flatten() {
            let k = req(item, "taskId")?;
            let t=find(p.db,"SELECT t.week_plan,t.deleted_at,t.archived_at,t.completed_at,t.blocked,coalesce(c.is_done,0) done FROM tasks t LEFT JOIN task_columns c ON c.name=t.\"column\" WHERE t.id=?",[k])?.unwrap_or_default();
            let state = if t.is_null() || !t["deletedAt"].is_null() || !t["archivedAt"].is_null() {
                "removed"
            } else if t["done"] == 1 || !t["completedAt"].is_null() {
                "completed"
            } else if s(&t, "weekPlan") > week.as_str() {
                "carried"
            } else if t["blocked"] == 1 {
                "blocked"
            } else if t["weekPlan"].is_null() && item["origin"] != "deadline" {
                "removed"
            } else {
                "planned"
            };
            list.push(json!({"taskId":k,"title":item["title"],"originalWeek":item["originalWeek"],"targetWeek":week,"state":state}))
        }
    }
    Ok(json!(list))
}
pub(super) fn apply(p: &Project, r: &Value, d: &Value, input: &Value) -> Result {
    let k = req(r, "reportId")?;
    let target = digest::week(
        kanban::date(req(r, "periodEnd")?)?
            .succ_opt()
            .ok_or_else(|| invalid("periodEnd"))?,
    );
    if let Some(old) = previous(p, k, input)? {
        return Ok(old);
    }
    if input["targetWeek"] != target
        || input["expectedUpdatedAt"] != r["updatedAt"]
        || input["expectedHash"] != r["contentHash"]
    {
        return Err(changed());
    }
    let tasks = d["planned"].as_array().ok_or_else(changed)?;
    let mut selections = HashSet::new();
    for item in input["carryOver"]
        .as_array()
        .ok_or_else(|| invalid("carryOver"))?
    {
        let id = req(item, "taskId")?;
        if !selections.insert(id)
            || !tasks.iter().any(|t| {
                t["id"] == id
                    && t["origin"] == "carry_over"
                    && t["updatedAt"] == item["expectedUpdatedAt"]
            })
        {
            return Err(changed().detail("taskId", id));
        }
    }
    let mut items = vec![];
    for t in tasks {
        let id = req(t, "id")?;
        let selected = selections.contains(id);
        if selected {
            let moved = kanban::run(
                p,
                "kanban.tasks.update",
                &json!({"id":id,"expectedUpdatedAt":t["updatedAt"],"patch":{"weekPlan":target}}),
            )?;
            p.log("task",id,"status.changed",&format!("顺延任务 {}",s(t,"title")),json!({"old":{"weekPlan":t["weekPlan"],"column":moved["column"]},"new":{"weekPlan":target,"column":moved["column"]}}))?;
        }
        if selected || t["origin"] != "carry_over" {
            items.push(json!({"taskId":id,"title":t["title"],"origin":t["origin"],"originalWeek":t["weekPlan"],"applied":selected}))
        }
    }
    if let Some(new) = input.get("newTasks") {
        let prior = rows(
            p.db,
            "SELECT result FROM weekly_plan_applications WHERE report_id=?",
            [k],
        )?
        .into_iter()
        .map(|row| parse(&row, "result", Value::Null))
        .collect::<Vec<_>>();
        let mut ids = HashSet::new();
        for task in new.as_array().ok_or_else(|| invalid("newTasks"))? {
            let client = req(task, "clientId")?;
            if !ids.insert(client) {
                return Err(changed());
            }
            if let Some(old) = prior
                .iter()
                .flat_map(|x| x["items"].as_array().into_iter().flatten())
                .find(|x| x["clientId"] == client)
            {
                items.retain(|item| item["taskId"] != old["taskId"]);
                items.push(old.clone());
            } else {
                let added = kanban::run(
                    p,
                    "kanban.tasks.create",
                    &json!({"title":req(task,"title")?,"weekPlan":target}),
                )?;
                items.push(json!({"taskId":added["id"],"title":added["title"],"origin":"manual","originalWeek":null,"applied":true,"clientId":client}));
            }
        }
    }
    let snapshot = json!({"targetWeek":target,"items":items});
    p.db.execute(
        "INSERT INTO weekly_plan_applications(report_id,version,request,result) VALUES(?,?,?,?)",
        params![
            k,
            s(input, "expectedUpdatedAt"),
            input.to_string(),
            snapshot.to_string()
        ],
    )
    .sql()?;
    Ok(snapshot)
}
