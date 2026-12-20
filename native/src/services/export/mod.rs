//! Project bundles. Jobs retain a workspace generation, never a database connection.
//! A checked plan expires before it can be reused against a different workspace.
use super::{
    backup::{self, BackupFlush},
    jobs::{JobRunContext, JobRunner, JobTracker},
};
use crate::{
    contracts::{
        AppError, AppEvent, CommandOutcome, ErrorCode, EventPort, JobPort, JobRequest, Payload,
        RequestContext, WorkspaceId,
    },
    storage::{
        self,
        clock::{format_timestamp, now_ms},
        session::to_app_error,
        sha256::hex_digest,
        DatabaseKind, DbHandle, WorkspaceSession,
    },
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
mod bundle;
mod papers;
mod restore;
mod snapshot;
type Result<T = Value> = std::result::Result<T, AppError>;
const EXPORT: &str = "export.project.start";
const IMPORT: &str = "export.import.start";
const PLAN_TTL: i64 = 300_000;
const IMPORT_TTL: i64 = 600_000;
fn id() -> String {
    uuid::Uuid::now_v7().to_string()
}
fn invalid(message: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message)
}
fn conflict(message: &str) -> AppError {
    AppError::new(ErrorCode::Conflict, message)
}
fn not_found(message: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, message)
}
fn interrupted() -> AppError {
    AppError::new(ErrorCode::Interrupted, "工作区已切换，任务已取消")
}
fn integrity() -> AppError {
    AppError::new(ErrorCode::Integrity, "项目包完整性校验失败")
}
fn io(e: impl std::fmt::Display) -> AppError {
    AppError::new(
        ErrorCode::ExternalUnavailable,
        format!("读写项目包失败：{e}"),
    )
}
fn sql(e: rusqlite::Error) -> AppError {
    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
        conflict("数据记录冲突")
    } else {
        AppError::new(ErrorCode::Internal, format!("SQLite {e}"))
    }
}
fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(k))
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn flag(v: &Value, k: &str) -> Result<bool> {
    v.get(k)
        .map_or(Ok(false), |x| x.as_bool().ok_or_else(|| invalid(k)))
}
fn validate(channel: &str, args: &serde_json::Map<String, Value>) -> Result<()> {
    let allowed: &[&str] = match channel {
        "export.project.plan" => &["projectId", "format", "destDir"],
        EXPORT => &["projectId", "format", "destDir", "overwrite"],
        "export.import.inspect" => &["sourcePath"],
        IMPORT => &["planId", "newIdentity", "name"],
        "export.cancel" | "export.project.status" | "export.import.status" => &["jobId"],
        _ => return Err(invalid("unknown bundle command")),
    };
    for (key, value) in args {
        let valid = allowed.contains(&key.as_str())
            && match key.as_str() {
                "format" => matches!(value.as_str(), Some("folder" | "zip" | "tar.gz")),
                "newIdentity" | "overwrite" => value.is_boolean(),
                "name" => value.as_str().is_some_and(|s| s.chars().count() <= 200),
                k => {
                    let max = if matches!(k, "destDir" | "sourcePath") {
                        4096
                    } else {
                        64
                    };
                    value
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= max)
                }
            };
        if !valid {
            return Err(invalid("项目包参数无效").detail("field", key.as_str()));
        }
    }
    if matches!(channel, "export.project.plan" | EXPORT) && !args.contains_key("format") {
        return Err(invalid("format").detail("field", "format"));
    }
    Ok(())
}

fn locked<T>(db: &DbHandle, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    db.with(|db| Ok(f(db))).map_err(|e| to_app_error(&e))?
}
fn ensure(root: &Path, path: &Path) -> Result<()> {
    storage::workspace::ensure_inside(root, path).map_err(|_| invalid("目录包含链接或非法路径"))
}
fn absolute(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(invalid("需要绝对路径"));
    }
    let base = path
        .ancestors()
        .filter(|p| p.is_absolute())
        .last()
        .ok_or_else(|| invalid("路径不可用"))?;
    ensure(base, path)
}
fn safe_id(id: &str) -> Result<()> {
    if !storage::workspace::is_valid_id(id) {
        return Err(invalid("无效的记录 ID"));
    }
    Ok(())
}
fn free(path: &Path, bytes: u64) -> Result<u64> {
    let space = fs2::available_space(path).map_err(io)?;
    if space < bytes {
        return Err(io("可用空间不足")
            .detail("required_bytes", json!(bytes))
            .detail("free_bytes", json!(space)));
    }
    Ok(space)
}
fn encode(v: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(v).map_err(io)
}
fn now() -> String {
    format_timestamp(now_ms())
}
struct Plan {
    workspace: WorkspaceId,
    request: Value,
    view: Value,
    expires: i64,
    signature: String,
}
struct Core {
    session: Arc<WorkspaceSession>,
    events: Arc<dyn EventPort>,
    flush: Option<Arc<dyn BackupFlush>>,
    plans: Mutex<BTreeMap<String, Arc<Plan>>>,
    operation: Mutex<()>,
}
impl Core {
    fn cache(&self, plan: Plan) -> Arc<Plan> {
        let mut plans = self.plans.lock().unwrap_or_else(|e| e.into_inner());
        plans.retain(|_, p| p.expires > now_ms() && p.workspace == plan.workspace);
        if plans.len() >= 128 {
            plans.pop_first();
        }
        let plan = Arc::new(plan);
        plans.insert(text(&plan.view, "planId").into(), plan.clone());
        plan
    }
    fn find(&self, workspace: &WorkspaceId, key: &str) -> Result<Arc<Plan>> {
        self.plans
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .filter(|p| p.expires > now_ms() && &p.workspace == workspace)
            .cloned()
            .ok_or_else(|| not_found("项目包计划已过期，请重新检查"))
    }
    fn export_plan(&self, workspace: &WorkspaceId, v: &Value) -> Result<Arc<Plan>> {
        let mut request = v.clone();
        request
            .as_object_mut()
            .ok_or_else(|| invalid("request"))?
            .remove("overwrite");
        let active = self
            .plans
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .rev()
            .find(|p| {
                p.expires > now_ms()
                    && &p.workspace == workspace
                    && p.request == request
                    && !Path::new(text(&p.view, "destination")).exists()
            })
            .cloned();
        if let Some(p) = active {
            return Ok(p);
        }
        let view = snapshot::plan(self, workspace, &request)?;
        Ok(self.cache(Plan {
            workspace: workspace.clone(),
            request,
            view,
            expires: now_ms() + PLAN_TTL,
            signature: String::new(),
        }))
    }
    fn root(&self, workspace: &WorkspaceId) -> Result<PathBuf> {
        let root = self.session.root().ok_or_else(interrupted)?;
        self.check(workspace)?;
        Ok(root)
    }
    fn check(&self, workspace: &WorkspaceId) -> Result<()> {
        self.session
            .ensure_generation(workspace)
            .map_err(|_| interrupted())
    }
    fn global(&self, workspace: &WorkspaceId) -> Result<Arc<DbHandle>> {
        self.session
            .handle(workspace, DatabaseKind::Global)
            .map_err(|e| to_app_error(&e))
    }
}
struct Runner {
    core: Arc<Core>,
    kind: &'static str,
}
impl JobRunner for Runner {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn run(&self, ctx: &JobRunContext) -> Result {
        let workspace = WorkspaceId::new(ctx.workspace().ok_or_else(interrupted)?);
        let args = Value::Object(ctx.payload().clone());
        let plan = self.core.find(&workspace, required(&args, "planId")?)?;
        let _lease = self
            .core
            .operation
            .try_lock()
            .map_err(|_| conflict("已有导入或导出任务正在运行"))?;
        ctx.stage("准备项目包", 2.)?;
        self.core.check(&workspace)?;
        if self.kind == EXPORT {
            if let Some(flush) = &self.core.flush {
                flush.confirm_backup()?
            }
            snapshot::run(&self.core, ctx, &plan)
        } else {
            restore::run(&self.core, ctx, &plan, &args)
        }
    }
}
pub struct ExportEngine {
    core: Arc<Core>,
    tracker: Arc<JobTracker>,
}
impl ExportEngine {
    pub fn new(
        session: Arc<WorkspaceSession>,
        tracker: Arc<JobTracker>,
        events: Arc<dyn EventPort>,
        flush: Option<Arc<dyn BackupFlush>>,
    ) -> Self {
        let core = Arc::new(Core {
            session,
            events,
            flush,
            plans: Mutex::default(),
            operation: Mutex::new(()),
        });
        for kind in [EXPORT, IMPORT] {
            tracker
                .register_runner(Arc::new(Runner {
                    core: core.clone(),
                    kind,
                }))
                .expect("project bundle runners register once");
        }
        Self { core, tracker }
    }
    pub fn command(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome> {
        ctx.check_cancelled()?;
        let workspace = ctx
            .workspace()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "请打开工作区"))?;
        self.core.check(workspace)?;
        let args = payload.object()?;
        validate(channel, args)?;
        let v = Value::Object(args.clone());
        let data = match channel {
            "export.project.plan" => self.core.export_plan(workspace, &v)?.view.clone(),
            "export.import.inspect" => {
                let plan = restore::check(&self.core, workspace, &v, &|| {
                    ctx.check_cancelled()?;
                    self.core.check(workspace)
                })?;
                self.core.cache(plan).view.clone()
            }
            EXPORT | IMPORT => {
                let (kind, args) = if channel == EXPORT {
                    if flag(&v, "overwrite")? {
                        return Err(invalid("不支持覆盖已有项目包").detail("field", "overwrite"));
                    }
                    let p = self.core.export_plan(workspace, &v)?;
                    (
                        EXPORT,
                        json!({"planId":p.view["planId"],"projectId":p.view["projectId"],"actor":ctx.actor()}),
                    )
                } else {
                    let p = self.core.find(workspace, required(&v, "planId")?)?;
                    if p.view["canImport"] != true {
                        return Err(integrity());
                    }
                    let copy = flag(&v, "newIdentity")?;
                    if !copy && p.view["idConflict"] == true {
                        return Err(conflict("项目 ID 已存在，请选择导入为新项目"));
                    }
                    (
                        IMPORT,
                        json!({"planId":p.view["planId"],"newIdentity":copy,"name":v["name"],"actor":ctx.actor()}),
                    )
                };
                let job = self.tracker.start(
                    ctx,
                    JobRequest {
                        kind: kind.into(),
                        payload: args.as_object().unwrap().clone(),
                    },
                )?;
                json!({"jobId":job.as_str()})
            }
            "export.cancel" | "export.project.status" | "export.import.status" => {
                self.status(workspace, channel, required(&v, "jobId")?)?
            }
            _ => return Err(invalid("unknown bundle command")),
        };
        Ok(CommandOutcome::data(data))
    }
    fn status(&self, workspace: &WorkspaceId, channel: &str, id: &str) -> Result {
        let db = self.core.global(workspace)?;
        let row =
            locked(&db, |db| {
                db.query_row(
                "SELECT id,tool,project_id,client_id,state,progress,stage,read_only,params_json,
                        result_json,error_json,created_at,started_at,finished_at,trace_id
                 FROM mcp_job WHERE id=? AND tool IN (?,?,?,?)",
                [id, EXPORT, IMPORT, "project_export", "project_import_confirm"],
                super::commands::job_row
            ).optional().map_err(sql)
            })?;
        let Some(row) = row else {
            return if channel == "export.cancel" {
                Ok(json!({"cancelled":false}))
            } else {
                Err(not_found("bundle job"))
            };
        };
        let import = matches!(text(&row, "tool"), IMPORT | "project_import_confirm");
        if channel == "export.cancel" {
            if !matches!(text(&row, "state"), "queued" | "running") {
                return Ok(json!({"cancelled":false}));
            }
            return match self.tracker.cancel(id) {
                Ok(()) => Ok(json!({"cancelled":true})),
                Err(e) if e.code() == ErrorCode::Conflict => Ok(json!({"cancelled":false})),
                Err(e) => Err(e),
            };
        }
        if import != (channel == "export.import.status") {
            return Err(not_found("bundle job"));
        }
        let mut result = json!({"jobId":id,"state":row["state"],"percent":row["progress"],"stage":row["stage"],"error":row["error"]["message"].as_str().or_else(||row["error"].as_str())});
        if import {
            result["finishedAt"] = row["finishedAt"].clone();
            result["result"] = row["result"].clone()
        } else {
            result["artifact"] = row["result"].clone()
        }
        Ok(result)
    }
}
