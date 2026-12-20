use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{NaiveDate, Weekday};

const PRIORITIES: &[&str] = &["high", "medium", "low", "none"];
const KINDS: &[&str] = &["backlog", "todo", "in_progress", "review", "done", "custom"];
const DEFAULTS: &[&str] = &["Backlog", "Todo", "In Progress", "Review", "Done"];

pub(super) fn read(c: &str) -> bool {
    c.ends_with(".list") || c.starts_with("kanban.views.") || c == "kanban.tasks.get"
}
pub(super) fn run(p: &Project, c: &str, v: &Value) -> Result {
    let mut cols = columns(p)?;
    if cols.is_empty() {
        let at = now();
        for (i, name) in DEFAULTS.iter().enumerate() {
            let pos = (i + 1) * 1024;
            if p.meta["status"] != "archived" {
                p.db.execute("INSERT INTO task_columns(name,kind,is_done,position,created_at,updated_at) VALUES(?,?,?,?,?,?)",params![name,KINDS[i],i==4,pos,at,at]).sql()?;
            }
            cols.push(json!({"name":name,"kind":KINDS[i],"isDone":i==4,"position":pos}))
        }
    }
    match c{
 "kanban.columns.list"=>Ok(json!(cols)),
 "kanban.labels.list"=>Ok(json!(rows(p.db,"SELECT x.value label,count(*) count FROM tasks t,json_each(CASE WHEN json_valid(t.labels) THEN t.labels ELSE '[]' END) x WHERE deleted_at IS NULL AND archived_at IS NULL AND x.type='text' GROUP BY x.value ORDER BY count DESC,label",[])?)),
 "kanban.tasks.create"=>create(p,v,&cols),
 "kanban.tasks.list"=>list(p,c,v,&cols),
 "kanban.tasks.get"=>{
 let key=req(v,"id")?;let mut out=task(p,key)?;
 out["columnInfo"]=column(&cols,s(&out,"column")).cloned().unwrap_or_else(|_|json!({"name":out["column"],"kind":"custom","isDone":false,"position":0}));
 out["subtasks"]=list(p,"kanban.tasks.list",&json!({"parentId":key,"limit":100}),&cols)?["items"].take();
 out["checklist"]=json!(items(p,key)?);out["links"]=json!(links(p,key)?);
 Ok(out)
 }
 _ if c.starts_with("kanban.views.")=>list(p,c,v,&cols),
 _ if c.starts_with("kanban.columns.")=>edit_column(p,c,v,&cols),
 _ if c.starts_with("kanban.checklist.")=>checklist(p,c,v),
 _ if c.starts_with("kanban.links.")=>edit_link(p,c,v),
 _=>edit(p,c,v,&cols)
 }
}
fn columns(p: &Project) -> Result<Vec<Value>> {
    let mut rows = rows(
        p.db,
        "SELECT name,kind,is_done,position FROM task_columns ORDER BY position,name",
        [],
    )?;
    for row in &mut rows {
        row["isDone"] = json!(row["isDone"] == 1)
    }
    Ok(rows)
}
fn column<'a>(cols: &'a [Value], name: &str) -> Result<&'a Value> {
    cols.iter()
        .find(|col| col["name"] == name)
        .ok_or_else(|| missing("column"))
}
fn default_col(cols: &[Value]) -> &str {
    s(
        cols.iter()
            .find(|c| c["isDone"] == false)
            .unwrap_or(&cols[0]),
        "name",
    )
}
fn edit_column(p: &Project, c: &str, v: &Value, cols: &[Value]) -> Result {
    let name = bounded(req(v, "name")?, 40)?;
    let now = now();
    let mut names: Vec<_> = cols.iter().map(|x| s(x, "name")).collect();
    let mut result = name;
    let mut renumber = false;
    if c == "kanban.columns.create" {
        let kind = choice(v["kind"].as_str().unwrap_or("custom"), KINDS)?;
        if names.contains(&name) {
            return Err(invalid("duplicate column name"));
        }
        let pos = if let Some(after) = v.get("after") {
            names
                .iter()
                .position(|x| after == *x)
                .ok_or_else(|| missing("column"))?
                + 1
        } else {
            names.len()
        };
        names.insert(pos, name);
        renumber = true;
        p.db.execute("INSERT INTO task_columns(name,kind,is_done,position,created_at,updated_at) VALUES(?,?,?,0,?,?)",params![name,kind,flag(v,"isDone")?,now,now]).sql()?;
    } else {
        let col = column(cols, name)?;
        let last =
            col["isDone"] == true && cols.iter().filter(|x| x["isDone"] == true).count() == 1;
        match c {
            "kanban.columns.rename" => {
                let new = bounded(req(v, "newName")?, 40)?;
                if names.contains(&new) {
                    return Err(invalid("duplicate column name"));
                }
                p.db.execute(
                    "UPDATE tasks SET \"column\"=? WHERE \"column\"=?",
                    [new, name],
                )
                .sql()?;
                p.db.execute(
                    "UPDATE task_columns SET name=?,updated_at=? WHERE name=?",
                    params![new, now, name],
                )
                .sql()?;
                result = new
            }
            "kanban.columns.move" => {
                names.retain(|&x| x != name);
                let pos = v["position"]
                    .as_i64()
                    .ok_or_else(|| invalid("position"))?
                    .clamp(0, names.len() as i64);
                names.insert(pos as usize, name);
                renumber = true;
            }
            "kanban.columns.setDone" => {
                let done = v["isDone"].as_bool().ok_or_else(|| invalid("isDone"))?;
                if last && !done {
                    return Err(invalid("at least one done column is required"));
                }
                p.db.execute(
                    "UPDATE task_columns SET is_done=?,updated_at=? WHERE name=?",
                    params![done, now, name],
                )
                .sql()?;
            }
            "kanban.columns.delete" => {
                if last || cols.len() == 1 {
                    return Err(invalid("cannot delete the last done column"));
                }
                let dest = opt(v, "migrateTo")?.trim();
                let movers=rows(p.db,"SELECT id,parent_task_id FROM tasks WHERE \"column\"=? AND deleted_at IS NULL ORDER BY sort_order,id",[name])?;
                if name == dest || (!movers.is_empty() && dest.is_empty()) {
                    return Err(invalid("migrateTo"));
                }
                if !dest.is_empty() {
                    column(cols, dest)?;
                }
                for t in &movers {
                    let pos = next(p, dest, t["parentTaskId"].as_str())?;
                    p.db.execute(
                        "UPDATE tasks SET \"column\"=?,sort_order=? WHERE id=?",
                        params![dest, pos, s(t, "id")],
                    )
                    .sql()?;
                }
                p.db.execute("DELETE FROM task_columns WHERE name=?", [name])
                    .sql()?;
                return Ok(json!({"deleted":true,"movedTasks":movers.len()}));
            }
            _ => return Err(missing(c)),
        }
    }
    if renumber {
        for (i, n) in names.iter().enumerate() {
            p.db.execute(
                "UPDATE task_columns SET position=?,updated_at=? WHERE name=?",
                params![(i + 1) * 1024, now, n],
            )
            .sql()?;
        }
    }
    let fresh = columns(p)?;
    if c == "kanban.columns.move" {
        Ok(json!(fresh))
    } else {
        column(&fresh, result).cloned()
    }
}
fn next(p: &Project, name: &str, parent: Option<&str>) -> Result<i64> {
    count(p.db,"SELECT coalesce(max(sort_order),0)+1024 FROM tasks WHERE \"column\"=? AND parent_task_id IS ? AND deleted_at IS NULL",params![name,parent])
}
fn map_task(mut t: Value) -> Value {
    t["blocked"] = json!(t["blocked"] == 1);
    if t["blocked"] == true {
        t["blockedInfo"] = parse(&t, "blockedInfo", json!({}))
    } else {
        remove(&mut t, "blockedInfo")
    }
    t["labels"] = parse(&t, "labels", json!([]));
    if !PRIORITIES.contains(&s(&t, "priority")) {
        t["priority"] = json!("none")
    }
    t
}
fn task(p: &Project, key: &str) -> Result {
    one(p.db, "SELECT * FROM tasks WHERE id=?", [key], "task").map(map_task)
}
fn gate(p: &Project, key: &str) -> Result {
    let t = task(p, key)?;
    if !t["deletedAt"].is_null() {
        return Err(missing("task"));
    }
    if !t["archivedAt"].is_null() {
        return Err(conflict("task is archived"));
    }
    if parent_archived(p, &t)? {
        return Err(conflict("parent task is archived"));
    }
    Ok(t)
}
fn parent_archived(p: &Project, t: &Value) -> Result<bool> {
    Ok(count(
        p.db,
        "SELECT count(*) FROM tasks WHERE id=? AND archived_at IS NOT NULL",
        [s(t, "parentTaskId")],
    )? > 0)
}
pub(super) fn date(text: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .filter(|d| d.to_string() == text)
        .ok_or_else(|| invalid("invalid calendar date"))
}
pub(super) fn week(text: &str) -> Result<NaiveDate> {
    let (y, w) = text.split_once("-W").ok_or_else(|| invalid("weekPlan"))?;
    if y.len() != 4 || w.len() != 2 || !y.bytes().chain(w.bytes()).all(|b| b.is_ascii_digit()) {
        return Err(invalid("weekPlan"));
    }
    NaiveDate::from_isoywd_opt(
        y.parse().map_err(|_| invalid("year"))?,
        w.parse().map_err(|_| invalid("week"))?,
        Weekday::Mon,
    )
    .ok_or_else(|| invalid("invalid ISO week"))
}
fn nullable<'a>(v: &'a Value, k: &str) -> Result<Option<&'a str>> {
    if v[k].is_null() || v[k] == "" {
        return Ok(None);
    }
    let text = req(v, k)?;
    if k == "weekPlan" {
        week(text)?;
    } else {
        date(text)?;
    }
    Ok(Some(text))
}
fn labels(v: &Value) -> Result<String> {
    let mut out = vec![];
    for label in texts(v, "labels")? {
        let name = bounded(label.trim(), 32)?;
        if name.is_empty() {
            return Err(invalid("empty label"));
        }
        if !out.contains(&name) {
            out.push(name)
        }
    }
    if out.len() > 20 {
        return Err(invalid("too many labels"));
    }
    Ok(json!(out).to_string())
}
fn create(p: &Project, v: &Value, cols: &[Value]) -> Result {
    let title = bounded(req(v, "title")?, 200)?;
    let target = opt(v, "column")?;
    let name = if target.is_empty() {
        default_col(cols)
    } else {
        target
    };
    let col = column(cols, name)?;
    let desc = bounded(opt(v, "descriptionMd")?, 100000)?;
    let priority = choice(v["priority"].as_str().unwrap_or("none"), PRIORITIES)?;
    let parent = v["parentTaskId"].as_str();
    if let Some(parent) = parent {
        if count(p.db,"SELECT count(*) FROM tasks WHERE id=? AND deleted_at IS NULL AND archived_at IS NULL AND parent_task_id IS NULL",[parent])?!=1{return Err(invalid("invalid parent task"))}
        if count(
            p.db,
            "SELECT count(*) FROM tasks WHERE parent_task_id=? AND deleted_at IS NULL",
            [parent],
        )? >= 100
        {
            return Err(invalid("subtask limit"));
        }
    }
    if count(
        p.db,
        "SELECT count(*) FROM tasks WHERE deleted_at IS NULL AND archived_at IS NULL",
        [],
    )? >= 10000
    {
        return Err(AppError::new(ErrorCode::LimitExceeded, "active task limit"));
    }
    let key = id();
    let at = now();
    let sort = next(p, name, parent)?;
    p.db.execute("INSERT INTO tasks(id,title,\"column\",parent_task_id,description_md,priority,deadline,labels,week_plan,sort_order,completed_at,created_at,updated_at) VALUES(?,?,?,?,?,nullif(?,'none'),?,?,?,?,?,?,?)",params![key,title,name,parent,desc,priority,nullable(v,"deadline")?,labels(v)?,nullable(v,"weekPlan")?,sort,(col["isDone"]==true).then_some(&at),at,at]).sql()?;
    p.log(
        "task",
        &key,
        "entity.created",
        &format!("创建任务「{title}」"),
        json!({"new":{"title":title,"column":name,"is_done":col["isDone"]}}),
    )?;
    task(p, &key)
}

fn placement(p: &Project, table: &str, domain: Vec<Value>, v: &Value) -> Result<i64> {
    let before = s(v, "beforeId");
    let after = s(v, "afterId");
    if !before.is_empty() && !after.is_empty() {
        return Err(invalid("beforeId and afterId are mutually exclusive"));
    }
    let anchor = if before.is_empty() { after } else { before };
    let idx = if anchor.is_empty() {
        domain.len()
    } else {
        domain
            .iter()
            .position(|a| a["id"] == anchor)
            .ok_or_else(|| {
                invalid("anchor outside the column or parent")
                    .detail("reason", "anchor-outside-parent-domain")
            })?
            + usize::from(before.is_empty())
    };
    let mut order = domain
        .iter()
        .map(|a| a["sortOrder"].as_i64().unwrap_or_default());
    let left = idx.checked_sub(1).and_then(|i| order.nth(i));
    let right = domain.get(idx).and_then(|a| a["sortOrder"].as_i64());
    match (left, right) {
        (None, None) => Ok(1024),
        (None, Some(r)) => Ok(r - 1024),
        (Some(l), None) => Ok(l + 1024),
        (Some(l), Some(r)) if r - l > 1 => Ok(l + (r - l) / 2),
        _ => {
            for (i, slot) in domain.iter().enumerate() {
                p.db.execute(
                    &format!("UPDATE {table} SET sort_order=? WHERE id=?"),
                    params![(i + 1 + usize::from(i >= idx)) * 1024, s(slot, "id")],
                )
                .sql()?;
            }
            Ok((idx as i64 + 1) * 1024)
        }
    }
}
fn move_task(p: &Project, t: &Value, dest: &str, v: &Value, cols: &[Value]) -> Result {
    let key = s(t, "id");
    let from = s(t, "column");
    let to = column(cols, dest)?;
    let was_done = column(cols, from).is_ok_and(|x| x["isDone"] == true);
    let done = to["isDone"] == true;
    let domain=rows(p.db,"SELECT id,sort_order FROM tasks WHERE \"column\"=? AND parent_task_id IS ? AND deleted_at IS NULL AND id<>? ORDER BY sort_order,id",params![dest,t["parentTaskId"].as_str(),key])?;
    let order = placement(p, "tasks", domain, v)?;
    let at = now_after(t);
    let completed = if done != was_done {
        done.then_some(at.as_str())
    } else {
        t["completedAt"].as_str()
    };
    p.db.execute(
        "UPDATE tasks SET \"column\"=?,sort_order=?,updated_at=?,completed_at=? WHERE id=?",
        params![dest, order, at, completed, key],
    )
    .sql()?;
    if from != dest {
        p.log("task",key,"status.changed",&format!("「{}」：{from} → {dest}",s(t,"title")),json!({"old":{"column":from,"column_name":from,"is_done":was_done},"new":{"column":dest,"column_name":dest,"is_done":done,"completed_at":completed,"title":t["title"]}}))?
    } else {
        p.changed("task", key, "updated")?
    }
    task(p, key)
}
fn edit(p: &Project, c: &str, v: &Value, cols: &[Value]) -> Result {
    let key = req(v, "id")?;
    let old = task(p, key)?;
    if matches!(c, "kanban.tasks.delete" | "kanban.tasks.restore") {
        let del = c == "kanban.tasks.delete";
        if old["deletedAt"].is_null() != del {
            return Ok(if del { json!({"deleted":false}) } else { old });
        }
        if !del
            && old["parentTaskId"].is_string()
            && count(
                p.db,
                "SELECT count(*) FROM tasks WHERE id=? AND deleted_at IS NULL",
                [s(&old, "parentTaskId")],
            )? == 0
        {
            return Err(invalid("parent is deleted"));
        }
        let at = del.then(now);
        for child in rows(p.db,"SELECT id,title FROM tasks WHERE (id=?1 OR parent_task_id=?1) AND (deleted_at IS NULL)=?2 ORDER BY sort_order,id",params![key,del])?{
 p.db.execute("UPDATE tasks SET deleted_at=? WHERE id=?",params![at,s(&child,"id")]).sql()?;
 p.log("task",s(&child,"id"),if del{"entity.deleted"}else{"entity.restored"},s(&child,"title"),json!({}))?;
 }
        return if del {
            Ok(json!({"deleted":true}))
        } else {
            task(p, key)
        };
    }
    if matches!(c, "kanban.tasks.archive" | "kanban.tasks.unarchive") {
        if !old["deletedAt"].is_null() {
            return Err(missing("task"));
        }
        let archive = c == "kanban.tasks.archive";
        if old["archivedAt"].is_null() != archive {
            return Ok(old);
        }
        if archive && parent_archived(p, &old)? {
            return Err(conflict("parent is archived"));
        }
        let at = now_after(&old);
        p.db.execute(
            "UPDATE tasks SET archived_at=?,updated_at=? WHERE id=?",
            params![archive.then_some(&at), at, key],
        )
        .sql()?;
        p.log(
            "task",
            key,
            "status.changed",
            if archive {
                "归档任务"
            } else {
                "取消归档任务"
            },
            json!({"old":{"archived":!archive},"new":{"archived":archive}}),
        )?;
        return task(p, key);
    }
    let mut t = gate(p, key)?;
    match c {
        "kanban.tasks.complete" => {
            let done = v["done"].as_bool().ok_or_else(|| invalid("done"))?;
            if done == column(cols, s(&t, "column")).is_ok_and(|x| x["isDone"] == true) {
                return Ok(t);
            }
            let to = cols
                .iter()
                .find(|x| x["isDone"] == done)
                .ok_or_else(|| missing("column"))?;
            move_task(p, &t, s(to, "name"), v, cols)
        }
        "kanban.tasks.move" => move_task(p, &t, req(v, "column")?, v, cols),
        "kanban.tasks.update" => {
            check_version(v, &old)?;
            let patch = fields(v, "patch")?;
            if patch.get("column").is_some() && patch["column"] != t["column"] {
                t = move_task(p, &t, req(patch, "column")?, &Value::Null, cols)?
            }
            let mut edited = t.clone();
            let mut changed = false;
            for k in [
                "title",
                "descriptionMd",
                "priority",
                "labels",
                "weekPlan",
                "deadline",
                "blocked",
            ] {
                if let Some(value) = patch.get(k) {
                    edited[k] = value.clone();
                    changed = true;
                }
            }
            if !changed && patch.get("blockedInfo").is_none() {
                return Ok(t);
            }
            let blocked = flag(&edited, "blocked")?;
            let mut info = json!({});
            if blocked && patch.get("blockedInfo") != Some(&Value::Null) {
                for src in [&old["blockedInfo"], &patch["blockedInfo"]] {
                    if let Some(obj) = src.as_object() {
                        for (k, x) in obj {
                            info[k] = x.clone()
                        }
                    }
                }
                nullable(&info, "reviewDate")?;
            }
            let title = bounded(req(&edited, "title")?, 200)?;
            p.db.execute("UPDATE tasks SET title=?,description_md=?,priority=nullif(?,'none'),labels=?,deadline=?,week_plan=?,blocked=?,blocked_info=?,updated_at=? WHERE id=?",params![title,bounded(opt(&edited,"descriptionMd")?,100000)?,choice(req(&edited,"priority")?,PRIORITIES)?,labels(&edited)?,nullable(&edited,"deadline")?,nullable(&edited,"weekPlan")?,blocked,info.to_string(),now_after(&t),key]).sql()?;
            if old["blocked"] != blocked || (blocked && old["blockedInfo"] != info) {
                p.log("task",key,"status.changed",if blocked{"任务受阻"}else{"解除受阻"},json!({"old":{"blocked":old["blocked"],"blockedInfo":old["blockedInfo"],"title":old["title"],"column":old["column"]},"new":{"blocked":blocked,"blockedInfo":info,"title":title,"column":t["column"]}}))?
            } else {
                p.changed("task", key, "updated")?
            }
            task(p, key)
        }
        _ => Err(missing(c)),
    }
}

fn list(p: &Project, c: &str, v: &Value, cols: &[Value]) -> Result {
    let board = c == "kanban.views.board";
    let archive = c == "kanban.views.archive";
    let inbox = c == "kanban.views.inbox";
    let blocked = c == "kanban.views.blocked";
    let week_view = c == "kanban.views.week";
    let sort = if blocked || week_view {
        "deadline_asc"
    } else {
        v["sort"].as_str().unwrap_or("position_asc")
    };
    let mut cond = vec!["1"];
    if !flag(v, "includeDeleted")? || board || archive {
        cond.push("t.deleted_at IS NULL")
    }
    if archive {
        cond.push("t.archived_at IS NOT NULL")
    } else if board || !flag(v, "includeArchived")? {
        cond.push("t.archived_at IS NULL")
    }
    let mut bind: Vec<rusqlite::types::Value> = vec![];
    if inbox {
        cond.push("t.\"column\"=?");
        bind.push(default_col(cols).to_owned().into())
    } else if v.get("column").is_some() {
        cond.push("t.\"column\"=?");
        bind.push(req(v, "column")?.to_owned().into())
    }
    if v.get("parentId").is_some() {
        cond.push("t.parent_task_id=?");
        bind.push(req(v, "parentId")?.to_owned().into())
    } else if board || inbox || flag(v, "onlyTopLevel")? {
        cond.push("t.parent_task_id IS NULL")
    }
    let priorities = texts(v, "priority")?;
    if !priorities.is_empty() {
        for val in &priorities {
            choice(val, PRIORITIES)?;
        }
        cond.push("coalesce(t.priority,'none') IN (SELECT value FROM json_each(?))");
        bind.push(json!(priorities).to_string().into())
    }
    for label in texts(v, "labels")? {
        cond.push("EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(t.labels) THEN t.labels ELSE '[]' END) WHERE value=?)");
        bind.push(label.to_string().into())
    }
    for (k, sql) in [
        ("deadlineFrom", "t.deadline>=?"),
        ("deadlineTo", "t.deadline<=?"),
    ] {
        if v.get(k).is_some() {
            let text = req(v, k)?;
            date(text)?;
            cond.push(sql);
            bind.push(text.to_owned().into());
        }
    }
    if blocked {
        cond.push("t.blocked=1 AND NOT EXISTS(SELECT 1 FROM task_columns tc WHERE tc.name=t.\"column\" AND tc.is_done=1)")
    } else if v.get("blocked").is_some() {
        cond.push("t.blocked=?");
        bind.push((flag(v, "blocked")? as i64).into())
    }
    if week_view || v.get("weekPlan").is_some() {
        let mut key = opt(v, "weekPlan")?.to_string();
        if key.is_empty() && week_view {
            key = chrono::Utc::now().format("%G-W%V").to_string()
        }
        week(&key)?;
        cond.push("t.week_plan=?");
        bind.push(key.into())
    }
    let text = opt(v, "q")?.trim();
    if !text.is_empty() {
        cond.push("(instr(lower(t.title),lower(?)) OR instr(lower(t.description_md),lower(?)))");
        bind.push(text.to_string().into());
        bind.push(text.to_string().into())
    }
    let count_all = count(
        p.db,
        &format!("SELECT count(*) FROM tasks t WHERE {}", cond.join(" AND ")),
        rusqlite::params_from_iter(&bind),
    )?;
    let priority =
        "CASE t.priority WHEN 'high' THEN 0 WHEN 'medium' THEN 1 WHEN 'low' THEN 2 ELSE 3 END";
    let date_null = "(t.deadline IS NULL)";
    let date_val = "coalesce(t.deadline,'')";
    let pos = "t.sort_order";
    let keys = match sort {
        "position_asc" => vec![pos],
        "priority_desc" => vec![priority, date_null, date_val, pos],
        "deadline_asc" => vec![date_null, date_val, priority, pos],
        "updated_desc" => vec!["t.updated_at"],
        _ => return Err(invalid("sort")),
    };
    let order = if sort == "updated_desc" {
        "t.updated_at DESC".to_string()
    } else {
        keys.join(",")
    };
    let mut predicate = String::new();
    if !s(v, "cursor").is_empty() {
        let cur = URL_SAFE_NO_PAD
            .decode(s(v, "cursor"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .ok_or_else(|| invalid("cursor"))?;
        let vals = texts(&cur, "k")?;
        if vals.len() != keys.len() {
            return Err(invalid("cursor"));
        }
        if sort == "updated_desc" {
            predicate = " AND (t.updated_at<? OR (t.updated_at=? AND t.id>?))".to_string();
            bind.push(vals[0].to_owned().into());
            bind.push(vals[0].to_owned().into());
        } else {
            predicate = format!(
                " AND ({},t.id)>({}?)",
                keys.join(","),
                "?,".repeat(keys.len())
            );
            for (key, val) in keys.iter().zip(vals) {
                bind.push(if *key == date_val {
                    val.to_owned().into()
                } else {
                    rusqlite::types::Value::Integer(val.parse().map_err(|_| invalid("cursor"))?)
                });
            }
        }
        bind.push(req(&cur, "id")?.to_owned().into());
    }
    let max = if board { 10000 } else { limit(v) };
    let query=format!("SELECT t.id,t.title,t.\"column\",t.parent_task_id,t.priority,t.deadline,t.blocked,t.blocked_info,t.labels,t.week_plan,t.sort_order,t.completed_at,t.archived_at,t.updated_at,
 (SELECT count(*) FROM tasks x WHERE x.parent_task_id=t.id AND x.deleted_at IS NULL) subtask_total,
 (SELECT count(*) FROM tasks x JOIN task_columns tc ON tc.name=x.\"column\" AND tc.is_done=1 WHERE x.parent_task_id=t.id AND x.deleted_at IS NULL) subtask_done,
 (SELECT count(*) FROM task_checklist_items x WHERE x.task_id=t.id) checklist_total,
 (SELECT count(*) FROM task_checklist_items x WHERE x.task_id=t.id AND x.done=1) checklist_done,
 (SELECT count(*) FROM entity_relations x WHERE x.src_type='task' AND x.src_id=t.id) link_count,
 json_array({}) keys FROM tasks t WHERE {}{} ORDER BY {},t.id LIMIT {}",keys.join(","),cond.join(" AND "),predicate,order,max+1);
    let mut tasks = rows(p.db, &query, rusqlite::params_from_iter(bind))?;
    let mut next = Value::Null;
    if tasks.len() > max {
        tasks.pop();
        let last = &tasks[max - 1];
        let values = parse(last, "keys", json!([]));
        let k: Vec<_> = values
            .as_array()
            .unwrap()
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| x.to_string())
            })
            .collect();
        next = json!(URL_SAFE_NO_PAD.encode(json!({"k":k,"id":last["id"]}).to_string()));
    }
    let tasks: Vec<_> = tasks
        .into_iter()
        .map(|mut t| {
            remove(&mut t, "keys");
            map_task(t)
        })
        .collect();
    if board {
        let mut by_column = std::collections::HashMap::<String, Vec<Value>>::new();
        for t in tasks {
            by_column.entry(s(&t, "column").into()).or_default().push(t)
        }
        let view:Vec<_>=cols.iter().map(|col|json!({"column":col,"tasks":by_column.remove(s(col,"name")).unwrap_or_default()})).collect();
        Ok(json!({"projectId":p.pid,"columns":view}))
    } else {
        Ok(json!({"items":tasks,"total":count_all,"nextCursor":next}))
    }
}
fn items(p: &Project, key: &str) -> Result<Vec<Value>> {
    let mut list=rows(p.db,"SELECT id,task_id,text,done,sort_order FROM task_checklist_items WHERE task_id=? ORDER BY sort_order,id",[key])?;
    for item in &mut list {
        item["done"] = json!(item["done"] == 1)
    }
    Ok(list)
}
fn checklist(p: &Project, c: &str, v: &Value) -> Result {
    let item_key = s(v, "itemId");
    let existing = if !item_key.is_empty() {
        one(
            p.db,
            "SELECT task_id FROM task_checklist_items WHERE id=?",
            [item_key],
            "item",
        )?
    } else {
        Value::Null
    };
    let key = if existing.is_null() {
        req(v, "taskId")?
    } else {
        s(&existing, "taskId")
    };
    if c == "kanban.checklist.list" {
        task(p, key)?;
        return Ok(json!(items(p, key)?));
    }
    gate(p, key)?;
    let at = now();
    let mut item = item_key.to_owned();
    match c {
        "kanban.checklist.add" => {
            let current = items(p, key)?;
            if current.len() >= 100 {
                return Err(invalid("checklist limit"));
            }
            let position = placement(p, "task_checklist_items", current, v)?;
            item = id();
            p.db.execute("INSERT INTO task_checklist_items(id,task_id,text,sort_order,created_at,updated_at) VALUES(?,?,?,?,?,?)",params![item,key,bounded(req(v,"text")?,500)?,position,at,at]).sql()?;
        }
        "kanban.checklist.reorder" => {
            let ids = texts(v, "itemIds")?;
            let current = items(p, key)?;
            let set: HashSet<_> = ids.iter().copied().collect();
            if ids.len() != current.len()
                || ids.len() != set.len()
                || !current.iter().all(|i| set.contains(s(i, "id")))
            {
                return Err(invalid("reorder must include every checklist item once"));
            }
            for (i, k) in ids.iter().enumerate() {
                p.db.execute(
                    "UPDATE task_checklist_items SET sort_order=?,updated_at=? WHERE id=?",
                    params![(i + 1) * 1024, at, k],
                )
                .sql()?;
            }
        }
        "kanban.checklist.update" => {
            p.db.execute(
                "UPDATE task_checklist_items SET text=?,updated_at=? WHERE id=?",
                params![bounded(req(v, "text")?, 500)?, at, item],
            )
            .sql()?;
        }
        "kanban.checklist.setDone" => {
            p.db.execute(
                "UPDATE task_checklist_items SET done=?,updated_at=? WHERE id=?",
                params![
                    v["done"].as_bool().ok_or_else(|| invalid("done"))?,
                    at,
                    item
                ],
            )
            .sql()?;
        }
        "kanban.checklist.remove" => {
            p.db.execute("DELETE FROM task_checklist_items WHERE id=?", [&item])
                .sql()?;
        }
        _ => return Err(missing(c)),
    }
    p.changed("task", key, "updated")?;
    match c {
        "kanban.checklist.reorder" => Ok(json!(items(p, key)?)),
        "kanban.checklist.remove" => Ok(json!({"deleted":true})),
        _ => items(p, key)?
            .into_iter()
            .find(|i| i["id"] == item)
            .ok_or_else(|| missing("item")),
    }
}
fn links(p: &Project, key: &str) -> Result<Vec<Value>> {
    let mut out = vec![];
    for mut link in rows(p.db,"SELECT id relation_id,relation,dst_type,dst_id FROM entity_relations WHERE src_type='task' AND src_id=? ORDER BY created_at,id",[key])?{
 let r=p.reference(s(&link,"dstType"),s(&link,"dstId"))?;
 if r["brokenRef"]==true{continue}
 link["targetState"]=json!(if r["deleted"]==true{"deleted"}else{"alive"});
 link["dstTitle"]=r["title"].clone();
 out.push(link)
 }
    Ok(out)
}
fn edit_link(p: &Project, c: &str, v: &Value) -> Result {
    let key = req(v, "taskId")?;
    gate(p, key)?;
    let rel = req(v, "relation")?;
    let ty = req(v, "targetType")?;
    let target = req(v, "targetId")?;
    if ty == "task" && target == key {
        return Err(AppError::new(ErrorCode::SelfRelation, "self relation"));
    }
    if rel != "related_to"
        && !(rel == "deliverable_of"
            && matches!(ty, "note" | "idea" | "experiment" | "run" | "weekly_report"))
    {
        return Err(AppError::new(
            ErrorCode::RelationNotAllowed,
            "invalid task link",
        ));
    }
    let add = c == "kanban.links.add";
    if add && p.reference(ty, target)?["brokenRef"] == true {
        return Err(AppError::new(
            ErrorCode::RelationNotAllowed,
            "target unavailable",
        ));
    }
    let changed = p.edge(["task", key, rel, ty, target], add)?;
    if !add {
        return Ok(json!({"removed":changed}));
    }
    links(p, key)?
        .into_iter()
        .find(|l| l["dstId"] == target && l["dstType"] == ty && l["relation"] == rel)
        .ok_or_else(|| missing("relation"))
}
