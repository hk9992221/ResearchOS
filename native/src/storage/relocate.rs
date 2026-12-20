//! Move an open workspace without modifying the original tree. A renderer
//! flush precedes the snapshot, and writer locks cover the entire copy.
use super::{
    commands::{RememberRoot, ValidateTarget},
    generation, open_read_only,
    session::{now_timestamp, to_app_error},
    snapshot, workspace, FlushPort, FlushReason, MigrationPlan, StorageError, WorkspaceSession,
};
use crate::contracts::{AppError, ErrorCode, WorkspaceId};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

type Result<T> = std::result::Result<T, AppError>;
fn invalid(message: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message)
}
fn conflict(message: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::Conflict, message)
}
fn io(e: std::io::Error) -> AppError {
    conflict(format!("搬迁文件失败：{e}"))
}
fn database(e: StorageError) -> AppError {
    to_app_error(&e)
}
fn strict_root(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().len() > 4096
        || !path.is_absolute()
        || path.file_name().is_none()
        || path
            .components()
            .any(|p| matches!(p, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid("请选择绝对路径，不能包含上级目录"));
    }
    let parent = path.parent().ok_or_else(|| invalid("请选择工作区目录"))?;
    let parent =
        workspace::normalize_root(parent).map_err(|_| invalid("目标目录的上级目录不存在"))?;
    if !parent.is_dir() {
        return Err(invalid("目标目录的上级路径不是目录"));
    }
    let leaf = path
        .file_name()
        .ok_or_else(|| invalid("工作区目录名无效"))?;
    if cfg!(windows)
        && (leaf.to_string_lossy().contains(':') || leaf.to_string_lossy().ends_with(['.', ' ']))
    {
        return Err(invalid("目录名无效"));
    }
    let target = parent.join(leaf);
    workspace::reject_link(&target).map_err(database)?;
    if target.try_exists().map_err(io)? {
        if !target.is_dir() {
            return Err(invalid("目标路径不是目录"));
        }
        workspace::normalize_root(&target).map_err(database)
    } else {
        Ok(target)
    }
}
fn is_parent(parent: &Path, child: &Path) -> bool {
    if cfg!(windows) {
        PathBuf::from(child.to_string_lossy().to_lowercase())
            .starts_with(parent.to_string_lossy().to_lowercase())
    } else {
        child.starts_with(parent)
    }
}
fn validate(source: &Path, requested: &Path, policy: &Option<ValidateTarget>) -> Result<PathBuf> {
    if let Some(check) = policy {
        check(requested)?;
    }
    let target = strict_root(requested)?;
    if let Some(check) = policy {
        check(&target)?;
    }
    if is_parent(&target, source) || is_parent(source, &target) {
        return Err(invalid("不能在原工作区、上级目录或其子目录中搬迁"));
    }
    if !workspace::is_dir_empty(&target).map_err(database)? {
        return Err(conflict("目标目录非空"));
    }
    Ok(target)
}
fn available(target: &Path) -> Result<u64> {
    let dir = if target.is_dir() {
        target
    } else {
        target.parent().ok_or_else(|| invalid("目录无效"))?
    };
    fs2::available_space(dir).map_err(io)
}
fn enough(free: u64, bytes: u64) -> bool {
    free >= bytes.saturating_add(bytes.div_ceil(10))
}
fn scan(source: &Path) -> Result<workspace::ScanReport> {
    let scan = workspace::scan_workspace(source).map_err(database)?;
    if let Some(problem) = scan
        .warnings
        .iter()
        .find(|s| !s.starts_with("symlink not followed: "))
    {
        return Err(conflict(format!("无法完整读取工作区：{problem}")));
    }
    Ok(scan)
}
fn plan_view(source: &Path, target: &Path, scan: &workspace::ScanReport, free: u64) -> Value {
    let mut items = Vec::new();
    for (kind, name) in [
        ("copy-db", "global.db"),
        ("copy-notes", "projects"),
        ("copy-papers", "library"),
        ("rewrite-paths", "exports"),
    ] {
        let prefix = format!("{name}/");
        let bytes = scan
            .entries
            .iter()
            .filter(|e| e.relative_path == name || e.relative_path.starts_with(&prefix))
            .map(|e| e.bytes)
            .sum::<u64>();
        if bytes != 0 {
            items.push(json!({"kind":kind,"relativePath":name,"bytes":bytes,"action":"create"}));
        }
    }
    items.push(json!({"kind":"verify","relativePath":".researchos","bytes":0,"action":"create"}));
    json!({"sourceRoot":source,"targetRoot":target,"canProceed":enough(free,scan.total_bytes),
        "requiredBytes":scan.total_bytes,"freeBytes":free,"items":items,"warnings":scan.warnings})
}

/// Share one transition lock between create, close, open, planning and the
/// worker thread. It is released on every error path, including spawn failure.
pub(super) struct Transition(Arc<AtomicBool>);
impl Drop for Transition {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release)
    }
}
#[derive(Default)]
pub(super) struct Jobs {
    busy: Arc<AtomicBool>,
    records: Mutex<VecDeque<Arc<Job>>>,
}
impl Jobs {
    pub(super) fn reserve(&self) -> Result<Transition> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| conflict("工作区正在切换或搬迁"))?;
        Ok(Transition(self.busy.clone()))
    }
    pub(super) fn lookup(&self, id: &str, cancel: bool) -> Result<Value> {
        if id.is_empty() || id.len() > 128 {
            return Err(invalid("任务 ID 无效"));
        }
        let records = self
            .records
            .lock()
            .map_err(|_| conflict("无法读取迁移任务"))?;
        let job = records.iter().find(|job| job.id == id).ok_or_else(|| {
            AppError::new(ErrorCode::NotFound, "没有该迁移任务").detail("jobId", id)
        })?;
        let mut info = job.lock();
        if cancel {
            if !info.committed && info.state == "running" {
                info.stop = true
            }
            return Ok(Value::Null);
        }
        Ok(
            json!({"jobId":id,"state":info.state,"currentStep":info.step,"processedBytes":info.bytes,"totalBytes":info.total,
            "error":info.error,"startedAt":job.started,"finishedAt":info.finished}),
        )
    }
    pub(super) fn prepare(
        &self,
        host: Host,
        id: WorkspaceId,
        requested: &Path,
        start: bool,
    ) -> Result<Value> {
        let transition = self.reserve()?;
        host.session.ensure_generation(&id).map_err(database)?;
        let source = host
            .session
            .root()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "没有打开工作区"))?;
        let target = validate(&source, requested, &host.validate)?;
        let size = scan(&source)?;
        let free = available(&target)?;
        if !start {
            return Ok(plan_view(&source, &target, &size, free));
        }
        if !enough(free, size.total_bytes) {
            return Err(conflict("目标卷空间不足"));
        }
        let job = Arc::new(Job::new(size.total_bytes));
        let job_id = job.id.clone();
        let mut records = self
            .records
            .lock()
            .map_err(|_| conflict("无法创建迁移任务"))?;
        let run = job.clone();
        std::thread::Builder::new()
            .name("workspace-move".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    host.run(&run, &id, &source, &target)
                }))
                .unwrap_or_else(|_| Err(AppError::new(ErrorCode::Internal, "搬迁任务意外中断")));
                run.finish(result, transition);
            })
            .map_err(io)?;
        records.push_back(job);
        while records.len() > 128 {
            records.pop_front();
        }
        Ok(json!({"jobId":job_id}))
    }
}

struct Progress {
    state: &'static str,
    step: String,
    bytes: u64,
    total: u64,
    error: Option<String>,
    finished: Option<String>,
    stop: bool,
    committed: bool,
}
struct Job {
    id: String,
    started: String,
    progress: Mutex<Progress>,
}
impl Job {
    fn new(total: u64) -> Self {
        Self {
            id: uuid::Uuid::now_v7().to_string(),
            started: now_timestamp(),
            progress: Mutex::new(Progress {
                state: "running",
                step: "probe".into(),
                bytes: 0,
                total,
                error: None,
                finished: None,
                stop: false,
                committed: false,
            }),
        }
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn update(&self, f: impl FnOnce(&mut Progress)) -> Result<()> {
        let mut info = self.lock();
        if info.stop {
            return Err(AppError::new(ErrorCode::Interrupted, "已取消工作区搬迁"));
        }
        f(&mut info);
        Ok(())
    }
    fn step(&self, name: &str) -> Result<()> {
        self.update(|v| v.step = name.into())
    }
    fn copied(&self, n: u64) -> Result<()> {
        self.update(|v| v.bytes = v.bytes.saturating_add(n).min(v.total))
    }
    fn finish(&self, result: Result<()>, transition: Transition) {
        let mut info = self.lock();
        match result {
            Ok(()) => {
                info.state = "succeeded";
                info.step = "done".into();
                info.bytes = info.total
            }
            Err(err) => {
                info.state = if info.stop && err.code() == ErrorCode::Interrupted {
                    "cancelled"
                } else {
                    "failed"
                };
                info.error = Some(err.message().into())
            }
        }
        info.finished = Some(now_timestamp());
        drop(transition);
    }
}

pub(super) struct Host {
    pub session: Arc<WorkspaceSession>,
    pub flush: Option<Arc<dyn FlushPort>>,
    pub validate: Option<ValidateTarget>,
    pub remember: Option<RememberRoot>,
}
impl Host {
    fn run(&self, job: &Job, id: &WorkspaceId, source: &Path, target: &Path) -> Result<()> {
        job.step("lock")?;
        self.session.ensure_generation(id).map_err(database)?;
        self.flush
            .as_ref()
            .ok_or_else(|| AppError::new(ErrorCode::Internal, "未配置工作区保存确认"))?
            .confirm(FlushReason::SwitchWorkspace)?;
        job.step("probe")?;
        // The session guard reinstates the exact prior generation on failure.
        let _suspended = self.session.suspend(id).map_err(database)?;
        if validate(source, target, &self.validate)? != target {
            return Err(conflict("目标目录已变化"));
        }
        let plans = generation::preflight_workspace(source).map_err(database)?;
        if plans.values().any(|p| !p.is_empty()) {
            return Err(conflict("源数据库结构已变化，请重新打开工作区"));
        }
        let _writers = generation::freeze(source, &plans).map_err(database)?;
        let report = scan(source)?;
        if !enough(available(target)?, report.total_bytes) {
            return Err(conflict("目标卷空间不足"));
        }
        job.update(|v| {
            v.step = "copy".into();
            v.total = report.total_bytes
        })?;
        let destination = Destination::open(target)?;
        let stage = tempfile::Builder::new()
            .prefix(".researchos-move-")
            .tempdir_in(target)
            .map_err(io)?;
        copy_and_verify(source, stage.path(), &plans, &report, job)?;
        if let Some(check) = &self.validate {
            check(target)?;
        }
        destination.check(stage.path())?;
        job.update(|v| {
            v.committed = true;
            v.step = "commit".into()
        })?;
        destination.publish(stage.path(), || {
            job.step("reopen")?;
            self.session.open(target).map_err(database)?;
            Ok(())
        })?;
        // A preference failure after publishing must never delete a workspace
        // already open in the application.
        if let Some(remember) = &self.remember {
            remember(&self.session).map_err(|e| {
                conflict(format!(
                    "工作区已搬迁并打开，无法保存启动位置：{}",
                    e.message()
                ))
            })?;
        }
        Ok(())
    }
}

type Databases = BTreeMap<PathBuf, MigrationPlan>;
fn transient(path: &Path, plans: &Databases) -> bool {
    let Some((base, suffix)) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|v| v.rsplit_once('-'))
    else {
        return false;
    };
    matches!(suffix, "wal" | "shm" | "journal") && plans.contains_key(&path.with_file_name(base))
}
/// Hash streaming input and optionally tee it to a newly created file.
fn stream(file: &Path, mut out: Option<&mut File>, job: &Job) -> Result<(u64, [u8; 32])> {
    use sha2::{Digest, Sha256};
    let mut source = File::open(file).map_err(io)?;
    if !source.metadata().map_err(io)?.is_file() {
        return Err(conflict("不能搬迁非普通文件"));
    }
    let mut digest = Sha256::new();
    let mut size = 0u64;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        job.update(|_| ())?;
        let n = source.read(&mut buffer).map_err(io)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
        if let Some(to) = out.as_deref_mut() {
            to.write_all(&buffer[..n]).map_err(io)?;
            job.copied(n as u64)?;
        }
        size += n as u64;
    }
    Ok((size, digest.finalize().into()))
}
fn copy_and_verify(
    source: &Path,
    stage: &Path,
    plans: &Databases,
    report: &workspace::ScanReport,
    job: &Job,
) -> Result<()> {
    let mut manifest = BTreeMap::new();
    for entry in &report.entries {
        if entry.kind == "symlink" {
            continue;
        }
        let rel = Path::new(&entry.relative_path);
        job.step(&entry.relative_path)?;
        let from = source.join(rel);
        let to = stage.join(rel);
        workspace::ensure_inside(source, &from).map_err(database)?;
        workspace::ensure_inside(stage, &to).map_err(database)?;
        if entry.kind == "directory" {
            fs::create_dir(&to).map_err(io)?;
        } else if transient(rel, plans) {
            job.copied(entry.bytes)?;
        } else if let Some(plan) = plans.get(rel) {
            let conn = open_read_only(&from, plan.kind).map_err(database)?;
            File::create_new(&to).map_err(io)?;
            snapshot::online_backup(&conn, &to)
                .map_err(|e| conflict(format!("不能复制数据库 {}：{e}", entry.relative_path)))?;
            snapshot::fsync_file(&to).map_err(io)?;
            snapshot::verify_snapshot(&to, plan.kind, plan.from).map_err(database)?;
            let saved = open_read_only(&to, plan.kind).map_err(database)?;
            if super::read_history(&conn).map_err(database)?
                != super::read_history(&saved).map_err(database)?
            {
                return Err(conflict("数据库迁移记录校验失败"));
            }
            job.copied(entry.bytes)?;
        } else {
            let metadata = fs::symlink_metadata(&from).map_err(io)?;
            if !metadata.is_file() || workspace::is_link(&metadata) {
                return Err(conflict("工作区文件类型已变化"));
            }
            let mut output = File::create_new(&to).map_err(io)?;
            let stamp = stream(&from, Some(&mut output), job)?;
            if stamp.0 != entry.bytes {
                return Err(conflict("工作区文件在复制时发生变化"));
            }
            output
                .set_modified(metadata.modified().map_err(io)?)
                .map_err(io)?;
            output.set_permissions(metadata.permissions()).map_err(io)?;
            output.sync_all().map_err(io)?;
            manifest.insert(rel, stamp);
        }
        snapshot::fsync_parent(&to);
    }
    job.step("verify")?;
    for (relative, stamp) in manifest {
        for root in [stage, source] {
            let path = root.join(relative);
            workspace::ensure_inside(root, &path).map_err(database)?;
            if stream(&path, None, job)? != stamp {
                return Err(conflict(format!("文件校验失败：{}", relative.display())));
            }
        }
    }
    if &generation::preflight_workspace(stage).map_err(database)? != plans {
        return Err(conflict("目标工作区数据库校验失败"));
    }
    let contents = |scan: &workspace::ScanReport| {
        scan.entries
            .iter()
            .filter(|e| !transient(Path::new(&e.relative_path), plans) && e.kind != "symlink")
            .map(|e| (e.relative_path.clone(), e.kind))
            .collect::<Vec<_>>()
    };
    let original = contents(report);
    if contents(&scan(source)?) != original || contents(&scan(stage)?) != original {
        return Err(conflict("工作区目录在搬迁中发生变化"));
    }
    Ok(())
}

struct Destination<'a> {
    path: &'a Path,
    created: bool,
}
impl<'a> Destination<'a> {
    fn open(path: &'a Path) -> Result<Self> {
        let created = !path.try_exists().map_err(io)?;
        if created {
            fs::create_dir(path).map_err(io)?;
        }
        let destination = Self { path, created };
        if strict_root(path)? != path || !workspace::is_dir_empty(path).map_err(database)? {
            return Err(conflict("目标目录已变化"));
        }
        Ok(destination)
    }
    fn check(&self, stage: &Path) -> Result<()> {
        if strict_root(self.path)? != self.path {
            return Err(conflict("目标目录位置已变化"));
        }
        workspace::ensure_inside(self.path, stage).map_err(database)?;
        for child in fs::read_dir(self.path).map_err(io)? {
            let child = child.map_err(io)?;
            if child.path() != stage
                && !matches!(
                    child.file_name().to_str(),
                    Some("desktop.ini" | ".DS_Store")
                )
            {
                return Err(conflict("目标目录出现了其他文件"));
            }
        }
        Ok(())
    }
    /// Publish the marker last. Reverse only the entries we have moved if
    /// reopening fails. A concurrent file outside staging is never removed.
    fn publish(&self, stage: &Path, reopen: impl FnOnce() -> Result<()>) -> Result<()> {
        let mut entries = fs::read_dir(stage)
            .map_err(io)?
            .map(|item| item.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io)?;
        entries.sort_by_key(|entry| entry == ".researchos");
        let mut moved = Vec::new();
        let result = (|| {
            for name in entries {
                let path = self.path.join(&name);
                if fs::symlink_metadata(&path).is_ok() {
                    return Err(conflict("目标目录存在同名文件"));
                }
                fs::rename(stage.join(&name), &path).map_err(io)?;
                moved.push(name);
            }
            snapshot::fsync_parent(stage);
            reopen()
        })();
        if let Err(error) = result {
            for name in moved.into_iter().rev() {
                fs::rename(self.path.join(&name), stage.join(&name)).map_err(|e| {
                    conflict(format!(
                        "搬迁未完成，原工作区仍可用，请核对目标目录：{error} ({e})"
                    ))
                })?;
            }
            return Err(error);
        }
        Ok(())
    }
}
impl Drop for Destination<'_> {
    fn drop(&mut self) {
        // Remove only an empty directory created by this attempt.
        if self.created {
            let _ = fs::remove_dir(self.path);
        }
    }
}
