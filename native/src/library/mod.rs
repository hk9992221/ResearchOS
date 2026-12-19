//! A4 domain: literature library and search.
//!
//! Nine pilot channels are registered here; every other `literature.*` /
//! `search.*` command stays unregistered on purpose (see
//! `docs/tauri/runs/r01/A4/requests.md`). Reads and writes go through A1's
//! [`WorkspaceSession`]; index rebuilds run as real jobs with
//! `job.progress` / `job.done` events through the injected [`EventPort`].

pub mod chunk;
pub mod extract;
pub mod ids;
pub mod jobs;
pub mod literature;
pub mod model;
pub mod pdf;
pub mod resource;
pub mod search;
pub mod store;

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

/// The exact pilot surface. Anything else must fail as an unknown channel so a
/// missing command can never look like a successful empty result.
pub const CHANNELS: &[&str] = &[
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
pub struct LibraryServices {
    pub events: Arc<dyn EventPort>,
    pub jobs: Option<Arc<dyn JobPort>>,
    /// A6's progress/terminal port for jobs A4 executes itself. Wired together
    /// with `jobs`, it is the only publisher of `job.progress` / `job.done`.
    pub job_progress: Option<Arc<dyn JobProgressPort>>,
}

pub struct LibraryHandlers {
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
            registry,
            session,
            services,
        }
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
                    "paper_metadata" | "paper_fulltext" => "paper",
                    "note" => "note",
                    "db_record" => "db_record",
                    "idea" => "idea",
                    "experiment_outline" | "experiment_results" => "experiment",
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
            if filters_map.contains_key("yearMin")
                || filters_map.contains_key("yearMax")
                || filters_map.contains_key("authors")
            {
                return Err(invalid(
                    "filters.yearMin/yearMax/authors 尚未在 native 检索中实现",
                    "filters",
                ));
            }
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
        search::run(&global, &targets, &request)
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
        handle
            .with(|conn| store::index_status(conn, partition, partition.scope_kind(), &scope_id))
            .map_err(|error| {
                AppError::new(ErrorCode::Internal, format!("读取索引状态失败：{error}"))
            })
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
                .prepare("SELECT paper_id FROM project_papers")
                .map_err(internal)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(internal)?;
            let mut out = Vec::new();
            for row in rows {
                let paper_id = row.map_err(internal)?;
                out.push(model::paper_metadata_doc_id(&paper_id));
                out.push(model::paper_fulltext_doc_id(&paper_id));
            }
            out.sort();
            out.dedup();
            Ok(out)
        })
    }
}

impl DomainHandler for LibraryHandlers {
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
        let workspace = workspace(ctx)?;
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
