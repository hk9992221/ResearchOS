//! Index rebuild jobs for `search.index.reindex` / `search.index.cancel`.
//!
//! Owned state is only *job bookkeeping*: the job rows themselves live in the
//! same partition tables the legacy engine used (`index_jobs` /
//! `paper_index_jobs`), so `search.index.status` polling is byte-compatible
//! with the Electron build. A worker thread performs a real rebuild — extract,
//! chunk, replace FTS rows, mark vanished documents deleted — and checks both
//! the request token and the persisted `cancel_requested` flag between
//! documents.
//!
//! Progress reporting is the one capability the legacy build never had. The
//! job id is allocated by A6's [`JobPort`] (single source); when the tracker
//! also exposes [`JobProgressPort`], every `job.progress` and the single
//! `job.done` come from that one state machine. Only an A4 instance without
//! A6 (unit tests) falls back to emitting the events itself.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Map};

use crate::contracts::context::{CancellationToken, RequestContext, WorkspaceId};
use crate::contracts::error::{AppError, ErrorCode};
use crate::contracts::ports::{AppEvent, EventPort, JobPort, JobRequest, JobState};
use crate::services::jobs::JobProgressPort;
use crate::storage::{DatabaseKind, WorkspaceSession};

use super::extract::{self, paper_sources};
use super::ids::new_id;
use super::model::ExtractResult;
use super::model::IndexDoc;
use super::store::{self, Partition};

const STAGE_EXTRACT: &str = "extract";
const STAGE_APPLY: &str = "apply";
const STAGE_DONE: &str = "done";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Project(String),
    Global,
}

impl Scope {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Project(_) => "project",
            Self::Global => "global",
        }
    }

    pub fn project_id(&self) -> Option<&str> {
        match self {
            Self::Project(id) => Some(id),
            Self::Global => None,
        }
    }

    pub fn partition(&self) -> Partition {
        match self {
            Self::Project(_) => Partition::Project,
            Self::Global => Partition::Global,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReindexRequest {
    pub scope: Scope,
    pub reparse_pdf: bool,
    pub rebuild_vector: bool,
}

/// Cancellation tokens for jobs that have not finished yet. `cancel` reaches
/// the worker within one document; the persisted flag covers a restart.
#[derive(Default)]
pub struct JobRegistry {
    tokens: Mutex<HashMap<String, CancellationToken>>,
    /// Jobs whose terminal state was already published. Cancellation and the
    /// worker can reach the end concurrently; exactly one of them may report
    /// it, whether or not A6 is wired.
    finalized: Mutex<HashSet<String>>,
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(&self, job_id: &str, token: CancellationToken) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.insert(job_id.to_owned(), token);
        }
    }

    fn release(&self, job_id: &str) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.remove(job_id);
        }
    }

    /// Signals a running worker. Returns whether a worker was registered.
    pub fn signal(&self, job_id: &str) -> bool {
        if let Ok(tokens) = self.tokens.lock() {
            if let Some(token) = tokens.get(job_id) {
                token.cancel();
                return true;
            }
        }
        false
    }

    /// Claims the single terminal report for `job_id`. The first caller wins;
    /// every later one stays silent.
    pub fn claim_terminal(&self, job_id: &str) -> bool {
        match self.finalized.lock() {
            Ok(mut finalized) => finalized.insert(job_id.to_owned()),
            Err(_) => false,
        }
    }

    pub fn running(&self) -> Vec<String> {
        self.tokens
            .lock()
            .map(|tokens| tokens.keys().cloned().collect())
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct JobServices {
    pub events: Arc<dyn EventPort>,
    pub jobs: Option<Arc<dyn JobPort>>,
    pub progress: Option<Arc<dyn JobProgressPort>>,
}

impl JobServices {
    /// A6 owns the event stream whenever it is wired; emitting here too would
    /// double every `job.progress` and `job.done`.
    fn delegated(&self) -> bool {
        self.jobs.is_some() || self.progress.is_some()
    }

    fn progress(&self, job_id: &str, percent: f32, stage: &str) {
        if let Some(progress) = &self.progress {
            // A terminal job rejects reports with CONFLICT; a cancel that won
            // the race must not resurrect it.
            let _ = progress.report(job_id, percent, stage);
            return;
        }
        let mut payload = Map::new();
        payload.insert("jobId".into(), json!(job_id));
        payload.insert("percent".into(), json!(percent));
        payload.insert("stage".into(), json!(stage));
        if let Ok(event) = AppEvent::new("job.progress", payload) {
            self.events.emit(&event);
        }
    }

    fn done(&self, job_id: &str, state: JobState, error: Option<AppError>) {
        if let Some(progress) = &self.progress {
            // `complete` rejects a second terminal report, which is exactly the
            // guarantee wanted: one `job.done` per job.
            let _ = progress.complete(job_id, state, error);
            return;
        }
        let mut payload = Map::new();
        payload.insert("jobId".into(), json!(job_id));
        payload.insert("state".into(), json!(wire_state(state)));
        if let Some(error) = &error {
            payload.insert("error".into(), json!(error.message()));
        }
        if let Ok(event) = AppEvent::new("job.done", payload) {
            self.events.emit(&event);
        }
    }

    fn emit_done(&self, job_id: &str, state: &str) {
        if self.delegated() {
            return;
        }
        let mut payload = Map::new();
        payload.insert("jobId".into(), json!(job_id));
        payload.insert("state".into(), json!(state));
        if let Ok(event) = AppEvent::new("job.done", payload) {
            self.events.emit(&event);
        }
    }
}

fn wire_state(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Succeeded => "succeeded",
        JobState::Failed => "failed",
        JobState::Cancelled => "cancelled",
    }
}

/// Starts a rebuild and returns the job id the renderer polls.
pub fn start(
    session: &Arc<WorkspaceSession>,
    services: &JobServices,
    registry: &Arc<JobRegistry>,
    ctx: &RequestContext,
    request: ReindexRequest,
) -> Result<String, AppError> {
    let workspace = ctx
        .workspace()
        .cloned()
        .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "没有打开的工作区"))?;
    let handle = open_partition(session, &workspace, &request.scope)?;
    let root = session.root();
    let scope_kind = request.scope.kind();
    let job_id = allocate_job_id(services, ctx, &request.scope)?;
    let now = super::now_iso();
    let project_id = request.scope.project_id().unwrap_or("").to_owned();
    let partition = request.scope.partition();
    let scope_id = project_id.as_str();
    handle
        .with(|conn| {
            store::create_job(
                conn,
                partition,
                &job_id,
                scope_kind,
                scope_id,
                request.reparse_pdf,
                request.rebuild_vector,
                &now,
            )
        })
        .map_err(internal)?;

    let token = ctx.cancellation().clone();
    registry.register(&job_id, token.clone());

    let worker = Worker {
        session: session.clone(),
        registry: registry.clone(),
        services: services.clone(),
        workspace,
        scope: request.scope.clone(),
        job_id: job_id.clone(),
        token,
        reparse_pdf: request.reparse_pdf,
        rebuild_vector: request.rebuild_vector,
        root,
    };
    std::thread::Builder::new()
        .name(format!("reindex-{job_id}"))
        .spawn(move || worker.run())
        .map_err(|error| {
            registry.release(&job_id);
            AppError::new(
                ErrorCode::Internal,
                format!("索引作业线程无法启动：{error}"),
            )
        })?;

    Ok(job_id)
}

/// A6 is the only id allocator when it is wired; the row, the registry and
/// every event then use the same id.
fn allocate_job_id(
    services: &JobServices,
    ctx: &RequestContext,
    scope: &Scope,
) -> Result<String, AppError> {
    let Some(jobs) = &services.jobs else {
        return Ok(new_id());
    };
    let mut payload = Map::new();
    payload.insert("channel".into(), json!("search.index.reindex"));
    payload.insert("scope".into(), json!(scope.kind()));
    payload.insert("projectId".into(), json!(scope.project_id().unwrap_or("")));
    let job_request = JobRequest {
        kind: "search.reindex".to_owned(),
        payload,
    };
    Ok(jobs.start(ctx, job_request)?.as_str().to_owned())
}

fn open_partition(
    session: &Arc<WorkspaceSession>,
    workspace: &WorkspaceId,
    scope: &Scope,
) -> Result<Arc<crate::storage::DbHandle>, AppError> {
    match scope {
        Scope::Global => session
            .handle(workspace, DatabaseKind::Global)
            .map_err(|error| crate::storage::session::to_app_error(&error)),
        Scope::Project(project_id) => {
            session
                .open_project(workspace, project_id)
                .map_err(|error| crate::storage::session::to_app_error(&error))?;
            session
                .project_handle(workspace, project_id)
                .map_err(|error| crate::storage::session::to_app_error(&error))
        }
    }
}

fn internal(error: impl std::fmt::Display) -> AppError {
    AppError::new(
        ErrorCode::Internal,
        format!("index job bookkeeping failed: {error}"),
    )
}

/// One partition's share of a rebuild: metadata is global, file content lives in
/// `Project`; a global rebuild walks all of them under one job row.
struct Unit {
    partition: Partition,
    handle: Arc<crate::storage::DbHandle>,
    docs: Vec<IndexDoc>,
    problems: Vec<super::model::ExtractProblem>,
    sources: Vec<String>,
}

struct Worker {
    session: Arc<WorkspaceSession>,
    registry: Arc<JobRegistry>,
    services: JobServices,
    workspace: WorkspaceId,
    scope: Scope,
    job_id: String,
    token: CancellationToken,
    reparse_pdf: bool,
    rebuild_vector: bool,
    root: Option<PathBuf>,
}

impl Worker {
    fn run(&self) {
        let outcome = self.run_inner();
        let (state, error) = match outcome {
            Ok(Outcome::Cancelled) => (JobState::Cancelled, None),
            Ok(Outcome::Finished { failed, .. }) if failed > 0 => (
                JobState::Failed,
                Some(AppError::new(
                    ErrorCode::Internal,
                    "some documents failed to index",
                )),
            ),
            Ok(Outcome::Finished { processed, failed }) => {
                // The MCP job and the index row share one identifier. Persist
                // it with the result so clients can retrieve its exact status.
                if let Some(progress) = &self.services.progress {
                    let result = json!({"job_id":self.job_id,"scope":self.scope.kind(),
                        "project_id":self.scope.project_id(),"state":"done",
                        "processed":processed,"failed":failed,"last_error":null});
                    let _ = progress.complete_with_result(&self.job_id, result);
                    self.registry.release(&self.job_id);
                    return;
                }
                (JobState::Succeeded, None)
            }
            Err(error) => (JobState::Failed, Some(error)),
        };
        if self.services.progress.is_some() {
            // `complete` publishes the final `job.progress` and the one
            // `job.done`; a cancel that already finished this job is CONFLICT
            // and stays silent.
            self.services.done(&self.job_id, state, error);
        } else if self.registry.claim_terminal(&self.job_id) {
            self.services.progress(&self.job_id, 100.0, STAGE_DONE);
            self.services.done(&self.job_id, state, error);
        }
        self.registry.release(&self.job_id);
    }

    fn run_inner(&self) -> Result<Outcome, AppError> {
        let partition = self.scope.partition();
        let handle = open_partition(&self.session, &self.workspace, &self.scope)?;
        let root = self
            .root
            .clone()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "工作区目录不可用"))?;

        // Discover first so status can show a real total and percent.
        let (docs, problems, source_kinds) = self.extract_all(&handle, &root)?;
        let mut units = vec![Unit {
            partition,
            handle,
            docs,
            problems,
            sources: source_kinds,
        }];
        // A global rebuild also refreshes every project partition, so one
        // `search.index.reindex {scope:"global"}` makes global search see the
        // notes the legacy global index covered. Project scope keeps its own
        // single partition.
        if matches!(self.scope, Scope::Global) {
            units.extend(self.project_units(&root)?);
        }
        let total = units
            .iter()
            .map(|unit| (unit.docs.len() + unit.problems.len()) as i64)
            .sum::<i64>();
        let owner = &units[0].handle;
        let now = super::now_iso();
        owner
            .with(|conn| store::mark_running(conn, partition, &self.job_id, total, &now))
            .map_err(internal)?;
        self.services.progress(&self.job_id, 0.0, STAGE_EXTRACT);

        let mut processed = 0i64;
        let mut failed = 0i64;
        let library = super::literature::Literature {
            session: &self.session,
            workspace: &self.workspace,
        };
        let mut profile = super::semantic::profile(&library)?;
        for unit in &units {
            let mut seen: HashSet<String> = HashSet::with_capacity(unit.docs.len());
            for doc in &unit.docs {
                if self.cancelled(owner, &unit.handle)? {
                    return self.finish_cancelled(owner, processed, failed);
                }
                seen.insert(doc.doc_id.clone());
                self.apply(&unit.handle, unit.partition, doc)?;
                if let Some(profile_id) = profile.as_deref() {
                    let result = super::semantic::build(
                        &library,
                        &unit.handle,
                        unit.partition,
                        doc,
                        profile_id,
                        || {
                            if self.cancelled(owner, &unit.handle)? {
                                return Err(AppError::new(ErrorCode::Interrupted, "索引已取消"));
                            }
                            Ok(())
                        },
                    );
                    if let Err(error) = result {
                        if error.code() == ErrorCode::Interrupted {
                            return self.finish_cancelled(owner, processed, failed);
                        }
                        if self.rebuild_vector {
                            failed += 1;
                        }
                        profile = None;
                        unit.handle
                            .with(|c| {
                                store::mark_doc_error(
                                    c,
                                    unit.partition,
                                    &doc.doc_id,
                                    "dirty",
                                    error.message(),
                                )
                            })
                            .map_err(internal)?;
                    }
                }
                processed += 1;
                self.tick(owner, processed, failed, total)?;
            }
            for problem in &unit.problems {
                if self.cancelled(owner, &unit.handle)? {
                    return self.finish_cancelled(owner, processed, failed);
                }
                let doc_id = problem.doc_id.clone();
                let error = problem.error.clone();
                unit.handle
                    .with(|conn| {
                        store::mark_doc_error(conn, unit.partition, &doc_id, "failed", &error)
                    })
                    .map_err(internal)?;
                failed += 1;
                processed += 1;
                self.tick(owner, processed, failed, total)?;
            }

            // Documents whose source disappeared are tombstoned, exactly like
            // the legacy `mark vanished docs deleted` step.
            let seen_docs = seen;
            let kinds = unit.sources.clone();
            let unit_handle = Arc::clone(&unit.handle);
            let unit_partition = unit.partition;
            unit_handle
                .with(|conn| {
                    let stale = store::stale_doc_ids(conn, unit_partition, &kinds)?;
                    for doc_id in stale {
                        if seen_docs.contains(&doc_id) {
                            continue;
                        }
                        store::delete_doc(conn, unit_partition, &doc_id)?;
                    }
                    Ok(())
                })
                .map_err(internal)?;
        }

        let now = super::now_iso();
        owner
            .with(|conn| store::update_progress(conn, partition, &self.job_id, processed, failed))
            .map_err(internal)?;
        owner
            .with(|conn| store::finish_job(conn, partition, &self.job_id, "done", None, &now))
            .map_err(internal)?;
        Ok(Outcome::Finished { processed, failed })
    }

    fn catalog(&self) -> Result<HashMap<String, extract::PaperSource>, AppError> {
        let handle = open_partition(&self.session, &self.workspace, &Scope::Global)?;
        Ok(handle
            .with(paper_sources)
            .map_err(internal)?
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect())
    }

    fn project_docs(
        &self,
        handle: &crate::storage::DbHandle,
        root: &std::path::Path,
        project_id: &str,
        papers: &HashMap<String, extract::PaperSource>,
    ) -> Result<ExtractResult, AppError> {
        let mut result = handle
            .with(|db| extract::project_docs(db, root, project_id))
            .map_err(internal)?;
        let sources = store::with_app(handle, |db| {
            extract::project_pdfs(
                db,
                project_id,
                papers,
                self.reparse_pdf || self.rebuild_vector,
            )
        })?;
        for (paper, revision) in sources {
            if self.token.is_cancelled() {
                break;
            }
            let parsed = extract::project_pdf_doc(root, project_id, &paper, revision.as_deref());
            result.docs.extend(parsed.docs);
            result.problems.extend(parsed.problems);
        }
        let library = super::Literature {
            session: &self.session,
            workspace: &self.workspace,
        };
        let reading = store::with_app(handle, |db| {
            super::attachment_index::versions(db, project_id)
        })?;
        for (paper, id) in reading {
            if self.token.is_cancelled() {
                break;
            }
            match library.revision_doc(project_id, &paper, &id) {
                Ok(Some(doc)) => result.docs.push(doc),
                Ok(None) => (),
                Err(error) => result.problems.push(super::model::ExtractProblem {
                    doc_id: format!("{}:{id}", super::model::paper_fulltext_doc_id(&paper)),
                    error: error.message().to_string(),
                }),
            }
        }
        Ok(result)
    }

    /// Each registered project owns its note and paper body index.
    fn project_units(&self, root: &std::path::Path) -> Result<Vec<Unit>, AppError> {
        let projects = self
            .session
            .projects(&self.workspace, true)
            .map_err(|error| crate::storage::session::to_app_error(&error))?;
        let mut units = Vec::new();
        let papers = self.catalog()?;
        for project in projects {
            if self
                .session
                .open_project(&self.workspace, &project.project_id)
                .is_err()
            {
                // A missing/closed project DB must not break global search.
                continue;
            }
            let handle = match self
                .session
                .project_handle(&self.workspace, &project.project_id)
            {
                Ok(handle) => handle,
                Err(_) => continue,
            };
            let result = self.project_docs(&handle, root, &project.project_id, &papers)?;
            units.push(Unit {
                partition: Partition::Project,
                handle,
                docs: result.docs,
                problems: result.problems,
                sources: vec![
                    "scratchpad".to_owned(),
                    "paper_note".to_owned(),
                    "db_record".to_owned(),
                    "idea".to_owned(),
                    "experiment_outline".to_owned(),
                    "experiment_results".to_owned(),
                    "paper_fulltext".to_owned(),
                ],
            });
            if self.token.is_cancelled() {
                break;
            }
        }
        Ok(units)
    }

    fn cancelled(
        &self,
        owner: &Arc<crate::storage::DbHandle>,
        _handle: &Arc<crate::storage::DbHandle>,
    ) -> Result<bool, AppError> {
        if self.token.is_cancelled() {
            return Ok(true);
        }
        if self.session.ensure_generation(&self.workspace).is_err() {
            return Err(AppError::new(
                ErrorCode::NotWorkspace,
                "工作区已切换，旧一代索引作业已丢弃",
            ));
        }
        let partition = self.scope.partition();
        let job_id = self.job_id.clone();
        let requested = owner
            .with(|conn| {
                store::job(conn, partition, &job_id).map(|job| {
                    job.map(|job| job.cancel_requested || job.state == "canceled")
                        .unwrap_or(false)
                })
            })
            .map_err(internal)?;
        Ok(requested)
    }

    fn finish_cancelled(
        &self,
        handle: &Arc<crate::storage::DbHandle>,
        processed: i64,
        failed: i64,
    ) -> Result<Outcome, AppError> {
        let now = super::now_iso();
        let partition = self.scope.partition();
        let job_id = self.job_id.clone();
        handle
            .with(|conn| {
                store::update_progress(conn, partition, &job_id, processed, failed)?;
                store::finish_job(conn, partition, &job_id, "canceled", None, &now)
            })
            .map_err(internal)?;
        Ok(Outcome::Cancelled)
    }

    fn tick(
        &self,
        handle: &Arc<crate::storage::DbHandle>,
        processed: i64,
        failed: i64,
        total: i64,
    ) -> Result<(), AppError> {
        let partition = self.scope.partition();
        let job_id = self.job_id.clone();
        handle
            .with(|conn| store::update_progress(conn, partition, &job_id, processed, failed))
            .map_err(internal)?;
        let percent = if total > 0 {
            (processed as f32 / total as f32) * 100.0
        } else {
            100.0
        };
        self.services.progress(&self.job_id, percent, STAGE_APPLY);
        Ok(())
    }

    fn apply(
        &self,
        handle: &Arc<crate::storage::DbHandle>,
        partition: Partition,
        doc: &IndexDoc,
    ) -> Result<(), AppError> {
        let now = super::now_iso();
        let status = if doc.no_text { "no_text" } else { "ok" };
        handle
            .with(|conn| store::apply_doc(conn, partition, doc, status, &now))
            .map_err(internal)
    }

    fn extract_all(
        &self,
        handle: &Arc<crate::storage::DbHandle>,
        root: &std::path::Path,
    ) -> Result<
        (
            Vec<IndexDoc>,
            Vec<super::model::ExtractProblem>,
            Vec<String>,
        ),
        AppError,
    > {
        match &self.scope {
            Scope::Project(project_id) => {
                let result = self.project_docs(handle, root, project_id, &self.catalog()?)?;
                Ok((
                    result.docs,
                    result.problems,
                    vec![
                        "scratchpad".to_owned(),
                        "paper_note".to_owned(),
                        "db_record".to_owned(),
                        "idea".to_owned(),
                        "experiment_outline".to_owned(),
                        "experiment_results".to_owned(),
                        "paper_fulltext".to_owned(),
                    ],
                ))
            }
            Scope::Global => {
                let sources = handle.with(paper_sources).map_err(internal)?;
                let mut docs = Vec::new();
                let mut problems = Vec::new();
                for source in &sources {
                    if self.token.is_cancelled() {
                        break;
                    }
                    let result = extract::paper_docs(root, source, self.reparse_pdf);
                    docs.extend(result.docs);
                    problems.extend(result.problems);
                }
                Ok((
                    docs,
                    problems,
                    vec!["paper_metadata".to_owned(), "paper_fulltext".to_owned()],
                ))
            }
        }
    }
}

enum Outcome {
    Finished { processed: i64, failed: i64 },
    Cancelled,
}

/// Cancel path: mark the row, wake the worker, and fall back to the persisted
/// flag when no worker is live (e.g. after a restart).
pub fn cancel(
    session: &Arc<WorkspaceSession>,
    registry: &Arc<JobRegistry>,
    services: &JobServices,
    ctx: &RequestContext,
    job_id: &str,
) -> Result<String, AppError> {
    let workspace = ctx
        .workspace()
        .cloned()
        .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "没有打开的工作区"))?;
    let scopes = candidate_scopes(ctx, session, &workspace)?;
    let now = super::now_iso();
    let mut found = false;
    let mut state: Option<String> = None;
    for scope in scopes {
        let handle = open_partition(session, &workspace, &scope)?;
        let partition = scope.partition();
        let record = handle
            .with(|conn| store::request_cancel(conn, partition, job_id, &now))
            .map_err(internal)?;
        if let Some(record) = record {
            found = true;
            state = Some(record.state.clone());
        }
    }
    if !found {
        return Err(
            AppError::new(ErrorCode::NotFound, format!("索引作业 {job_id} 不存在"))
                .detail("jobId", job_id),
        );
    }
    registry.signal(job_id);
    let cancelled_row = state.as_deref() == Some("canceled");
    // The winner of this claim owns the terminal report. Without A6 the
    // worker may already have finished (success or cancellation), so the
    // claim, not the signal result, decides who speaks.
    let claimed = cancelled_row && registry.claim_terminal(job_id);
    if let Some(jobs) = &services.jobs {
        // A6 completes the delegated job and emits the single `job.done`.
        let _ = jobs.cancel(job_id);
    } else if claimed {
        // No tracker and no worker left to emit the terminal event.
        services.emit_done(job_id, "cancelled");
    }
    Ok(now)
}

fn candidate_scopes(
    ctx: &RequestContext,
    session: &Arc<WorkspaceSession>,
    workspace: &WorkspaceId,
) -> Result<Vec<Scope>, AppError> {
    let mut scopes = Vec::new();
    if let Ok(projects) = session.projects(workspace, false) {
        for project in projects {
            scopes.push(Scope::Project(project.project_id));
        }
    }
    scopes.push(Scope::Global);
    let _ = ctx;
    Ok(scopes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::context::{RequestId, VerifiedWindow, WindowPolicy};
    use crate::contracts::ports::{JobId, JobSnapshot};

    #[derive(Default)]
    struct Calls {
        started: Mutex<Vec<JobRequest>>,
        reports: Mutex<Vec<(String, f32, String)>>,
        completed: Mutex<Vec<(String, JobState, Option<String>)>>,
        emitted: Mutex<usize>,
    }

    struct FakeJobPort(Arc<Calls>, String);

    impl JobPort for FakeJobPort {
        fn start(&self, _ctx: &RequestContext, job_request: JobRequest) -> Result<JobId, AppError> {
            self.0.started.lock().unwrap().push(job_request);
            Ok(JobId::new(self.1.clone()))
        }

        fn snapshot(&self, job_id: &str) -> Result<JobSnapshot, AppError> {
            Err(AppError::new(ErrorCode::NotFound, job_id))
        }

        fn cancel(&self, _job_id: &str) -> Result<(), AppError> {
            Ok(())
        }
    }

    struct FakeProgress(Arc<Calls>);

    impl JobProgressPort for FakeProgress {
        fn report(&self, job_id: &str, percent: f32, stage: &str) -> Result<JobSnapshot, AppError> {
            self.0
                .reports
                .lock()
                .unwrap()
                .push((job_id.to_owned(), percent, stage.to_owned()));
            Ok(JobSnapshot {
                job_id: job_id.to_owned(),
                state: JobState::Running,
                percent,
                stage: stage.to_owned(),
                error: None,
            })
        }

        fn complete(
            &self,
            job_id: &str,
            state: JobState,
            error: Option<AppError>,
        ) -> Result<(), AppError> {
            self.0.completed.lock().unwrap().push((
                job_id.to_owned(),
                state,
                error.map(|error| error.message().to_owned()),
            ));
            Ok(())
        }
    }

    struct RecordingEvents(Arc<Calls>);

    impl EventPort for RecordingEvents {
        fn emit(&self, _event: &AppEvent) {
            *self.0.emitted.lock().unwrap() += 1;
        }
    }

    fn ctx() -> RequestContext {
        let window = VerifiedWindow::verify("main", &WindowPolicy::default()).expect("window");
        RequestContext::new(
            window,
            Some(WorkspaceId::new("workspace")),
            RequestId::new("a4-jobs"),
            CancellationToken::new(),
        )
    }

    #[test]
    fn a6_owns_the_job_id_and_the_only_terminal_event() {
        let calls = Arc::new(Calls::default());
        let services = JobServices {
            events: Arc::new(RecordingEvents(calls.clone())),
            jobs: Some(Arc::new(FakeJobPort(calls.clone(), "a6-job-1".to_owned()))),
            progress: Some(Arc::new(FakeProgress(calls.clone()))),
        };
        let job_id = allocate_job_id(&services, &ctx(), &Scope::Global).expect("id");
        assert_eq!(job_id, "a6-job-1", "A6 allocates the id, not A4");

        services.progress(&job_id, 42.0, "apply");
        services.done(&job_id, JobState::Succeeded, None);
        // A second terminal attempt is the tracker's `CONFLICT`; it must not
        // produce another event either way.
        services.done(&job_id, JobState::Cancelled, None);

        assert_eq!(*calls.emitted.lock().unwrap(), 0, "A6 owns the events");
        assert_eq!(
            calls.reports.lock().unwrap().as_slice(),
            &[("a6-job-1".to_owned(), 42.0, "apply".to_owned())]
        );
        let completed = calls.completed.lock().unwrap();
        assert_eq!(completed.len(), 2);
        assert_eq!(completed[0].0, "a6-job-1");
        assert_eq!(completed[0].1, JobState::Succeeded);
    }

    #[test]
    fn terminal_report_is_claimed_once() {
        let registry = JobRegistry::new();
        assert!(registry.claim_terminal("job-1"));
        assert!(!registry.claim_terminal("job-1"));
        assert!(registry.claim_terminal("job-2"));
    }

    #[test]
    fn without_a6_the_domain_emits_one_done_event() {
        let calls = Arc::new(Calls::default());
        let services = JobServices {
            events: Arc::new(RecordingEvents(calls.clone())),
            jobs: None,
            progress: None,
        };
        let job_id = allocate_job_id(&services, &ctx(), &Scope::Global).expect("id");
        assert!(
            super::super::ids::is_valid_id(&job_id),
            "fallback id: {job_id}"
        );
        services.done(&job_id, JobState::Cancelled, None);
        assert_eq!(*calls.emitted.lock().unwrap(), 1);
    }
}
