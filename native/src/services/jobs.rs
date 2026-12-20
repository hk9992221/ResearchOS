//! The single job tracker: progress, cancellation and the terminal state of
//! every job this build runs.
//!
//! There is exactly one owner of a job's lifecycle. `JobPort::start` records the
//! job and hands it to a worker thread; the worker may only publish progress
//! through [`JobRunContext::stage`] / [`JobRunContext::report`], which enforce a
//! monotonic percentage and check the cancellation token at every stage
//! boundary. A runner that returns after its token was cancelled can therefore
//! never turn into `Succeeded`; the tracker classifies it as `Cancelled` and
//! drops the runner's value.
//!
//! Results are workspace-generation bound: the generation that was open when
//! the job started is compared with the live one before a result is accepted.
//! A result produced for a replaced generation is discarded and the job ends
//! `Cancelled`, so a switch can never leak one workspace's output into another.
//!
//! `job.progress` and `job.done` go through the injected [`EventPort`] using the
//! shared event names in `packages/shared/src/ipc.ts`. Audit rows are written to
//! `mcp_job` in the workspace's `global.db` through A1's session, never through
//! a second connection; a row is skipped when the generation changed, and the
//! in-memory state machine stays authoritative for the running process.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::contracts::{
    AppError, AppEvent, CancellationToken, ErrorCode, EventPort, JobId, JobPort, JobRequest,
    JobSnapshot, JobState, RequestContext, WorkspaceId, WorkspacePort,
};
use crate::storage::session::to_app_error;
use crate::storage::{DatabaseKind, StorageCode, StorageError, WorkspaceSession};

/// Terminal job event name from `packages/shared/src/ipc.ts`.
pub const JOB_DONE_EVENT: &str = "job.done";
/// Progress event name from `packages/shared/src/ipc.ts`.
pub const JOB_PROGRESS_EVENT: &str = "job.progress";

/// A job kind one domain registers with the tracker. `run` executes on the
/// worker thread and may block; it must call [`JobRunContext::stage`] between
/// meaningful steps so cancellation and progress are real.
pub trait JobRunner: Send + Sync {
    fn kind(&self) -> &'static str;
    fn run(&self, ctx: &JobRunContext) -> Result<Value, AppError>;
}

/// The handle a runner gets. It is the only way to publish progress, and every
/// publication checks the job's cancellation token first.
pub struct JobRunContext {
    inner: Arc<Inner>,
    entry: Arc<Entry>,
    job_request: JobRequest,
}

impl JobRunContext {
    pub fn job_id(&self) -> &str {
        &self.entry.job_id
    }

    pub fn kind(&self) -> &str {
        &self.job_request.kind
    }

    pub fn payload(&self) -> &Map<String, Value> {
        &self.job_request.payload
    }

    /// The workspace generation the job was started for.
    pub fn workspace(&self) -> Option<&str> {
        self.entry.workspace.as_deref()
    }

    pub fn is_cancelled(&self) -> bool {
        self.entry.request.is_cancelled() || self.entry.token.is_cancelled()
    }

    /// A stage boundary: refuse to continue after cancellation, otherwise
    /// publish `stage` at `percent`.
    pub fn stage(&self, stage: &str, percent: f32) -> Result<(), AppError> {
        self.check()?;
        self.report(stage, percent);
        Ok(())
    }

    /// Publishes progress without checking cancellation. Only for a final
    /// status line (`失败`/`已取消`) where no further work follows.
    pub fn report(&self, stage: &str, percent: f32) -> JobSnapshot {
        let mut snapshot = self
            .entry
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if snapshot.state == JobState::Queued {
            snapshot.state = JobState::Running;
            snapshot.stage = stage.to_owned();
        }
        let requested = percent.clamp(0.0, 100.0);
        snapshot.percent = snapshot.percent.max(requested);
        if !stage.is_empty() {
            snapshot.stage = stage.to_owned();
        }
        let published = snapshot.clone();
        drop(snapshot);
        self.inner.emit_progress(&published);
        self.inner.audit_progress(&self.entry, &published);
        published
    }

    pub fn check(&self) -> Result<(), AppError> {
        if self.entry.request.is_cancelled() || self.entry.token.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::Interrupted,
                format!("job {} was cancelled", self.entry.job_id),
            ));
        }
        Ok(())
    }

    fn generation_changed(&self) -> bool {
        match (&self.entry.workspace, &self.inner.workspace) {
            (Some(captured), Some(port)) => {
                port.current().as_ref().map(|id| id.as_str().to_owned()) != Some(captured.clone())
            }
            // The workspace was closed under the job: its output belongs to a
            // generation that no longer exists.
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
}

/// Progress publication for a job whose work a domain executes itself.
///
/// `JobPort::start` allocates the id; when no runner is registered for the
/// kind the job is *delegated*: it stays `Queued` until the domain reports
/// progress or finishes it. This keeps one id source and one snapshot, so
/// `snapshot()` and the `job.progress`/`job.done` events never disagree.
pub trait JobProgressPort: Send + Sync {
    /// Publishes a stage boundary. Percent is monotonic; a terminal job is
    /// `CONFLICT`, an unknown id is `NOT_FOUND`.
    fn report(&self, job_id: &str, percent: f32, stage: &str) -> Result<JobSnapshot, AppError>;

    /// Persist the delegated operation's payload together with the terminal state.
    fn complete_with_result(&self, job_id: &str, _value: Value) -> Result<(), AppError> {
        self.complete(job_id, JobState::Succeeded, None)
    }

    /// Ends a delegated job. Only `Succeeded`/`Failed`/`Cancelled` are accepted.
    fn complete(
        &self,
        job_id: &str,
        state: JobState,
        error: Option<AppError>,
    ) -> Result<(), AppError>;
}

/// The recorded end of a job. `wait` returns it only after the worker thread
/// has been joined, so a caller that sees it knows the job's resources are gone.
#[derive(Clone, Debug)]
pub struct JobTerminal {
    pub snapshot: JobSnapshot,
    pub result: Option<Result<Value, AppError>>,
}

impl JobTerminal {
    /// The runner's value, or the failure that ended the job.
    pub fn value(&self) -> Result<Value, AppError> {
        match &self.result {
            Some(Ok(value)) => Ok(value.clone()),
            Some(Err(error)) => Err(error.clone()),
            None => Err(AppError::new(
                ErrorCode::Interrupted,
                self.snapshot.error.clone().unwrap_or_else(|| {
                    format!("job {} ended without a result", self.snapshot.job_id)
                }),
            )),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.snapshot.state == JobState::Cancelled
    }
}

struct Entry {
    job_id: String,
    /// Generation the job was started for; `None` for workspace-free jobs.
    workspace: Option<String>,
    /// No runner: the domain drives progress through [`JobProgressPort`].
    delegated: AtomicBool,
    /// Own signal, cancelled by `JobPort::cancel`.
    token: CancellationToken,
    /// The request's signal, so a cancelled IPC request cancels its job.
    request: CancellationToken,
    snapshot: Mutex<JobSnapshot>,
    finished_at: Mutex<Option<String>>,
    terminal: Mutex<Option<JobTerminal>>,
    done: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl Entry {
    fn new(job_id: String, workspace: Option<String>, request: CancellationToken) -> Self {
        Self {
            job_id,
            workspace,
            delegated: AtomicBool::new(false),
            token: CancellationToken::new(),
            request,
            snapshot: Mutex::new(JobSnapshot {
                job_id: String::new(),
                state: JobState::Queued,
                percent: 0.0,
                stage: "等待执行".to_owned(),
                error: None,
            }),
            finished_at: Mutex::new(None),
            terminal: Mutex::new(None),
            done: Condvar::new(),
            handle: Mutex::new(None),
        }
    }
}

struct Inner {
    events: Arc<dyn EventPort>,
    workspace: Option<Arc<dyn WorkspacePort>>,
    session: Option<Arc<WorkspaceSession>>,
    runners: Mutex<BTreeMap<String, Arc<dyn JobRunner>>>,
    jobs: Mutex<BTreeMap<String, Arc<Entry>>>,
    counter: AtomicU64,
    salt: u64,
}

impl Inner {
    fn next_job_id(&self) -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let counter = self.counter.fetch_add(1, Ordering::SeqCst);
        format!("job-{millis:013}-{counter:04}-{:08x}", self.salt)
    }

    fn emit_progress(&self, snapshot: &JobSnapshot) {
        let mut payload = Map::new();
        payload.insert("jobId".to_owned(), Value::String(snapshot.job_id.clone()));
        payload.insert("percent".to_owned(), Value::from(snapshot.percent as f64));
        payload.insert("stage".to_owned(), Value::String(snapshot.stage.clone()));
        if let Ok(event) = AppEvent::new(JOB_PROGRESS_EVENT, payload) {
            self.events.emit(&event);
        }
    }

    fn emit_done(&self, snapshot: &JobSnapshot, error: Option<&AppError>) {
        let mut payload = Map::new();
        payload.insert("jobId".to_owned(), Value::String(snapshot.job_id.clone()));
        payload.insert(
            "state".to_owned(),
            Value::String(state_str(snapshot.state).to_owned()),
        );
        if let Some(error) = error {
            match serde_json::to_value(error.to_shape()) {
                Ok(shape) => {
                    payload.insert("error".to_owned(), shape);
                }
                Err(_) => {}
            }
        }
        if let Ok(event) = AppEvent::new(JOB_DONE_EVENT, payload) {
            self.events.emit(&event);
        }
    }

    fn handle(
        &self,
        workspace: Option<&str>,
    ) -> Result<Option<Arc<crate::storage::DbHandle>>, AppError> {
        let (Some(captured), Some(session)) = (workspace, self.session.as_ref()) else {
            return Ok(None);
        };
        if let Some(port) = &self.workspace {
            if port.current().as_ref().map(|id| id.as_str().to_owned()) != Some(captured.to_owned())
            {
                return Ok(None);
            }
        }
        let id = WorkspaceId::new(captured);
        match session.handle(&id, DatabaseKind::Global) {
            Ok(handle) => Ok(Some(handle)),
            Err(error) if error.code() == StorageCode::NotWorkspace => Ok(None),
            Err(error) => Err(to_app_error(&error)),
        }
    }

    fn audit_start(
        &self,
        entry: &Entry,
        job_request: &JobRequest,
        ctx: &RequestContext,
    ) -> Result<(), AppError> {
        let Some(handle) = self.handle(entry.workspace.as_deref())? else {
            return Ok(());
        };
        let created = now_timestamp();
        let params_json = serde_json::to_string(&scrub_params(&job_request.payload)).ok();
        let project = job_request
            .payload
            .get("projectId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        handle
            .with(|conn| {
                conn.execute(
                    "INSERT INTO mcp_job (id, tool, project_id, client_id, state, progress, stage, read_only, params_json, created_at) \
                     VALUES (?1, ?2, ?3, ?7, 'queued', 0, ?4, ?8, ?5, ?6)",
                    params![
                        entry.job_id,
                        ctx.mcp_principal().map(|p|p.1).unwrap_or(&job_request.kind),
                        project,
                        "等待执行",
                        params_json,
                        created,
                        ctx.mcp_principal().map_or("desktop",|p|p.0),
                        ctx.mcp_principal().is_some_and(|p|p.2)
                    ],
                )
                .map(|_| ())
                .map_err(storage_internal)
            })
            .map_err(|error| to_app_error(&error))?;
        // A request that was already cancelled while starting still records the
        // job, then ends Cancelled; nothing else uses the id.
        let _ = ctx;
        Ok(())
    }

    fn audit_progress(&self, entry: &Entry, snapshot: &JobSnapshot) {
        let Ok(Some(handle)) = self.handle(entry.workspace.as_deref()) else {
            return;
        };
        let _ = handle.with(|conn| {
            conn.execute(
                "UPDATE mcp_job SET state = ?1, progress = ?2, stage = ?3, started_at = COALESCE(started_at, ?4) WHERE id = ?5",
                params![
                    state_str(snapshot.state),
                    snapshot.percent.round() as i64,
                    snapshot.stage,
                    now_timestamp(),
                    snapshot.job_id
                ],
            )
            .map(|_| ())
            .map_err(storage_internal)
        });
    }

    fn audit_terminal(
        &self,
        entry: &Entry,
        snapshot: &JobSnapshot,
        error: Option<&AppError>,
        result: Option<&Value>,
    ) {
        let Ok(Some(handle)) = self.handle(entry.workspace.as_deref()) else {
            return;
        };
        let error_json = error.and_then(|error| serde_json::to_string(&error.to_shape()).ok());
        let result_json = result.and_then(|value| serde_json::to_string(value).ok());
        let _ = handle.with(|conn| {
            conn.execute(
                "UPDATE mcp_job SET state = ?1, progress = ?2, stage = ?3, finished_at = ?4, error_json = ?5, result_json = ?6 WHERE id = ?7",
                params![
                    state_str(snapshot.state),
                    snapshot.percent.round() as i64,
                    snapshot.stage,
                    now_timestamp(),
                    error_json,
                    result_json,
                    snapshot.job_id
                ],
            )
            .map(|_| ())
            .map_err(storage_internal)
        });
    }

    fn load_snapshot(&self, job_id: &str) -> Result<JobSnapshot, AppError> {
        let Some(session) = self.session.as_ref() else {
            return Err(job_not_found(job_id));
        };
        let Some(id) = session.current() else {
            return Err(job_not_found(job_id));
        };
        let handle = session
            .handle(&id, DatabaseKind::Global)
            .map_err(|e| to_app_error(&e))?;
        let row: Option<(String, i64, String, Option<String>)> = handle
            .with(|conn| {
                conn.query_row(
                    "SELECT state, progress, stage, error_json FROM mcp_job WHERE id = ?1",
                    params![job_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()
                .map_err(storage_internal)
            })
            .map_err(|e| to_app_error(&e))?;
        let Some((state, progress, stage, error_json)) = row else {
            return Err(job_not_found(job_id));
        };
        Ok(JobSnapshot {
            job_id: job_id.to_owned(),
            state: state_from_str(&state).ok_or_else(|| {
                AppError::new(
                    ErrorCode::Integrity,
                    format!("job {job_id} has an unknown state {state}"),
                )
            })?,
            percent: progress as f32,
            stage,
            error: error_json.and_then(|raw| {
                serde_json::from_str::<Value>(&raw).ok().and_then(|value| {
                    value
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
            }),
        })
    }
}

/// The tracker. One per process; A0 hands the same `Arc` to `ServicesPort`.
pub struct JobTracker {
    inner: Arc<Inner>,
}

impl JobTracker {
    pub fn new(
        events: Arc<dyn EventPort>,
        workspace: Option<Arc<dyn WorkspacePort>>,
        session: Option<Arc<WorkspaceSession>>,
    ) -> Self {
        let salt = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
            .unwrap_or(0)
            ^ u64::from(std::process::id());
        Self {
            inner: Arc::new(Inner {
                events,
                workspace,
                session,
                runners: Mutex::new(BTreeMap::new()),
                jobs: Mutex::new(BTreeMap::new()),
                counter: AtomicU64::new(0),
                salt,
            }),
        }
    }

    /// Registers one runner. A duplicate kind is a programming error, not a
    /// request failure, so it is reported as `CONFLICT` at composition time.
    pub fn register_runner(&self, runner: Arc<dyn JobRunner>) -> Result<(), AppError> {
        let kind = runner.kind().to_owned();
        let mut runners = self.inner.runners.lock().unwrap_or_else(|e| e.into_inner());
        if runners.contains_key(&kind) {
            return Err(AppError::new(
                ErrorCode::Conflict,
                format!("job kind {kind} is already registered"),
            ));
        }
        runners.insert(kind, runner);
        Ok(())
    }

    pub fn kinds(&self) -> Vec<String> {
        self.inner
            .runners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// Jobs that have not reached a terminal state.
    pub fn active(&self) -> usize {
        self.inner
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|entry| {
                let snapshot = entry.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                !is_terminal(snapshot.state)
            })
            .count()
    }

    /// Blocks until the job is terminal, then joins its worker thread. Joining
    /// is what makes "the job's resources are released" observable.
    pub fn wait(&self, job_id: &str) -> Result<JobTerminal, AppError> {
        let entry = self.entry(job_id)?;
        let terminal = wait_terminal(&entry);
        let handle = entry
            .handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        Ok(terminal)
    }

    /// Like [`JobTracker::wait`] but bounded. `Ok(None)` means the job is still
    /// running; the caller keeps ownership of the decision.
    pub fn wait_timeout(
        &self,
        job_id: &str,
        timeout: Duration,
    ) -> Result<Option<JobTerminal>, AppError> {
        let entry = self.entry(job_id)?;
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = entry.terminal.lock().unwrap_or_else(|e| e.into_inner());
        while guard.is_none() {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let (next, _) = entry
                .done
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
        let terminal = guard.clone().expect("terminal is present");
        drop(guard);
        let handle = entry
            .handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        Ok(Some(terminal))
    }

    pub fn terminal(&self, job_id: &str) -> Result<Option<JobTerminal>, AppError> {
        let entry = self.entry(job_id)?;
        let terminal = entry
            .terminal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Ok(terminal)
    }

    fn entry(&self, job_id: &str) -> Result<Arc<Entry>, AppError> {
        self.inner
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(job_id)
            .cloned()
            .ok_or_else(|| job_not_found(job_id))
    }

    fn start_inner(
        &self,
        ctx: &RequestContext,
        job_request: JobRequest,
    ) -> Result<JobId, AppError> {
        if job_request.kind.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "job kind is required",
            ));
        }
        let runner = self
            .inner
            .runners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&job_request.kind)
            .cloned();
        let job_id = self.inner.next_job_id();
        let entry = Arc::new(Entry::new(
            job_id.clone(),
            ctx.workspace().map(|id| id.as_str().to_owned()),
            ctx.cancellation().clone(),
        ));
        {
            let mut snapshot = entry.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            snapshot.job_id = job_id.clone();
        }
        self.inner.audit_start(&entry, &job_request, ctx)?;
        self.inner
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(job_id.clone(), entry.clone());

        // No runner: the id is real and cancellable, the domain is the worker.
        let Some(runner) = runner else {
            entry.delegated.store(true, Ordering::SeqCst);
            return Ok(JobId::new(job_id));
        };

        let inner = self.inner.clone();
        let worker_entry = entry.clone();
        let worker_request = job_request.clone();
        let name = format!("researchos-job-{job_id}");
        let spawned = std::thread::Builder::new().name(name).spawn(move || {
            run_job(inner, worker_entry, worker_request, runner);
        });
        match spawned {
            Ok(handle) => {
                *entry.handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                Ok(JobId::new(job_id))
            }
            Err(error) => {
                self.inner
                    .jobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&job_id);
                Err(AppError::new(
                    ErrorCode::Internal,
                    format!("job {job_id} could not start: {error}"),
                ))
            }
        }
    }
}

impl JobPort for JobTracker {
    fn start(&self, ctx: &RequestContext, job_request: JobRequest) -> Result<JobId, AppError> {
        self.start_inner(ctx, job_request)
    }

    fn snapshot(&self, job_id: &str) -> Result<JobSnapshot, AppError> {
        let entry = self
            .inner
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(job_id)
            .cloned();
        match entry {
            Some(entry) => Ok(entry
                .snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()),
            None => self.inner.load_snapshot(job_id),
        }
    }

    fn cancel(&self, job_id: &str) -> Result<(), AppError> {
        let entry = self.entry(job_id)?;
        let snapshot = entry
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if is_terminal(snapshot.state) {
            return Err(AppError::new(
                ErrorCode::Conflict,
                format!(
                    "job {job_id} has already finished ({}) and cannot be cancelled",
                    state_str(snapshot.state)
                ),
            ));
        }
        entry.token.cancel();
        // A delegated job has no worker to observe the token, so the cancel is
        // the terminal transition itself.
        if entry.delegated.load(Ordering::SeqCst) {
            let error = AppError::new(
                ErrorCode::Interrupted,
                format!("job {job_id} was cancelled"),
            )
            .detail("jobId", job_id.to_owned());
            finish_entry(&self.inner, &entry, JobState::Cancelled, Some(error), None);
        }
        Ok(())
    }
}

impl JobProgressPort for JobTracker {
    fn complete_with_result(&self, job_id: &str, value: Value) -> Result<(), AppError> {
        let entry = self.entry(job_id)?;
        if is_terminal(
            entry
                .snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .state,
        ) {
            return Err(AppError::new(ErrorCode::Conflict, "Job already finished"));
        }
        finish_entry(
            &self.inner,
            &entry,
            JobState::Succeeded,
            None,
            Some(Ok(value)),
        );
        Ok(())
    }

    fn report(&self, job_id: &str, percent: f32, stage: &str) -> Result<JobSnapshot, AppError> {
        let entry = self.entry(job_id)?;
        let snapshot = {
            let mut snapshot = entry.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            if is_terminal(snapshot.state) {
                return Err(AppError::new(
                    ErrorCode::Conflict,
                    format!(
                        "job {job_id} has already finished ({})",
                        state_str(snapshot.state)
                    ),
                ));
            }
            if entry.request.is_cancelled() || entry.token.is_cancelled() {
                return Err(AppError::new(
                    ErrorCode::Interrupted,
                    format!("job {job_id} was cancelled"),
                ));
            }
            if snapshot.state == JobState::Queued {
                snapshot.state = JobState::Running;
            }
            snapshot.percent = snapshot.percent.max(percent.clamp(0.0, 100.0));
            if !stage.is_empty() {
                snapshot.stage = stage.to_owned();
            }
            snapshot.clone()
        };
        self.inner.emit_progress(&snapshot);
        self.inner.audit_progress(&entry, &snapshot);
        Ok(snapshot)
    }

    fn complete(
        &self,
        job_id: &str,
        state: JobState,
        error: Option<AppError>,
    ) -> Result<(), AppError> {
        if !is_terminal(state) {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "complete() needs a terminal state",
            ));
        }
        let entry = self.entry(job_id)?;
        let current = entry
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state;
        if is_terminal(current) {
            return Err(AppError::new(
                ErrorCode::Conflict,
                format!("job {job_id} has already finished ({})", state_str(current)),
            ));
        }
        finish_entry(&self.inner, &entry, state, error, None);
        Ok(())
    }
}

fn run_job(
    inner: Arc<Inner>,
    entry: Arc<Entry>,
    job_request: JobRequest,
    runner: Arc<dyn JobRunner>,
) {
    let ctx = JobRunContext {
        inner: inner.clone(),
        entry: entry.clone(),
        job_request,
    };
    if ctx.entry.workspace.is_some() && ctx.generation_changed() {
        finish(
            &ctx,
            JobState::Cancelled,
            Some(cancelled_error(&ctx, "工作区已关闭，作业未开始")),
            None,
        );
        return;
    }
    ctx.report("开始执行", 0.0);
    let outcome = runner.run(&ctx);

    if ctx.generation_changed() {
        let error = AppError::new(
            ErrorCode::Interrupted,
            format!(
                "workspace changed while job {} ran; its result was discarded",
                ctx.job_id()
            ),
        );
        finish(&ctx, JobState::Cancelled, Some(error), None);
        return;
    }
    if ctx.is_cancelled() {
        finish(
            &ctx,
            JobState::Cancelled,
            Some(cancelled_error(&ctx, "作业已取消")),
            None,
        );
        return;
    }
    match outcome {
        Ok(value) => finish(&ctx, JobState::Succeeded, None, Some(Ok(value))),
        Err(error) if error.code() == ErrorCode::Interrupted => {
            finish(&ctx, JobState::Cancelled, Some(error), None)
        }
        Err(error) => finish(
            &ctx,
            JobState::Failed,
            Some(error.clone()),
            Some(Err(error)),
        ),
    }
}

fn finish(
    ctx: &JobRunContext,
    state: JobState,
    error: Option<AppError>,
    result: Option<Result<Value, AppError>>,
) {
    finish_entry(&ctx.inner, &ctx.entry, state, error, result);
}

fn finish_entry(
    inner: &Inner,
    entry: &Entry,
    state: JobState,
    error: Option<AppError>,
    result: Option<Result<Value, AppError>>,
) {
    let terminal_error = match state {
        JobState::Succeeded => None,
        _ => error,
    };
    let snapshot = {
        let mut snapshot = entry.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if is_terminal(snapshot.state) {
            return;
        }
        snapshot.state = state;
        if state == JobState::Succeeded {
            snapshot.percent = 100.0;
        }
        snapshot.stage = match state {
            JobState::Succeeded => "完成".to_owned(),
            JobState::Failed => "失败".to_owned(),
            JobState::Cancelled => "已取消".to_owned(),
            JobState::Queued | JobState::Running => snapshot.stage.clone(),
        };
        snapshot.error = terminal_error.as_ref().map(|e| e.message().to_owned());
        snapshot.clone()
    };
    *entry.finished_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(now_timestamp());
    inner.emit_progress(&snapshot);
    inner.audit_terminal(
        entry,
        &snapshot,
        terminal_error.as_ref(),
        result.as_ref().and_then(|value| value.as_ref().ok()),
    );
    inner.emit_done(&snapshot, terminal_error.as_ref());
    let terminal = JobTerminal {
        snapshot,
        result: match (state, result) {
            (JobState::Succeeded, Some(Ok(value))) => Some(Ok(value)),
            (JobState::Failed, Some(Err(error))) => Some(Err(error)),
            _ => None,
        },
    };
    *entry.terminal.lock().unwrap_or_else(|e| e.into_inner()) = Some(terminal);
    entry.done.notify_all();
}

fn wait_terminal(entry: &Arc<Entry>) -> JobTerminal {
    let mut guard = entry.terminal.lock().unwrap_or_else(|e| e.into_inner());
    while guard.is_none() {
        guard = entry.done.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
    guard.clone().expect("terminal is present")
}

fn cancelled_error(ctx: &JobRunContext, message: &str) -> AppError {
    AppError::new(ErrorCode::Interrupted, message.to_owned())
        .detail("jobId", ctx.job_id().to_owned())
}

fn job_not_found(job_id: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, format!("job {job_id} was not found"))
        .detail("jobId", job_id.to_owned())
}

fn is_terminal(state: JobState) -> bool {
    matches!(
        state,
        JobState::Succeeded | JobState::Failed | JobState::Cancelled
    )
}

pub fn state_str(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Succeeded => "succeeded",
        JobState::Failed => "failed",
        JobState::Cancelled => "cancelled",
    }
}

fn state_from_str(value: &str) -> Option<JobState> {
    match value {
        "queued" => Some(JobState::Queued),
        "running" => Some(JobState::Running),
        "succeeded" => Some(JobState::Succeeded),
        "failed" => Some(JobState::Failed),
        "cancelled" => Some(JobState::Cancelled),
        _ => None,
    }
}

/// `mcp_job.params_json` must never hold the backup recovery key. Everything
/// else is kept as submitted so `jobs.get` shows what was asked.
fn scrub_params(payload: &Map<String, Value>) -> Value {
    let mut copy = payload.clone();
    copy.remove("recovery");
    Value::Object(copy)
}

pub fn now_timestamp() -> String {
    crate::storage::session::now_timestamp()
}

fn storage_internal(error: rusqlite::Error) -> StorageError {
    StorageError::new(StorageCode::Internal, error.to_string())
}

fn _unused(_: JobState) -> Value {
    json!(null)
}
