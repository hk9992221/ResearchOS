//! Research workflows run against A1's existing workspace generation.
//! Acquire handles before locking, in global then project order. Emit changes
//! only after committing and releasing both locks.
use crate::{
    contracts::{
        AppError, AppEvent, CommandOutcome, ErrorCode, EventPort, JobPort, NoopEventPort, Payload,
        RequestContext, WorkspaceId,
    },
    dispatch::DomainHandler,
    services::JobProgressPort,
    storage::{
        clock::{format_timestamp, now_ms, parse_timestamp},
        session::to_app_error,
        sha256::hex_digest,
        DatabaseKind, DbHandle, WorkspaceSession,
    },
};
use rusqlite::{params, types::ValueRef, Connection, OptionalExtension, Params, Row};
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path, sync::Arc};
mod analysis;
mod digest;
mod experiments;
mod ideas;
mod kanban;
mod model;
mod scan;
mod weekly;
type Result<T = Value> = std::result::Result<T, AppError>;
pub const CHANNELS: &[&str] = &[
    "ideas.create",
    "ideas.list",
    "ideas.get",
    "ideas.update",
    "ideas.changeStatus",
    "ideas.delete",
    "ideas.restore",
    "ideas.history",
    "ideas.derive",
    "ideas.evidence.list",
    "ideas.evidence.get",
    "ideas.evidence.create",
    "ideas.evidence.update",
    "ideas.evidence.delete",
    "ideas.evidence.confirm",
    "ideas.evidence.discard",
    "ideas.links.add",
    "ideas.links.remove",
    "kanban.checklist.add",
    "kanban.checklist.list",
    "kanban.checklist.remove",
    "kanban.checklist.reorder",
    "kanban.checklist.setDone",
    "kanban.checklist.update",
    "kanban.columns.create",
    "kanban.columns.delete",
    "kanban.columns.list",
    "kanban.columns.move",
    "kanban.columns.rename",
    "kanban.columns.setDone",
    "kanban.labels.list",
    "kanban.links.add",
    "kanban.links.remove",
    "kanban.tasks.archive",
    "kanban.tasks.complete",
    "kanban.tasks.create",
    "kanban.tasks.delete",
    "kanban.tasks.get",
    "kanban.tasks.list",
    "kanban.tasks.move",
    "kanban.tasks.restore",
    "kanban.tasks.unarchive",
    "kanban.tasks.update",
    "kanban.views.archive",
    "kanban.views.blocked",
    "kanban.views.board",
    "kanban.views.inbox",
    "kanban.views.list",
    "kanban.views.week",
    "ideas.evidence.extract",
    "ideas.evidence.extractPreview",
    "kanban.suggestTasks",
    "experiments.ai.outline",
    "experiments.ai.results",
    "experiments.compare",
    "experiments.statistics",
    "experiments.series.cancel",
    "experiments.series",
    "experiments.create",
    "experiments.delete",
    "experiments.get",
    "experiments.git.info",
    "experiments.list",
    "experiments.metrics.extract",
    "experiments.runs.create",
    "experiments.runs.delete",
    "experiments.runs.get",
    "experiments.runs.list",
    "experiments.runs.update",
    "experiments.scan.preview",
    "experiments.scan.start",
    "experiments.snapshots.create",
    "experiments.snapshots.get",
    "experiments.snapshots.list",
    "experiments.update",
    "weekly.digest.get",
    "weekly.periods.list",
    "weekly.reports.confirm",
    "weekly.reports.create",
    "weekly.reports.export",
    "weekly.reports.generate",
    "weekly.reports.get",
    "weekly.reports.list",
    "weekly.reports.revert",
    "weekly.reports.delete",
    "weekly.reports.restore",
    "weekly.reports.update",
    "weekly.reports.validate",
    "weekly.reports.revise",
    "weekly.skills.list",
    "weekly.skills.save",
    "weekly.skills.delete",
    "weekly.skills.setDefault",
    "weekly.template.get",
];

#[derive(Clone)]
pub struct WorkflowHandler {
    chat: model::Chat,
    series: experiments::ActiveSeries,
    session: Arc<WorkspaceSession>,
    events: Arc<dyn EventPort>,
    jobs: Option<Arc<dyn JobPort>>,
    progress: Option<Arc<dyn JobProgressPort>>,
}
impl WorkflowHandler {
    pub fn new(session: Arc<WorkspaceSession>) -> Self {
        Self {
            series: Default::default(),
            chat: Arc::new(crate::services::ai::chat),
            session,
            events: Arc::new(NoopEventPort),
            jobs: None,
            progress: None,
        }
    }
    pub fn with_services(
        mut self,
        events: Arc<dyn EventPort>,
        jobs: Option<Arc<dyn JobPort>>,
        progress: Option<Arc<dyn JobProgressPort>>,
    ) -> Self {
        self.events = events;
        self.jobs = jobs;
        self.progress = progress;
        self
    }
    fn workspace<'a>(&self, ctx: &'a RequestContext) -> Result<&'a WorkspaceId> {
        ctx.check_cancelled()?;
        let id = ctx
            .workspace()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "尚未打开工作区"))?;
        self.session
            .ensure_generation(id)
            .map_err(|e| to_app_error(&e))?;
        Ok(id)
    }
    fn project<T>(
        &self,
        ctx: &RequestContext,
        pid: &str,
        write: bool,
        f: impl FnOnce(&Project) -> Result<T>,
    ) -> Result<T> {
        let gen = self.workspace(ctx)?;
        let global = self
            .session
            .handle(gen, DatabaseKind::Global)
            .map_err(|e| to_app_error(&e))?;
        let view = self
            .session
            .open_project(gen, pid)
            .map_err(|e| to_app_error(&e))?;
        let handle = self
            .session
            .project_handle(gen, pid)
            .map_err(|e| to_app_error(&e))?;
        let (result, changes) = locked(&global, |g| {
            let meta = one(
                g,
                "SELECT name, status,summary,goals,focus_md FROM projects WHERE id=?",
                [pid],
                "project",
            )?;
            if write && meta["status"] == "archived" {
                return Err(
                    AppError::new(ErrorCode::ArchivedReadOnly, "项目已归档，只读")
                        .detail("projectId", pid),
                );
            }
            locked(&handle, |db| {
                let tx = db.unchecked_transaction().sql()?;
                let changes = std::cell::RefCell::new(vec![]);
                let scope = Project {
                    db: &tx,
                    global: g,
                    pid,
                    meta,
                    dir: view
                        .db_path
                        .parent()
                        .ok_or_else(|| invalid("project path"))?,
                    changes: &changes,
                    ctx,
                };
                let result = f(&scope)?;
                ctx.check_cancelled()?;
                tx.commit().sql()?;
                Ok((result, changes.into_inner()))
            })
        })?;
        self.workspace(ctx)?;
        for event in changes {
            self.events.emit(&event)
        }
        Ok(result)
    }
    fn execute(&self, ctx: &RequestContext, c: &str, v: &Value) -> Result {
        if c.starts_with("weekly.") {
            return self.weekly(ctx, c, v);
        }
        if c == "ideas.evidence.extractPreview" {
            return self.preview(ctx, v);
        }
        let pid = req(v, "projectId")?;
        match c {
            _ if c.starts_with("experiments.") => self.experiments(ctx, c, pid, v),
            "ideas.evidence.extract" => self.extract(ctx, pid, v),
            "kanban.suggestTasks" => self.suggest(ctx, pid, v),
            _ if c.starts_with("kanban.") => {
                self.project(ctx, pid, !kanban::read(c), |p| kanban::run(p, c, v))
            }
            _ if c.starts_with("ideas.") => {
                self.project(ctx, pid, !ideas::read(c), |p| ideas::run(p, c, v))
            }
            _ => Err(missing(c)),
        }
    }
}
impl DomainHandler for WorkflowHandler {
    fn name(&self) -> &'static str {
        "workflows"
    }
    fn channels(&self) -> &'static [&'static str] {
        CHANNELS
    }
    fn handle(&self, ctx: &RequestContext, c: &str, payload: Payload) -> Result<CommandOutcome> {
        self.workspace(ctx)?;
        if !matches!(c, "weekly.template.get" | "weekly.skills.list") {
            payload.object()?;
        }
        if c == "experiments.series.cancel" {
            return self.cancel_series(ctx, payload.as_value().unwrap_or(&Value::Null));
        }
        self.execute(ctx, c, payload.as_value().unwrap_or(&Value::Null))
            .map(CommandOutcome::data)
    }
}
struct Project<'a> {
    db: &'a Connection,
    global: &'a Connection,
    pid: &'a str,
    meta: Value,
    dir: &'a Path,
    changes: &'a std::cell::RefCell<Vec<AppEvent>>,
    ctx: &'a RequestContext,
}
impl Project<'_> {
    fn changed(&self, kind: &str, key: &str, op: &str) -> Result<()> {
        let payload = json!({"projectId":self.pid,"entityType":kind,"entityId":key,"op":op});
        self.changes.borrow_mut().push(AppEvent::new(
            "entity.changed",
            payload.as_object().unwrap().clone(),
        )?);
        Ok(())
    }
    fn log(
        &self,
        kind: &str,
        key: &str,
        event: &str,
        summary: &str,
        mut data: Value,
    ) -> Result<()> {
        let actor = if matches!(event, "ai.analysis_completed" | "report.generated") {
            "ai"
        } else {
            self.ctx.actor()
        };
        data["entity_type"] = json!(kind);
        data["entity_id"] = json!(key);
        data["actor"] = json!(actor);
        data["summary"] = json!(summary);
        self.db.execute("INSERT INTO activities(id,event_type,entity_type,entity_id,payload,actor,created_at) VALUES(?,?,?,?,?,?,?)",params![id(),event,kind,key,data.to_string(),actor,now()]).sql()?;
        self.changed(
            kind,
            key,
            match event {
                "entity.created" => "created",
                "entity.deleted" => "deleted",
                "entity.restored" => "restored",
                _ => "updated",
            },
        )
    }
}

fn locked<T>(h: &DbHandle, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    h.with(|conn| Ok(f(conn))).map_err(|e| to_app_error(&e))?
}
trait Sql<T> {
    fn sql(self) -> Result<T>;
}
impl<T> Sql<T> for rusqlite::Result<T> {
    fn sql(self) -> Result<T> {
        self.map_err(|e| {
            AppError::new(
                if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
                    ErrorCode::Conflict
                } else {
                    ErrorCode::Internal
                },
                format!("SQLite {e}"),
            )
        })
    }
}
fn row(r: &Row) -> rusqlite::Result<Value> {
    let mut obj = json!({});
    for (i, key) in r.as_ref().column_names().iter().enumerate() {
        let mut name = String::new();
        let mut upper = false;
        for c in key.chars() {
            if c == '_' {
                upper = true
            } else {
                name.push(if upper { c.to_ascii_uppercase() } else { c });
                upper = false
            }
        }
        obj[name] = match r.get_ref(i)? {
            ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
            ValueRef::Integer(n) => json!(n),
            ValueRef::Real(n) => json!(n),
            _ => Value::Null,
        };
    }
    Ok(obj)
}
fn rows(db: &Connection, sql: &str, params: impl Params) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql).sql()?;
    let list = stmt
        .query_map(params, row)
        .sql()?
        .collect::<rusqlite::Result<_>>()
        .sql()?;
    Ok(list)
}
fn find(db: &Connection, query: &str, args: impl Params) -> Result<Option<Value>> {
    db.query_row(query, args, row).optional().sql()
}
fn one(db: &Connection, query: &str, args: impl Params, name: &str) -> Result {
    find(db, query, args)?.ok_or_else(|| missing(name))
}
fn id() -> String {
    uuid::Uuid::now_v7().to_string()
}
fn now() -> String {
    format_timestamp(now_ms())
}
fn invalid(s: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, s).detail("reason", "input.invalid")
}
fn missing(s: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, format!("{s} not found"))
        .detail("reason", format!("{s}.not_found"))
}
fn conflict(s: &str) -> AppError {
    AppError::new(ErrorCode::Conflict, s)
}
fn bounded(s: &str, max: usize) -> Result<&str> {
    if s.chars().count() > max {
        Err(invalid(format!("最多 {max} 个字符")))
    } else {
        Ok(s)
    }
}
fn req<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{k} is required")))
}
fn opt<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    match v.get(k) {
        None => Ok(""),
        Some(s) => s
            .as_str()
            .ok_or_else(|| invalid(format!("{k} must be text"))),
    }
}
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn now_after(v: &Value) -> String {
    format_timestamp(parse_timestamp(s(v, "updatedAt")).map_or(now_ms(), |t| now_ms().max(t + 1)))
}
fn check_version(v: &Value, old: &Value) -> Result<()> {
    if v.get("expectedUpdatedAt")
        .is_some_and(|at| at != &old["updatedAt"])
    {
        return Err(
            conflict("该记录已被修改").detail("current_updated_at", old["updatedAt"].clone())
        );
    }
    Ok(())
}
fn flag(v: &Value, k: &str) -> Result<bool> {
    v.get(k).map_or(Ok(false), |a| {
        a.as_bool()
            .ok_or_else(|| invalid(format!("{k} must be boolean")))
    })
}
fn fields<'a>(v: &'a Value, k: &str) -> Result<&'a Value> {
    v.get(k)
        .filter(|a| a.is_object())
        .ok_or_else(|| invalid(format!("{k} must be an object")))
}
fn texts<'a>(v: &'a Value, k: &str) -> Result<Vec<&'a str>> {
    if v.get(k).is_none() {
        return Ok(vec![]);
    }
    v[k].as_array()
        .ok_or_else(|| invalid(k))?
        .iter()
        .map(|x| x.as_str().ok_or_else(|| invalid(k)))
        .collect()
}
fn choice<'a>(x: &'a str, choices: &[&str]) -> Result<&'a str> {
    if choices.contains(&x) {
        Ok(x)
    } else {
        Err(invalid(format!("invalid value {x}")))
    }
}
fn live(v: &Value, kind: &str) -> Result<()> {
    if !v["deletedAt"].is_null() {
        return Err(
            AppError::new(ErrorCode::EntityDeleted, format!("{kind} deleted"))
                .detail("reason", format!("{kind}.deleted")),
        );
    }
    Ok(())
}
fn parse(v: &Value, k: &str, default: Value) -> Value {
    serde_json::from_str(s(v, k)).unwrap_or(default)
}
fn remove(v: &mut Value, k: &str) {
    if let Some(map) = v.as_object_mut() {
        map.remove(k);
    }
}
fn count(db: &Connection, sql: &str, args: impl Params) -> Result<i64> {
    db.query_row(sql, args, |r| r.get(0)).sql()
}
fn cursor(v: &Value, sort: &str) -> Result<Option<Value>> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let encoded = opt(v, "cursor")?;
    if encoded.is_empty() {
        return Ok(None);
    }
    let value = URL_SAFE_NO_PAD
        .decode(encoded)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(|c| c["v"] == 1 && c["sort"] == sort && c["id"].is_string() && c["key"].is_string())
        .ok_or_else(|| invalid("invalid cursor"))?;
    Ok(Some(value))
}
fn encode_cursor(sort: &str, key: &str, id: &str) -> Value {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    json!(URL_SAFE_NO_PAD.encode(json!({"v":1,"sort":sort,"key":key,"id":id}).to_string()))
}
fn limit(v: &Value) -> usize {
    v["limit"]
        .as_u64()
        .filter(|&n| n > 0)
        .unwrap_or(50)
        .min(200) as usize
}

impl Project<'_> {
    fn endpoint(&self, kind: &str, key: &str) -> Result {
        let hit=match kind{
 "paper"=>find(self.global,"SELECT json_extract(metadata,'$.title') title,updated_at FROM papers WHERE id=?",[key])?,
 "run"=>find(self.db,"SELECT coalesce(nullif(e.title,'')||' · ','')||'Run '||substr(r.id,1,8) title,coalesce(r.deleted_at,e.deleted_at) deleted_at,r.updated_at FROM runs r JOIN experiments e ON e.id=r.experiment_id WHERE r.id=?",[key])?,
 "weekly_report"=>find(self.db,"SELECT period_start||' – '||period_end title,deleted_at,updated_at FROM weekly_reports WHERE id=?",[key])?,
 "research_database"=>find(self.db,"SELECT name title,deleted_at,updated_at FROM research_databases WHERE id=?",[key])?,
 _=>{
 let table=match kind{"note"=>"notes","db_record"=>"db_records","task"=>"tasks","idea"=>"ideas","experiment"=>"experiments",_=>return Err(invalid("unknown target type"))};
 find(self.db,&format!("SELECT title,deleted_at,updated_at FROM {table} WHERE id=?"),[key])?
 }
 };
        let broken = hit.is_none()
            || (kind == "paper"
                && count(
                    self.db,
                    "SELECT count(*) FROM project_papers WHERE project_id=? AND paper_id=?",
                    [self.pid, key],
                )? == 0);
        let hit = hit.unwrap_or_default();
        Ok(
            json!({"type":kind,"id":key,"title":s(&hit,"title"),"deleted":!hit["deletedAt"].is_null(),"brokenRef":broken,"version":s(&hit,"updatedAt")}),
        )
    }
    fn reference(&self, kind: &str, key: &str) -> Result {
        let mut r = self.endpoint(kind, key)?;
        remove(&mut r, "version");
        Ok(r)
    }
    fn edge(&self, triple: [&str; 5], add: bool) -> Result<bool> {
        let [src, key, rel, dst, target] = triple;
        let n = if add {
            self.db.execute("INSERT INTO entity_relations(id,src_type,src_id,relation,dst_type,dst_id,created_at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(src_type,src_id,relation,dst_type,dst_id) DO NOTHING",params![id(),src,key,rel,dst,target,now()]).sql()?
        } else {
            self.db.execute("DELETE FROM entity_relations WHERE src_type=? AND src_id=? AND relation=? AND dst_type=? AND dst_id=?",triple).sql()?
        };
        if n > 0 {
            let data =
                json!({"src_type":src,"src_id":key,"relation":rel,"dst_type":dst,"dst_id":target});
            let (event, extra) = if add {
                ("relation.added", json!({"new":data}))
            } else {
                ("relation.removed", json!({"old":data}))
            };
            let (subject, entity) = if rel == "validates" && dst == "idea" {
                (dst, target)
            } else {
                (src, key)
            };
            self.log(
                subject,
                entity,
                event,
                &format!("{rel} → {dst} {target}"),
                extra,
            )?;
        }
        Ok(n > 0)
    }
}
