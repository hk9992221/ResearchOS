//! Project creation, metadata and two-step deletion across the two databases.
use super::{
    confirm::{mismatch, Tokens},
    domain::{directory_bytes, sql_error, with_db, Args, Domain, ProjectMeta},
    ids::new_id,
    support::*,
    write,
};
use crate::contracts::{AppError, ErrorCode};
use crate::services::JobTracker;
use crate::storage::{
    initialize_database, session::to_app_error, workspace::is_valid_id, DatabaseKind,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, time::Instant};

pub(super) fn handle(
    d: &Domain,
    a: &Args,
    channel: &str,
    tokens: &Tokens,
    jobs: Option<&JobTracker>,
) -> Result<Value> {
    if channel == "project.create" {
        return create(d, a);
    }
    let id = a.required_str("id")?;
    let p = d.project(&id)?;
    match channel {
        "project.update" | "project.archive" | "project.unarchive" => update(d, a, p, channel),
        "project.stats" => {
            let h = d.project_handle(&id)?;
            Ok(d.stats(&p, &h)?.to_json())
        }
        "project.session" => {
            d.project_handle(&id)?;
            let at = now();
            let g = d.global()?;
            with_db(&g, |c| {
                c.execute("INSERT INTO settings(key,value,updated_at) VALUES('app.last_project_id',?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",params![id,at]).map_err(sql_error)
            })?;
            Ok(json!({"project":p.to_json(),"readOnly":p.archived,"openedAt":at}))
        }
        "project.delete.plan" => {
            let mut plan = impact(d, &p, jobs)?;
            plan["confirmationToken"] = json!(tokens.issue(d, "delete", &id, delete_scope(&plan)));
            Ok(plan)
        }
        "project.delete.confirm" => delete(d, a, p, tokens, jobs),
        _ => Err(missing(channel)),
    }
}
fn emit(d: &Domain, id: &str, event: &str, label: &str, payload: Value) -> Result<Value> {
    let p = d.project(id)?;
    let result = read(d, id, |c| {
        activity(
            c,
            event,
            "project",
            id,
            &format!("{label}「{}」", p.name),
            payload,
            (d.actor, &now()),
        )
    });
    changed(
        d,
        id,
        "project",
        id,
        if event == "entity.created" {
            "created"
        } else {
            "updated"
        },
    )?;
    result.map_err(|err| {
        AppError::new(ErrorCode::Internal, "项目已保存，但活动记录写入失败")
            .detail("eventMissing", true)
            .detail("projectId", id)
            .detail("cause", err.to_string())
    })?;
    Ok(p.to_json())
}
fn create(d: &Domain, a: &Args) -> Result<Value> {
    let name = name("name", &a.required_str("name")?, 200)?;
    let summary = limited("summary", &a.opt_str("summary")?.unwrap_or_default(), 5000)?;
    let goals = limited("goals", &a.opt_str("goals")?.unwrap_or_default(), 100000)?;
    let id = new_id();
    let projects = write::abs_path(d.root(), "projects")?;
    fs::create_dir_all(&projects).map_err(io)?;
    let dir = write::abs_path(d.root(), &format!("projects/{id}"))?;
    let stage = tempfile::Builder::new()
        .prefix(".create-")
        .tempdir_in(&projects)
        .map_err(io)?;
    for sub in ["notes", "attachments"] {
        fs::create_dir(stage.path().join(sub)).map_err(io)?;
    }
    initialize_database(&stage.path().join("project.db"), DatabaseKind::Project)
        .map_err(|e| to_app_error(&e))?;
    let g = d.global()?;
    with_db(&g, |c| {
        let tx = c.unchecked_transaction().map_err(sql_error)?;
        tx.execute("INSERT INTO projects(id,name,summary,goals,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",params![id,name,summary,goals,now()]).map_err(sql_error)?;
        if dir.exists() {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "project directory already exists",
            ));
        }
        fs::rename(stage.path(), &dir).map_err(io)?;
        if let Err(error) = tx.commit() {
            fs::rename(&dir, stage.path()).map_err(io)?;
            return Err(sql_error(error));
        }
        Ok(())
    })?;
    emit(d, &id, "entity.created", "创建项目", json!({}))
}
fn update(d: &Domain, a: &Args, mut p: ProjectMeta, channel: &str) -> Result<Value> {
    let before = p.to_json();
    let (event, label) = if channel == "project.update" {
        if p.archived {
            return Err(super::domain::archived(&p.id));
        }
        check_version(a, &before)?;
        let patch = a.nested("patch")?;
        if let Some(v) = patch.opt_str("name")? {
            p.name = name("name", &v, 200)?
        }
        if let Some(v) = patch.opt_str("summary")? {
            p.summary = limited("summary", &v, 5000)?
        }
        if let Some(v) = patch.opt_str("goals")? {
            p.goals = limited("goals", &v, 100000)?
        }
        if let Some(v) = patch.opt_str("focusMd")? {
            p.focus_md = limited("focusMd", &v, 20000)?
        }
        ("entity.updated", "编辑项目")
    } else {
        p.archived = channel == "project.archive";
        (
            "status.changed",
            if p.archived {
                "归档项目"
            } else {
                "取消归档项目"
            },
        )
    };
    let after = p.to_json();
    if before == after {
        return Ok(before);
    }
    let mut data = json!({"old":{},"new":{}});
    for k in ["name", "summary", "goals", "focusMd", "status"] {
        if before[k] != after[k] {
            let key = if k == "focusMd" { "focus_md" } else { k };
            data["old"][key] = before[k].clone();
            data["new"][key] = after[k].clone();
        }
    }
    let at = next_stamp(&p.updated_at);
    let g = d.global()?;
    let count = with_db(&g, |c| {
        c.execute("UPDATE projects SET name=?,summary=?,goals=?,focus_md=?,status=?,archived_at=?,updated_at=? WHERE id=? AND updated_at=?",
        params![p.name,p.summary,p.goals,p.focus_md,text(&after,"status"),p.archived.then_some(&at),at,p.id,p.updated_at]).map_err(sql_error)
    })?;
    if count != 1 {
        return Err(AppError::new(ErrorCode::Conflict, "project changed")
            .detail("current", d.project(&p.id)?.to_json()));
    }
    emit(d, &p.id, event, label, data)
}
fn papers(c: &Connection) -> Result<BTreeSet<String>> {
    let mut q=c.prepare("SELECT paper_id FROM project_papers UNION SELECT dst_id FROM entity_relations WHERE dst_type='paper' UNION SELECT paper_id FROM notes WHERE paper_id IS NOT NULL").map_err(sql_error)?;
    let rows = q.query_map([], |r| r.get(0)).map_err(sql_error)?;
    rows.collect::<rusqlite::Result<_>>().map_err(sql_error)
}
/// Cross-check the journal against the current tracker. A crash can leave a
/// queued row on disk without an active worker in the current process.
fn blockers(d: &Domain, pid: &str, jobs: Option<&JobTracker>) -> Result<Vec<Value>> {
    let Some(jobs) = jobs else { return Ok(vec![]) };
    let global = d.global()?;
    let rows = with_db(&global, |c| {
        query(c,
        "SELECT id,tool FROM mcp_job WHERE project_id=? AND state IN ('queued','running') ORDER BY created_at,id",
        [pid])
    })?;
    let mut export = false;
    let mut busy = false;
    for row in rows {
        match jobs.terminal(text(&row, "id")) {
            Ok(None) => match text(&row, "tool") {
                "export.project.start" | "project_export" => export = true,
                _ => busy = true,
            },
            Ok(Some(_)) => {}
            Err(e) if e.code() == ErrorCode::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let mut result = vec![];
    if export {
        result.push(
            json!({"code":"export_running","message":"项目正在导出，请等待导出结束后再删除"}),
        );
    }
    if busy {
        result.push(json!({"code":"project_open_busy","message":"项目仍有后台任务，请等待任务结束后再删除"}));
    }
    Ok(result)
}
fn impact(d: &Domain, p: &ProjectMeta, jobs: Option<&JobTracker>) -> Result<Value> {
    let (counts, trash, last, candidates) = read(d, &p.id, |c| {
        let mut counts = json!({});
        for kind in [
            "note",
            "idea",
            "experiment",
            "run",
            "task",
            "evidence",
            "weekly_report",
        ] {
            counts[kind] = json!(c
                .query_row(
                    &format!("SELECT count(*) FROM {}", entity_table(kind)?),
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .map_err(sql_error)?);
        }
        let trash = c
            .query_row("SELECT count(*) FROM v_trash", [], |r| r.get::<_, i64>(0))
            .map_err(sql_error)?;
        let last = c
            .query_row(
                "SELECT max(created_at) FROM activities WHERE event_type='project.exported'",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .map_err(sql_error)?;
        Ok((counts, trash, last, papers(c)?))
    })?;
    let mut shared = BTreeSet::new();
    let mut unknown = false;
    if !candidates.is_empty() {
        for other in d.all_projects()?.iter().filter(|v| v.id != p.id) {
            match read(d, &other.id, papers) {
                Ok(ids) => shared.extend(ids.intersection(&candidates).cloned()),
                Err(_) => unknown = true,
            }
        }
    }
    let exclusive: Vec<_> = if unknown {
        vec![]
    } else {
        candidates.difference(&shared).cloned().collect()
    };
    Ok(
        json!({"projectId":p.id,"projectName":p.name,"entityCounts":counts,"trashedCount":trash,"dirBytes":directory_bytes(&d.project_dir(&p.id)),
        "paperIds":candidates,"sharedPaperIds":shared,"exclusivePaperIds":exclusive,"paperImpactUnknown":unknown,
        "lastExportedAt":last,"exportRecommended":last.is_none(),"blockers":blockers(d,&p.id,jobs)?,"preparedAt":now()}),
    )
}
fn delete_scope(plan: &Value) -> Value {
    json!([
        plan["projectName"],
        plan["entityCounts"],
        plan["trashedCount"],
        plan["paperIds"],
        plan["exclusivePaperIds"]
    ])
}
fn delete(
    d: &Domain,
    a: &Args,
    p: ProjectMeta,
    tokens: &Tokens,
    jobs: Option<&JobTracker>,
) -> Result<Value> {
    let start = Instant::now();
    if a.opt_str("confirmName")?.unwrap_or_default().trim() != p.name.trim()
        || p.name.trim().is_empty()
    {
        return Err(AppError::new(
            ErrorCode::UserConfirmationRequired,
            "请输入完整的项目名称",
        ));
    }
    let token = tokens.take(
        d,
        &a.opt_str("token")?.unwrap_or_default(),
        "delete",
        Some(&p.id),
    )?;
    if !is_valid_id(&p.id) {
        return Err(invalid("id"));
    }
    let plan = impact(d, &p, jobs)?;
    if let Some(reason) = array(&plan["blockers"]).first() {
        return Err(
            AppError::new(ErrorCode::Conflict, text(reason, "message").to_owned())
                .detail("blocker", text(reason, "code").to_owned()),
        );
    }
    if token.impact != delete_scope(&plan) {
        return Err(mismatch());
    }
    let dir = write::abs_path(d.root(), &format!("projects/{}", p.id))?;
    if !dir.join("project.db").is_file() {
        return Err(missing(&p.id));
    }
    d.close_project(&p.id)?;
    let staged = write::abs_path(d.root(), &format!("projects/.deleting-{}", new_id()))?;
    let global = d.global()?;
    with_db(&global, |g| {
        let tx = g.unchecked_transaction().map_err(sql_error)?;
        let n = tx
            .execute(
                "DELETE FROM projects WHERE id=? AND updated_at=?",
                params![p.id, p.updated_at],
            )
            .map_err(sql_error)?;
        if n != 1 {
            return Err(mismatch());
        }
        tx.execute(
            "DELETE FROM settings WHERE key LIKE ? OR (key='app.last_project_id' AND value=?)",
            params![format!("project.{}.%", p.id), p.id],
        )
        .map_err(sql_error)?;
        fs::rename(&dir, &staged).map_err(io)?;
        if let Err(err) = tx.commit() {
            fs::rename(&staged, &dir).map_err(io)?;
            return Err(sql_error(err));
        }
        Ok(())
    })?;
    let mut warnings = vec![];
    if let Err(err) = fs::remove_dir_all(&staged) {
        warnings.push(format!("project cleanup: {err}"))
    }
    let mut removed = vec![];
    let mut retained = vec![];
    for v in array(&plan["paperIds"]) {
        let Some(id) = v.as_str() else { continue };
        if !is_valid_id(id) || !array(&plan["exclusivePaperIds"]).contains(v) {
            retained.push(id);
            continue;
        }
        let result = (|| {
            let path = write::abs_path(d.root(), &format!("library/papers/{id}"))?;
            with_db(&global, |g| {
                g.execute("DELETE FROM papers WHERE id=?", [id])
                    .map_err(sql_error)
            })?;
            if path.exists() {
                fs::remove_dir_all(path).map_err(io)?;
            }
            Ok::<_, AppError>(())
        })();
        match result {
            Ok(_) => removed.push(id),
            Err(err) => {
                retained.push(id);
                warnings.push(format!("paper {id}: {err}"))
            }
        }
    }
    changed(d, &p.id, "project", &p.id, "deleted")?;
    Ok(
        json!({"projectId":p.id,"warnings":warnings,"removedPapers":removed,"retainedPapers":retained,"durationMs":start.elapsed().as_millis()}),
    )
}
