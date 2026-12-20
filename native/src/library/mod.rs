//! A4 domain: literature library and search.
//!
//! Reads and writes go through the generation-checked
//! [`WorkspaceSession`]; index rebuilds run as real jobs with
//! `job.progress` / `job.done` events through the injected [`EventPort`].

mod attachment_index;
mod attachments;
pub(crate) use attachments::managed_path;
mod automation;
mod bibliography;
mod catalog;
pub mod chunk;
mod common;
mod discovery;
pub mod extract;
mod folders;
mod generation;
pub mod ids;
mod imports;
pub mod jobs;
pub mod literature;
mod matrix;
mod mineru;
pub mod model;
mod notes;
mod organization;
pub mod pdf;
mod preferences;
pub(crate) mod reading;
pub mod resource;
pub mod search;
mod semantic;
pub mod store;
mod sync;
mod transfer;
mod zotero;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::contracts::context::{RequestContext, WorkspaceId};
use crate::contracts::error::{AppError, ErrorCode};
use crate::contracts::ports::{EventPort, JobPort};
use crate::contracts::{CommandOutcome, Payload};
use crate::dispatch::DomainHandler;
use crate::services::jobs::JobProgressPort;
use crate::storage::{session::to_app_error, DatabaseKind, WorkspaceSession};

use jobs::{JobRegistry, JobServices, ReindexRequest, Scope};
use literature::{CreateAnnotation, Literature, PaperFilters};
use store::Partition;

/// All literature and search IPC commands from the shared contracts.
pub const CHANNELS: &[&str] = &[
    "literature.attachments.list",
    "literature.attachments.add",
    "literature.attachments.update",
    "literature.attachments.export",
    "literature.reading.load",
    "literature.reading.anchors",
    "literature.reading.mark",
    "literature.reading.decorate",
    "literature.reading.jobs",
    "literature.reading.configure",
    "literature.reading.check",
    "literature.reading.batch",
    "literature.reading.progress",
    "literature.reading.start",
    "literature.reading.status",
    "literature.reading.cancel",
    "literature.import.preview",
    "literature.import.start",
    "literature.import.report",
    "literature.folders.import",
    "literature.sync.check",
    "literature.sync.apply",
    "literature.sync.refreshMetadata",
    "literature.paperNote.create",
    "literature.paperNote.saveFields",
    "literature.paperNote.saveBody",
    "literature.annotations.update",
    "literature.annotations.delete",
    "literature.overview.get",
    "literature.overview.save",
    "literature.papers.bibtex",
    "literature.library.organization",
    "literature.library.organize",
    "literature.library.saveSmart",
    "literature.library.deleteSmart",
    "literature.library.merge",
    "literature.library.unmerge",
    "literature.library.duplicates",
    "literature.library.parseBib",
    "literature.library.importEntries",
    "literature.library.updateEntry",
    "literature.matrix.configure",
    "literature.matrix.get",
    "literature.matrix.save",
    "literature.matrix.extract",
    "literature.matrix.suggest",
    "literature.overview.comparison",
    "search.preferences.get",
    "search.preferences.update",
    "search.policy.get",
    "search.policy.set",
    "literature.library.metadata",
    "literature.library.discover",
    "literature.library.subscriptions",
    "literature.library.subscriptionResults",
    "literature.library.subscriptionState",
    "literature.library.subscriptionSeen",
    "literature.library.subscribe",
    "literature.library.unsubscribe",
    "literature.library.refreshFeed",
    "literature.library.watches",
    "literature.library.watch",
    "literature.library.unwatch",
    "literature.zotero.status",
    "literature.zotero.libraries",
    "literature.zotero.collections",
    "literature.zotero.items",
    "literature.folders.list",
    "literature.folders.create",
    "literature.folders.update",
    "literature.folders.file",
    "literature.folders.delete",
    "literature.papers.link",
    "literature.papers.unlink",
    "literature.papers.pin",
    "literature.papers.list",
    "literature.papers.get",
    "literature.annotations.list",
    "literature.annotations.create",
    "literature.paperNote.get",
    "search.query",
    "search.index.status",
    "search.index.reindex",
    "search.index.cancel",
];

/// Event and job ports handed to this domain by the composition root. A6's
/// tracker is optional: without it the rebuild still runs and is polled through
/// `search.index.status`, it just cannot publish its terminal state upward.
#[derive(Clone)]
pub struct LibraryServices {
    pub events: Arc<dyn EventPort>,
    pub jobs: Option<Arc<dyn JobPort>>,
    /// A6's progress/terminal port for jobs A4 executes itself. Wired together
    /// with `jobs`, it is the only publisher of `job.progress` / `job.done`.
    pub job_progress: Option<Arc<dyn JobProgressPort>>,
}

#[derive(Clone)]
pub struct LibraryHandlers {
    generation: Arc<generation::Generation>,
    host: Option<Arc<dyn crate::shell::host::ShellHost>>,
    preferences: Option<crate::shell::preferences::PreferencesStore>,
    zotero_port: u16,
    discovery_port: Option<u16>,
    lifetime: Arc<()>,
    automation: Arc<automation::Automation>,
    initialized: Arc<std::sync::Mutex<Option<WorkspaceId>>>,
    reports: Arc<std::sync::Mutex<sync::Reports>>,
    transfer_lock: Arc<std::sync::Mutex<()>>,
    registry: Arc<JobRegistry>,
    session: Arc<WorkspaceSession>,
    services: LibraryServices,
}

impl LibraryHandlers {
    pub fn new(
        registry: Arc<JobRegistry>,
        session: Arc<WorkspaceSession>,
        services: LibraryServices,
    ) -> Self {
        Self {
            host: None,
            preferences: None,
            zotero_port: 23119,
            discovery_port: None,
            lifetime: Default::default(),
            automation: Default::default(),
            generation: Default::default(),
            initialized: Default::default(),
            reports: Default::default(),
            transfer_lock: Default::default(),
            registry,
            session,
            services,
        }
    }

    pub fn with_shell(
        mut self,
        host: Arc<dyn crate::shell::host::ShellHost>,
        store: crate::shell::preferences::PreferencesStore,
    ) -> Self {
        self.host = Some(host);
        self.preferences = Some(store);
        self
    }

    /// Port zero disables the loopback API for an explicitly offline reader.
    pub fn with_zotero_port(mut self, port: u16) -> Self {
        self.zotero_port = port;
        self
    }

    /// A local provider is selected by the trusted host, never by a webview.
    pub fn with_discovery_port(mut self, port: u16) -> Self {
        self.discovery_port = Some(port);
        self
    }

    fn literature<'a>(&'a self, workspace: &'a WorkspaceId) -> Literature<'a> {
        Literature {
            session: &self.session,
            workspace,
        }
    }

    fn job_services(&self) -> JobServices {
        JobServices {
            events: Arc::clone(&self.services.events),
            jobs: self.services.jobs.clone(),
            progress: self.services.job_progress.clone(),
        }
    }

    fn papers_list(&self, workspace: &WorkspaceId, payload: Payload) -> Result<Value, AppError> {
        let map = object(payload, "literature.papers.list")?;
        reject_unknown(
            &map,
            &[
                "projectId",
                "tag",
                "author",
                "year",
                "readingStatus",
                "folderId",
                "q",
                "fileState",
                "sourceState",
                "hasNote",
                "limit",
                "offset",
            ],
            "literature.papers.list",
        )?;
        let project_id = required_id(&map, "projectId")?;
        let limit = optional_u64(&map, "limit")?.unwrap_or(50).clamp(1, 200);
        let offset = optional_u64(&map, "offset")?.unwrap_or(0);
        let filters = PaperFilters {
            tag: optional_string(&map, "tag")?,
            author: optional_string(&map, "author")?,
            year: optional_i64(&map, "year")?,
            reading_status: optional_string(&map, "readingStatus")?,
            folder_id: map.get("folderId").cloned(),
            q: optional_string(&map, "q")?,
            file_state: optional_string(&map, "fileState")?,
            source_state: optional_string(&map, "sourceState")?,
            has_note: map.get("hasNote").and_then(Value::as_bool),
        };
        self.literature(workspace)
            .list_papers(&project_id, &filters, limit as i64, offset as i64)
    }

    fn papers_get(&self, workspace: &WorkspaceId, payload: Payload) -> Result<Value, AppError> {
        let map = object(payload, "literature.papers.get")?;
        reject_unknown(&map, &["projectId", "paperId"], "literature.papers.get")?;
        let project_id = required_id(&map, "projectId")?;
        let paper_id = required_id(&map, "paperId")?;
        self.literature(workspace).get_paper(&project_id, &paper_id)
    }

    fn annotations_list(
        &self,
        workspace: &WorkspaceId,
        payload: Payload,
    ) -> Result<Value, AppError> {
        let map = object(payload, "literature.annotations.list")?;
        reject_unknown(
            &map,
            &["projectId", "paperId"],
            "literature.annotations.list",
        )?;
        let project_id = required_id(&map, "projectId")?;
        let paper_id = required_id(&map, "paperId")?;
        self.literature(workspace)
            .list_annotations(&project_id, &paper_id)
    }

    fn annotations_create(
        &self,
        workspace: &WorkspaceId,
        payload: Payload,
    ) -> Result<Value, AppError> {
        let map = object(payload, "literature.annotations.create")?;
        reject_unknown(
            &map,
            &["projectId", "paperId", "annotation"],
            "literature.annotations.create",
        )?;
        let project_id = required_id(&map, "projectId")?;
        let paper_id = required_id(&map, "paperId")?;
        let raw = map
            .get("annotation")
            .ok_or_else(|| invalid("缺少 annotation", "annotation"))?;
        let annotation = CreateAnnotation::parse(raw)?;
        self.literature(workspace)
            .create_annotation(&project_id, &paper_id, &annotation)
    }

    fn paper_note(&self, workspace: &WorkspaceId, payload: Payload) -> Result<Value, AppError> {
        let map = object(payload, "literature.paperNote.get")?;
        reject_unknown(&map, &["projectId", "paperId"], "literature.paperNote.get")?;
        let project_id = required_id(&map, "projectId")?;
        let paper_id = required_id(&map, "paperId")?;
        self.literature(workspace)
            .paper_note(&project_id, &paper_id)
    }

    fn search_query(&self, workspace: &WorkspaceId, payload: Payload) -> Result<Value, AppError> {
        let map = object(payload, "search.query")?;
        reject_unknown(
            &map,
            &[
                "scope",
                "projectId",
                "query",
                "kinds",
                "filters",
                "limit",
                "offset",
                "rerank",
                "strategy",
                "includeDeleted",
                "embeddingProfileId",
            ],
            "search.query",
        )?;
        let scope = scope_of(&map, true)?;
        let raw_query = required_string(&map, "query")?;
        if raw_query.chars().count() > 512 {
            return Err(invalid("query 最长 512 个字符", "query"));
        }
        let normalized = search::normalize_query(&raw_query)?;
        let limit = optional_u64(&map, "limit")?.unwrap_or(20).clamp(1, 100) as usize;
        let offset = optional_u64(&map, "offset")?.unwrap_or(0) as usize;
        if offset > 100_000 {
            return Err(invalid("offset 不能超过 100000", "offset"));
        }
        let include_deleted = map
            .get("includeDeleted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut filters = search::Filters {
            sources: Vec::new(),
            entity_types: Vec::new(),
            paper_ids: Vec::new(),
            updated_after: None,
        };
        if let Some(value) = map.get("kinds") {
            let kinds = string_array(value, "kinds")?;
            for kind in kinds {
                let entity = match kind.as_str() {
                    "paper" | "paper_metadata" | "paper_fulltext" => "paper",
                    "note" => "note",
                    "db_record" => "db_record",
                    "idea" => "idea",
                    "experiment" | "experiment_outline" | "experiment_results" => "experiment",
                    other => return Err(invalid(format!("未知的 kinds 值：{other}"), "kinds")),
                };
                if !filters
                    .entity_types
                    .iter()
                    .any(|existing| existing == entity)
                {
                    filters.entity_types.push(entity.to_owned());
                }
            }
        }
        let request_body = match (&scope, map.get("filters")) {
            (_, None) => None,
            (_, Some(value)) => Some(
                value
                    .as_object()
                    .ok_or_else(|| invalid("filters 必须是对象", "filters"))?,
            ),
        };
        if let Some(filters_map) = request_body {
            reject_unknown(
                &filters_map.clone(),
                &[
                    "sources",
                    "entityTypes",
                    "yearMin",
                    "yearMax",
                    "authors",
                    "paperIds",
                    "updatedAfter",
                ],
                "search.query.filters",
            )?;
            preferences::validate(filters_map)?;
            if let Some(value) = filters_map.get("sources") {
                for source in string_array(value, "sources")? {
                    if !model::is_source_type(&source) {
                        return Err(invalid(format!("未知的 sources 值：{source}"), "sources"));
                    }
                    filters.sources.push(source);
                }
            }
            if let Some(value) = filters_map.get("entityTypes") {
                for kind in string_array(value, "entityTypes")? {
                    if !store::is_entity_type(&kind) {
                        return Err(invalid(
                            format!("未知的 entityTypes 值：{kind}"),
                            "entityTypes",
                        ));
                    }
                    if !filters
                        .entity_types
                        .iter()
                        .any(|existing| existing == &kind)
                    {
                        filters.entity_types.push(kind);
                    }
                }
            }
            if let Some(value) = filters_map.get("paperIds") {
                for id in string_array(value, "paperIds")? {
                    if !ids::is_valid_id(&id) {
                        return Err(invalid("paperIds 必须是 UUIDv7", "paperIds"));
                    }
                    filters.paper_ids.push(id);
                }
            }
            if let Some(value) = filters_map.get("updatedAfter") {
                filters.updated_after = Some(
                    value
                        .as_str()
                        .ok_or_else(|| invalid("updatedAfter 必须是字符串", "updatedAfter"))?
                        .to_owned(),
                );
            }
        }

        let global = self
            .session
            .handle(workspace, DatabaseKind::Global)
            .map_err(|error| to_app_error(&error))?;
        let mut targets = Vec::new();
        let (request_project, project_name, archived) = match &scope {
            Scope::Global => {
                // Global search spans every project partition (notes,
                // records, ideas, experiments) plus global papers, exactly
                // like the legacy global search.
                let projects = self
                    .session
                    .projects(workspace, true)
                    .map_err(|error| to_app_error(&error))?;
                for project in projects {
                    if self
                        .session
                        .open_project(workspace, &project.project_id)
                        .is_err()
                    {
                        continue;
                    }
                    let handle = match self.session.project_handle(workspace, &project.project_id) {
                        Ok(handle) => handle,
                        Err(_) => continue,
                    };
                    let info = self
                        .literature(workspace)
                        .project_info(&project.project_id)?;
                    targets.push(search::Target {
                        key: format!("project:{}", project.project_id),
                        partition: Partition::Project,
                        handle,
                        project_id: project.project_id,
                        name: info.name,
                        archived: info.archived,
                        restricted: None,
                    });
                }
                (String::new(), String::new(), false)
            }
            Scope::Project(project_id) => {
                self.session
                    .open_project(workspace, project_id)
                    .map_err(|error| to_app_error(&error))?;
                let info = self.literature(workspace).project_info(project_id)?;
                let handle = self
                    .session
                    .project_handle(workspace, project_id)
                    .map_err(|error| to_app_error(&error))?;
                targets.push(search::Target {
                    key: format!("project:{project_id}"),
                    partition: Partition::Project,
                    handle,
                    project_id: project_id.clone(),
                    name: info.name.clone(),
                    archived: info.archived,
                    restricted: None,
                });
                (project_id.clone(), info.name, info.archived)
            }
        };
        let restricted = match &scope {
            Scope::Global => None,
            Scope::Project(project_id) => Some(self.linked_doc_ids(workspace, project_id)?),
        };
        targets.push(search::Target {
            key: "global".to_owned(),
            partition: Partition::Global,
            handle: Arc::clone(&global),
            project_id: request_project.clone(),
            name: project_name.clone(),
            archived,
            restricted,
        });

        let l = self.literature(workspace);
        if let Some(filters_map) = request_body {
            preferences::restrict(&l, &mut targets, filters_map)?;
            filters.paper_ids.clear();
        }
        let ranking = semantic::Ranking::prepare(&l, &map, &normalized.raw)?;
        let request = search::QueryRequest {
            normalized,
            project_id: request_project,
            project_name,
            archived,
            filters,
            limit,
            offset,
            include_deleted,
        };
        let result = search::run(&global, &targets, &request, ranking)?;
        self.session
            .ensure_generation(workspace)
            .map_err(|e| to_app_error(&e))?;
        Ok(result)
    }

    fn search_status(&self, workspace: &WorkspaceId, payload: Payload) -> Result<Value, AppError> {
        let map = object(payload, "search.index.status")?;
        reject_unknown(&map, &["scope", "projectId"], "search.index.status")?;
        let scope = scope_of(&map, false)?;
        self.status_of(workspace, &scope)
    }

    fn status_of(&self, workspace: &WorkspaceId, scope: &Scope) -> Result<Value, AppError> {
        let (handle, partition, scope_id) = match scope {
            Scope::Global => (
                self.session
                    .handle(workspace, DatabaseKind::Global)
                    .map_err(|error| to_app_error(&error))?,
                Partition::Global,
                String::new(),
            ),
            Scope::Project(project_id) => {
                self.session
                    .open_project(workspace, project_id)
                    .map_err(|error| to_app_error(&error))?;
                (
                    self.session
                        .project_handle(workspace, project_id)
                        .map_err(|error| to_app_error(&error))?,
                    Partition::Project,
                    project_id.clone(),
                )
            }
        };
        let mut status = handle
            .with(|conn| {
                store::index_status(
                    conn,
                    partition,
                    partition.scope_kind(),
                    &scope_id,
                    &self.registry.running(),
                )
            })
            .map_err(|error| {
                AppError::new(ErrorCode::Internal, format!("读取索引状态失败：{error}"))
            })?;
        semantic::status(&self.literature(workspace), &mut status)?;
        Ok(status)
    }

    fn search_reindex(&self, ctx: &RequestContext, payload: Payload) -> Result<Value, AppError> {
        let workspace = workspace(ctx)?;
        let map = object(payload, "search.index.reindex")?;
        reject_unknown(
            &map,
            &["scope", "projectId", "reparsePdf", "rebuildVector"],
            "search.index.reindex",
        )?;
        let scope = scope_of(&map, true)?;
        if let Scope::Project(project_id) = &scope {
            let info = self.literature(workspace).project_info(project_id)?;
            if info.archived {
                return Err(AppError::new(
                    ErrorCode::ArchivedReadOnly,
                    format!("项目《{}》已归档，不能重建索引", info.name),
                ));
            }
        }
        let request = ReindexRequest {
            scope,
            reparse_pdf: map
                .get("reparsePdf")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            rebuild_vector: map
                .get("rebuildVector")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        let services = self.job_services();
        let job_id = jobs::start(&self.session, &services, &self.registry, ctx, request)?;
        Ok(json!({ "jobId": job_id }))
    }

    fn search_cancel(&self, ctx: &RequestContext, payload: Payload) -> Result<Value, AppError> {
        workspace(ctx)?;
        let map = object(payload, "search.index.cancel")?;
        reject_unknown(&map, &["jobId"], "search.index.cancel")?;
        let job_id = map
            .get("jobId")
            .and_then(Value::as_str)
            .filter(|value| (1..=64).contains(&value.chars().count()))
            .ok_or_else(|| invalid("jobId 必须是 1-64 个字符", "jobId"))?
            .to_owned();
        let services = self.job_services();
        let now = jobs::cancel(&self.session, &self.registry, &services, ctx, &job_id)?;
        Ok(Value::String(now))
    }

    /// Doc ids of the papers a project links, used to keep project-scope search
    /// from seeing another project's paper documents.
    fn linked_doc_ids(
        &self,
        workspace: &WorkspaceId,
        project_id: &str,
    ) -> Result<Vec<String>, AppError> {
        let handle = self
            .session
            .project_handle(workspace, project_id)
            .map_err(|error| to_app_error(&error))?;
        store::with_app(&handle, |conn| {
            let internal = |error: rusqlite::Error| {
                AppError::new(
                    ErrorCode::Internal,
                    format!("读取项目文献链接失败：{error}"),
                )
            };
            let mut statement = conn
                .prepare("SELECT paper_id FROM project_papers WHERE project_id=?")
                .map_err(internal)?;
            let rows = statement
                .query_map([project_id], |row| row.get::<_, String>(0))
                .map_err(internal)?;
            let mut out = Vec::new();
            for row in rows {
                let paper_id = row.map_err(internal)?;
                out.push(model::paper_metadata_doc_id(&paper_id));
            }
            out.sort();
            out.dedup();
            Ok(out)
        })
    }
}

impl DomainHandler for LibraryHandlers {
    fn attach_registry(&self, _: std::sync::Weak<crate::dispatch::DomainRegistry>) {
        self.workspace_changed();
    }
    fn workspace_changed(&self) {
        self.generation.close();
        if let Some(w) = self.session.current() {
            self.resume_reading(&w);
            let handler = self.clone();
            std::thread::spawn(move || handler.migrate_papers(&w));
        }
    }
    fn name(&self) -> &'static str {
        "library"
    }

    fn channels(&self) -> &'static [&'static str] {
        CHANNELS
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome, AppError> {
        ctx.check_cancelled()?;
        let workspace = workspace(ctx)?;
        self.session
            .ensure_generation(workspace)
            .map_err(|e| to_app_error(&e))?;
        if self.preferences.is_some() {
            let mut initialized = self.initialized.lock().map_err(common::db)?;
            if initialized.as_ref() != Some(workspace) {
                automation::resume(self, &self.literature(workspace));
                *initialized = Some(workspace.clone());
            }
        }
        let value = match channel {
            "literature.papers.list" => self.papers_list(workspace, payload)?,
            "literature.papers.get" => self.papers_get(workspace, payload)?,
            "literature.annotations.list" => self.annotations_list(workspace, payload)?,
            "literature.annotations.create" => self.annotations_create(workspace, payload)?,
            "literature.paperNote.get" => self.paper_note(workspace, payload)?,
            "search.query" => self.search_query(workspace, payload)?,
            "search.index.status" => self.search_status(workspace, payload)?,
            "search.index.reindex" => self.search_reindex(ctx, payload)?,
            "search.index.cancel" => self.search_cancel(ctx, payload)?,
            ch if CHANNELS.contains(&ch) => {
                let m = match payload {
                    Payload::Absent | Payload::Null
                        if matches!(ch, "literature.zotero.libraries" | "search.policy.get") =>
                    {
                        Map::new()
                    }
                    _ => object(payload, ch)?,
                };
                match ch {
                    name if name.starts_with("literature.attachments.") => {
                        self.attachment_command(workspace, ch, &m)?
                    }
                    "literature.reading.load"
                    | "literature.reading.anchors"
                    | "literature.reading.decorate"
                    | "literature.reading.mark" => {
                        self.literature(workspace).reading_command(ch, &m)?
                    }
                    name if name.starts_with("literature.reading.") => {
                        self.generation_command(workspace, ch, &m)?
                    }
                    "literature.papers.unlink" => {
                        self.cancel_reading_paper(
                            workspace,
                            &required_id(&m, "projectId")?,
                            &required_id(&m, "paperId")?,
                        )?;
                        folders::dispatch(&self.literature(workspace), ch, &m, ctx.actor())?
                    }
                    name if name.starts_with("literature.zotero.") => {
                        zotero::dispatch(self, ch, &m)?
                    }
                    name if name.starts_with("literature.import.")
                        || name.starts_with("literature.sync.")
                        || name == "literature.folders.import" =>
                    {
                        transfer::dispatch(self, ctx, ch, &m)?
                    }
                    name if name.starts_with("literature.matrix.")
                        || name == "literature.overview.comparison" =>
                    {
                        matrix::dispatch(&self.literature(workspace), ch, &m, ctx.actor())?
                    }
                    name if name.starts_with("literature.paperNote.")
                        || name.starts_with("literature.annotations.")
                        || name.starts_with("literature.overview.") =>
                    {
                        notes::dispatch(self, ctx, ch, &m)?
                    }
                    "literature.papers.bibtex"
                    | "literature.library.parseBib"
                    | "literature.library.importEntries"
                    | "literature.library.updateEntry" => {
                        catalog::dispatch(&self.literature(workspace), ch, &m, ctx.actor())?
                    }
                    "literature.library.metadata"
                    | "literature.library.discover"
                    | "literature.library.subscriptions"
                    | "literature.library.subscriptionResults"
                    | "literature.library.subscriptionState"
                    | "literature.library.subscriptionSeen"
                    | "literature.library.subscribe"
                    | "literature.library.unsubscribe"
                    | "literature.library.refreshFeed"
                    | "literature.library.watches"
                    | "literature.library.watch"
                    | "literature.library.unwatch" => {
                        automation::dispatch(self, &self.literature(workspace), ch, &m)?
                    }
                    name if name.starts_with("literature.library.") => {
                        organization::dispatch(&self.literature(workspace), ch, &m)?
                    }
                    name if name.starts_with("search.") => {
                        preferences::dispatch(&self.literature(workspace), ch, &m)?
                    }
                    "literature.folders.list"
                        if matches!(
                            ctx.mcp_principal(),
                            Some((_, "paper_folder_delete", false))
                        ) && m.contains_key("previewDeleteId") =>
                    {
                        folders::preview(&self.literature(workspace), &m)?
                    }
                    _ => folders::dispatch(&self.literature(workspace), ch, &m, ctx.actor())?,
                }
            }
            other => {
                return Err(AppError::new(
                    ErrorCode::InvalidArgument,
                    format!("library 未注册命令：{other}"),
                ))
            }
        };
        ctx.check_cancelled()?;
        Ok(CommandOutcome::Data(value))
    }
}

/* --------------------------------------------------------------- helpers */

fn workspace(ctx: &RequestContext) -> Result<&WorkspaceId, AppError> {
    ctx.workspace()
        .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "没有打开的工作区"))
}

fn invalid(message: impl Into<String>, field: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message).detail("field", field)
}

fn object(payload: Payload, channel: &str) -> Result<Map<String, Value>, AppError> {
    match payload {
        Payload::Value(Value::Object(map)) => Ok(map),
        Payload::Absent | Payload::Null => {
            Err(invalid(format!("{channel} 需要对象参数"), "payload"))
        }
        Payload::Value(_) => Err(invalid(format!("{channel} 的参数必须是对象"), "payload")),
    }
}

fn reject_unknown(
    map: &Map<String, Value>,
    allowed: &[&str],
    channel: &str,
) -> Result<(), AppError> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid(format!("{channel} 不接受字段 {key}"), key));
        }
    }
    Ok(())
}

fn required_string(map: &Map<String, Value>, key: &str) -> Result<String, AppError> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("缺少 {key}"), key))
}

fn required_id(map: &Map<String, Value>, key: &str) -> Result<String, AppError> {
    let value = required_string(map, key)?;
    if !ids::is_valid_id(&value) {
        return Err(invalid(format!("{key} 必须是小写 UUIDv7"), key));
    }
    Ok(value)
}

fn optional_string(map: &Map<String, Value>, key: &str) -> Result<Option<String>, AppError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid(format!("{key} 必须是字符串"), key)),
    }
}

fn optional_u64(map: &Map<String, Value>, key: &str) -> Result<Option<u64>, AppError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| invalid(format!("{key} 必须是非负整数"), key)),
    }
}

fn optional_i64(map: &Map<String, Value>, key: &str) -> Result<Option<i64>, AppError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| invalid(format!("{key} 必须是整数"), key)),
    }
}

fn string_array(value: &Value, field: &str) -> Result<Vec<String>, AppError> {
    let array = value
        .as_array()
        .ok_or_else(|| invalid(format!("{field} 必须是数组"), field))?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        out.push(
            item.as_str()
                .ok_or_else(|| invalid(format!("{field} 的元素必须是字符串"), field))?
                .to_owned(),
        );
    }
    Ok(out)
}

/// Resolves the scope/project pair exactly like the legacy validator: explicit
/// `scope` must agree with `projectId`; when `scope` is omitted, a project id
/// means project scope and its absence means global.
fn scope_of(map: &Map<String, Value>, required: bool) -> Result<Scope, AppError> {
    let project = map
        .get("projectId")
        .map(|value| {
            value
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| invalid("projectId 必须是非空字符串", "projectId"))
        })
        .transpose()?;
    match map.get("scope") {
        None => {
            if required {
                return Err(invalid("scope 必填", "scope"));
            }
            match project {
                Some(project_id) => Ok(Scope::Project(project_id)),
                None => Ok(Scope::Global),
            }
        }
        Some(value) => {
            let scope = value
                .as_str()
                .ok_or_else(|| invalid("scope 必须是 project 或 global", "scope"))?;
            match (scope, project) {
                ("project", Some(project_id)) => Ok(Scope::Project(project_id)),
                ("project", None) => Err(invalid("project scope requires projectId", "projectId")),
                ("global", None) => Ok(Scope::Global),
                ("global", Some(_)) => Err(invalid(
                    "global scope does not accept projectId",
                    "projectId",
                )),
                _ => Err(invalid("scope 必须是 project 或 global", "scope")),
            }
        }
    }
}

/// Current UTC time with millisecond precision, matching the legacy ISO shape
/// (`2026-01-05T09:01:00.000Z`).
pub fn now_iso() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    iso_from_millis(millis)
}

pub fn iso_from_millis(millis: i64) -> String {
    let seconds = millis.div_euclid(1000);
    let millis_part = millis.rem_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (time / 3600, (time % 3600) / 60, time % 60);
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis_part:03}Z")
}
