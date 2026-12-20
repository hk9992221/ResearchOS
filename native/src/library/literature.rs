//! `literature.papers.*`, `literature.annotations.*` and
//! `literature.paperNote.get`.
//!
//! Ports of `library/query.ts`, `annotations.ts` and `library/papernote.ts` over
//! A1's session. One deliberate behaviour change is documented in the run
//! report: `annotations.create` validates `pageNo` against the real page count
//! of the PDF copy instead of accepting any positive integer.

use std::path::Path;
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::contracts::context::WorkspaceId;
use crate::contracts::error::{AppError, ErrorCode};
use crate::storage::{DatabaseKind, WorkspaceSession};

use super::extract::workspace_path;
use super::ids::{is_valid_id, new_id};
use super::pdf;
use super::store::WithApp;

type StorageResult<T> = Result<T, AppError>;

fn storage(error: crate::storage::StorageError) -> AppError {
    crate::storage::session::to_app_error(&error)
}

fn invalid(message: impl Into<String>, field: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message).detail("field", field)
}

pub struct Literature<'a> {
    pub session: &'a Arc<WorkspaceSession>,
    pub workspace: &'a WorkspaceId,
}

pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    pub archived: bool,
}

impl<'a> Literature<'a> {
    pub(super) fn global(&self) -> StorageResult<Arc<crate::storage::DbHandle>> {
        self.session
            .handle(self.workspace, DatabaseKind::Global)
            .map_err(storage)
    }

    pub(super) fn project_handle(
        &self,
        project_id: &str,
    ) -> StorageResult<Arc<crate::storage::DbHandle>> {
        self.session
            .open_project(self.workspace, project_id)
            .map_err(storage)?;
        self.session
            .project_handle(self.workspace, project_id)
            .map_err(storage)
    }

    pub fn project_info(&self, project_id: &str) -> StorageResult<ProjectInfo> {
        let global = self.global()?;
        global.with_app(|conn| {
            conn.query_row(
                "SELECT id, name, status FROM projects WHERE id = ?",
                params![project_id],
                |row| {
                    Ok(ProjectInfo {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        archived: row.get::<_, String>(2)? == "archived",
                    })
                },
            )
            .optional()
            .map_err(|error| {
                AppError::new(
                    ErrorCode::Internal,
                    format!("project lookup failed: {error}"),
                )
            })?
            .ok_or_else(|| {
                AppError::new(ErrorCode::NotFound, format!("项目 {project_id} 不存在"))
                    .detail("project_id", project_id)
            })
        })
    }

    pub(super) fn require_active(&self, project_id: &str) -> StorageResult<ProjectInfo> {
        let info = self.project_info(project_id)?;
        if info.archived {
            return Err(AppError::new(
                ErrorCode::ArchivedReadOnly,
                format!("项目《{}》已归档，只能查看", info.name),
            )
            .detail("project_id", project_id));
        }
        Ok(info)
    }

    pub(crate) fn require_paper(&self, paper_id: &str) -> StorageResult<Value> {
        if !is_valid_id(paper_id) {
            return Err(invalid(
                format!(
                    "无效的文献 ID {}",
                    serde_json::to_string(paper_id).unwrap_or_default()
                ),
                "paper_id",
            ));
        }
        let global = self.global()?;
        let looked_up =
            global.with_app(|conn| {
                Ok::<_, AppError>(
            conn.query_row(
                "SELECT id, zotero_library_id, zotero_key, attachment_key, metadata, file_path,
                        file_hash, file_size, file_state, source_state, last_synced_at,
                        imported_at, updated_at
                   FROM papers WHERE id = ?",
                params![paper_id],
                |row| {
                    let mut map = Map::new();
                    map.insert("id".into(), json!(row.get::<_, String>(0)?));
                    map.insert("zoteroLibraryId".into(), json!(row.get::<_, String>(1)?));
                    map.insert("zoteroKey".into(), json!(row.get::<_, String>(2)?));
                    map.insert("attachmentKey".into(), json!(row.get::<_, Option<String>>(3)?));
                    map.insert("metadata".into(), json!(row.get::<_, String>(4)?));
                    map.insert("filePath".into(), json!(row.get::<_, Option<String>>(5)?));
                    map.insert("fileHash".into(), json!(row.get::<_, Option<String>>(6)?));
                    map.insert("fileSize".into(), json!(row.get::<_, Option<i64>>(7)?));
                    map.insert("fileState".into(), json!(row.get::<_, String>(8)?));
                    map.insert("sourceState".into(), json!(row.get::<_, String>(9)?));
                    map.insert("lastSyncedAt".into(), json!(row.get::<_, Option<String>>(10)?));
                    map.insert("importedAt".into(), json!(row.get::<_, String>(11)?));
                    map.insert("updatedAt".into(), json!(row.get::<_, String>(12)?));
                    Ok(Value::Object(map))
                },
            )
            .optional())
            })?;
        let row = looked_up.map_err(|error| {
            AppError::new(ErrorCode::Internal, format!("paper lookup failed: {error}"))
        })?;
        row.ok_or_else(|| {
            AppError::new(ErrorCode::NotFound, format!("文献 {paper_id} 不存在"))
                .detail("paper_id", paper_id)
        })
    }

    fn require_record(&self, paper_id: &str) -> StorageResult<PaperRecord> {
        if !is_valid_id(paper_id) {
            return Err(invalid("无效的文献 ID", "paper_id"));
        }
        self.global()?.with_app(|conn| {
            paper_row(conn, paper_id).map_err(internal)?.ok_or_else(|| {
                AppError::new(ErrorCode::NotFound, "文献不存在").detail("paper_id", paper_id)
            })
        })
    }

    /// Resolve an explicit version only through its project paper and parent attachment.
    pub fn revision_path(
        &self,
        project_id: &str,
        paper_id: &str,
        revision_id: &str,
    ) -> StorageResult<String> {
        if !is_valid_id(project_id) || !is_valid_id(paper_id) || !is_valid_id(revision_id) {
            return Err(invalid("无效的文献附件位置", "revisionId"));
        }
        let paper = self.require_record(paper_id)?;
        let project = self.project_handle(project_id)?;
        if paper_id == revision_id {
            let legacy = format!("library/papers/{paper_id}/source.pdf");
            if paper.file_path.as_deref() == Some(legacy.as_str())
                && project.with_app(|db| {
                    db.query_row(
                        "SELECT EXISTS (SELECT 1 FROM project_papers p
                         WHERE p.project_id=? AND p.paper_id=?
                         AND NOT EXISTS (SELECT 1 FROM paper_sources s WHERE s.paper_id=p.paper_id))",
                        params![project_id, paper_id],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(internal)
                })?
            {
                return Ok(legacy);
            }
        }
        let (hash, size) = project.with_app(|db| {
            db.query_row(
                "SELECT r.file_hash,r.file_size FROM project_papers p
                 JOIN paper_sources s ON s.paper_id=p.paper_id
                 JOIN paper_attachments a ON a.paper_id=s.paper_id AND a.kind='pdf'
                 JOIN paper_attachment_revisions r ON r.attachment_id=a.id
                 WHERE p.project_id=? AND p.paper_id=? AND r.id=?",
                params![project_id, paper_id, revision_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
            )
            .optional()
            .map_err(internal)?
            .ok_or_else(|| AppError::new(ErrorCode::NotFound, "文献附件不存在"))
        })?;
        let relative = object_path(project_id, &hash, "pdf")?;
        let file = super::resource::WorkspaceFiles::resolve(&self.root()?, &relative)?;
        if size != file.size {
            return Err(AppError::new(ErrorCode::Conflict, "文献附件已更改"));
        }
        Ok(relative)
    }

    pub(super) fn root(&self) -> StorageResult<std::path::PathBuf> {
        let root = self
            .session
            .root()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "no workspace is open"))?;
        self.session
            .ensure_generation(self.workspace)
            .map_err(storage)?;
        Ok(root)
    }

    fn page_count(&self, paper: &Value) -> StorageResult<Option<u32>> {
        let Some(relative) = paper.get("filePath").and_then(Value::as_str) else {
            return Ok(None);
        };
        if relative.trim().is_empty() {
            return Ok(None);
        }
        let file = match super::resource::WorkspaceFiles::resolve(&self.root()?, relative) {
            Ok(file) => file,
            Err(error) if error.code() == ErrorCode::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let Ok(data) = std::fs::read(&file.absolute) else {
            return Ok(None);
        };
        if paper["revisionId"].is_string()
            && paper["fileHash"].as_str() != Some(&crate::storage::sha256::hex_digest(&data))
        {
            return Err(AppError::new(ErrorCode::Conflict, "文献附件已更改"));
        }
        let pages = match pdf::page_count(&data) {
            0 => pdf::upload::pages(&data).unwrap_or_default(),
            n => n,
        };
        Ok((pages > 0).then_some(pages))
    }

    /* ---------------------------------------------------------- papers */

    pub fn list_papers(
        &self,
        project_id: &str,
        filters: &PaperFilters,
        limit: i64,
        offset: i64,
    ) -> StorageResult<Value> {
        self.project_info(project_id)?;
        let handle = self.project_handle(project_id)?;
        let global = self.global()?;
        let root = self.root()?;
        let limit = limit.clamp(1, 200);
        let offset = offset.max(0);
        // Workflow queries lock global before project. Never wait for global
        // while holding the project connection during a parallel graph load.
        let links = handle.with_app(|conn| link_rows(conn, project_id, filters))?;
        let papers = global.with_app(|conn| {
            let mut papers = Vec::with_capacity(links.len());
            for link in links {
                if let Some(paper) = paper_row(conn, &link.paper_id).map_err(|error| {
                    AppError::new(ErrorCode::Internal, format!("paper lookup failed: {error}"))
                })? {
                    papers.push((link, paper));
                }
            }
            Ok(papers)
        })?;
        let items = handle.with_app(|conn| {
            let notes = note_ids(conn, project_id)?;
            let mut items: Vec<Value> = Vec::new();
            let mut total = 0i64;
            for (link, paper) in papers {
                let paper = paper.in_project(conn, project_id)?;
                let metadata = link
                    .metadata
                    .clone()
                    .unwrap_or_else(|| paper.raw_metadata.clone());
                let meta = parse_metadata(&metadata);
                let reading_status = link
                    .reading_status
                    .clone()
                    .unwrap_or_else(|| "unread".to_owned());
                if let Some(expected) = &filters.reading_status {
                    if expected != &reading_status {
                        continue;
                    }
                }
                let tags: Vec<Value> = link
                    .tags
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
                    .unwrap_or_default();
                if let Some(tag) = &filters.tag {
                    let wanted = tag.trim().to_lowercase();
                    let hit = tags.iter().any(|tag| {
                        tag.get("name")
                            .and_then(Value::as_str)
                            .map(|name| name.to_lowercase() == wanted)
                            .unwrap_or(false)
                    });
                    if !hit {
                        continue;
                    }
                }
                let note_id = notes.get(&link.paper_id).cloned();
                if let Some(expected) = filters.has_note {
                    if (note_id.is_some()) != expected {
                        continue;
                    }
                }
                if let Some(term) = filters
                    .q
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    let term = term.to_lowercase();
                    if !metadata.to_lowercase().contains(&term) {
                        continue;
                    }
                }
                if let Some(author) = filters
                    .author
                    .as_deref()
                    .map(|v| v.trim().to_lowercase())
                    .filter(|v| !v.is_empty())
                {
                    if !meta.authors.to_lowercase().contains(&author) {
                        continue;
                    }
                }
                if let Some(year) = filters.year {
                    if meta.year != year {
                        continue;
                    }
                }
                if let Some(state) = &filters.source_state {
                    if &paper.source_state != state {
                        continue;
                    }
                }
                let broken = paper.broken(&root);
                if let Some(state) = &filters.file_state {
                    let actual = if broken { "missing" } else { &paper.file_state };
                    if state != actual {
                        continue;
                    }
                }
                if total >= offset && (items.len() as i64) < limit {
                    let mut view = paper.view(
                        &metadata,
                        &meta,
                        note_id.clone(),
                        Some(link.linked_at.clone()),
                        broken,
                    );
                    let object = view.as_object_mut().expect("paper view object");
                    object.insert("pinned".into(), json!(link.pinned));
                    object.insert("tags".into(), Value::Array(tags));
                    object.insert("readingStatus".into(), json!(reading_status));
                    object.insert("versions".into(), json!(version_ids(conn, &link.paper_id)?));
                    object.insert("folderIds".into(), json!(folder_ids(conn, &link.paper_id)?));
                    items.push(view);
                }
                total += 1;
            }
            Ok(json!({
                "items": items,
                "total": total,
                "limit": limit,
                "offset": offset,
            }))
        })?;
        Ok(items)
    }

    /// Older clients omit the project on read-only diagnostics. Never guess
    /// which edition is intended when two projects link the same paper.
    pub(crate) fn diagnostic_paper(&self, project: Option<&str>, id: &str) -> StorageResult<Value> {
        if let Some(project) = project {
            return self.get_paper(project, id);
        }
        let mut scope = None;
        for info in self
            .session
            .projects(self.workspace, true)
            .map_err(storage)?
        {
            let p = info.project_id;
            if self.project_handle(&p)?.with_app(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_papers WHERE project_id=? AND paper_id=?)",
                    params![p, id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(internal)
            })? {
                if scope.is_some() {
                    return Err(invalid("文献已关联多个项目，请指定项目", "projectId"));
                }
                scope = Some(p);
            }
        }
        if let Some(project) = scope {
            self.get_paper(&project, id)
        } else {
            self.require_paper(id)
        }
    }

    pub fn get_paper(&self, project_id: &str, paper_id: &str) -> StorageResult<Value> {
        self.project_info(project_id)?;
        let handle = self.project_handle(project_id)?;
        let paper = self.require_record(paper_id)?;
        let root = self.root()?;
        handle.with_app(|conn| {
            let metadata = conn
                .query_row(
                    "SELECT metadata FROM paper_library WHERE project_id = ? AND paper_id = ?",
                    params![project_id, paper_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()
                .ok()
                .flatten()
                .flatten()
                .unwrap_or_else(|| paper.raw_metadata.clone());
            let linked_at = conn
                .query_row(
                    "SELECT linked_at FROM project_papers WHERE project_id = ? AND paper_id = ?",
                    params![project_id, paper_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .ok()
                .flatten();
            if linked_at.is_none() {
                return Err(AppError::new(
                    ErrorCode::NotFound,
                    format!("文献 {paper_id} 未关联到项目 {project_id}"),
                )
                .detail("paperId", paper_id));
            }
            let note_id = note_ids(conn, project_id)?.get(paper_id).cloned();
            let parsed = parse_metadata(&metadata);
            let row = paper.in_project(conn, project_id)?;
            Ok(row.view(&metadata, &parsed, note_id, linked_at, row.broken(&root)))
        })
    }

    /* ----------------------------------------------------- annotations */

    pub fn list_annotations(&self, project_id: &str, paper_id: &str) -> StorageResult<Value> {
        self.project_info(project_id)?;
        let handle = self.project_handle(project_id)?;
        handle.with_app(|conn| {
            require_linked(conn, project_id, paper_id)?;
            let mut statement = conn
                .prepare(
                    "SELECT id, paper_id, project_id, note_id, evidence_id, page_no, rects,
                            quote, color, locator, created_at, updated_at, comment
                       FROM paper_annotations
                      WHERE project_id = ? AND paper_id = ?
                      ORDER BY page_no, created_at, id",
                )
                .map_err(internal)?;
            let rows = statement
                .query_map(params![project_id, paper_id], annotation_row)
                .map_err(internal)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(internal)?);
            }
            Ok(Value::Array(out))
        })
    }

    pub fn create_annotation(
        &self,
        project_id: &str,
        paper_id: &str,
        input: &CreateAnnotation,
    ) -> StorageResult<Value> {
        self.require_active(project_id)?;
        let mut paper = self.get_paper(project_id, paper_id)?;
        let handle = self.project_handle(project_id)?;
        if let Some(locator) = &input.locator {
            if let Some(revision) = locator.get("revisionId").and_then(Value::as_str) {
                let file = self.attachment(project_id, paper_id, revision)?;
                if file["kind"] != "pdf" {
                    return Err(invalid("请选择 PDF 版本", "revisionId"));
                }
                paper["filePath"] = file["path"].clone();
                paper["fileHash"] = file["hash"].clone();
                paper["revisionId"] = file["revisionId"].clone();
            }
            if locator
                .get("revisionId")
                .is_some_and(|id| !id.is_string() || id != &paper["revisionId"])
                || locator
                    .get("fileHash")
                    .is_some_and(|hash| hash != &paper["fileHash"])
                || ["anchorId", "documentId", "translationId", "blockId"]
                    .iter()
                    .any(|key| locator.get(key).is_some())
            {
                return Err(invalid("阅读位置不属于当前 PDF", "locator"));
            }
        }
        if input.page_no < 1 {
            return Err(
                AppError::new(ErrorCode::InvalidArgument, "page_no 必须是从 1 开始的整数")
                    .detail("field", "page_no"),
            );
        }
        let page_count = self.page_count(&paper)?;
        match page_count {
            None => {
                return Err(AppError::new(
                    ErrorCode::InvalidArgument,
                    "无法校验页码：该文献没有可读取的 PDF 副本",
                )
                .detail("pageNo", input.page_no)
                .detail("reason", "pdf-unavailable"));
            }
            Some(count) if input.page_no > count => {
                return Err(AppError::new(
                    ErrorCode::InvalidArgument,
                    format!("页码 {} 超出文档页数 {}", input.page_no, count),
                )
                .detail("pageNo", input.page_no)
                .detail("pageCount", count));
            }
            Some(_) => {}
        }
        if input.quote.chars().count() > 20_000 {
            return Err(AppError::new(
                ErrorCode::LimitExceeded,
                "引用文本过长（上限 20000 字符）",
            ));
        }
        if let Some(note_id) = &input.note_id {
            self.validate_link(project_id, "note", note_id)?;
        }
        if let Some(evidence_id) = &input.evidence_id {
            self.validate_link(project_id, "evidence", evidence_id)?;
        }
        let id = new_id();
        let now = super::now_iso();
        let rects = serde_json::to_value(&input.rects).unwrap_or(Value::Array(Vec::new()));
        let mut locator = match &input.locator {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        if let Some(revision) = paper["revisionId"].as_str() {
            locator.insert("revisionId".into(), json!(revision));
        }
        locator.insert("pageNo".into(), json!(input.page_no));
        locator.insert("rects".into(), rects.clone());
        let locator_value = Value::Object(locator);
        handle.with_app(|conn| {
            require_linked(conn, project_id, paper_id)?;
            conn.execute(
                "INSERT INTO paper_annotations(id, paper_id, project_id, note_id, evidence_id,
                    page_no, rects, quote, color, locator, created_at, updated_at, comment)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    id,
                    paper_id,
                    project_id,
                    input.note_id,
                    input.evidence_id,
                    input.page_no,
                    rects.to_string(),
                    input.quote,
                    input.color,
                    locator_value.to_string(),
                    now,
                    now,
                    input.comment
                ],
            )
            .map_err(internal)?;
            conn.query_row(
                "SELECT id, paper_id, project_id, note_id, evidence_id, page_no, rects,
                        quote, color, locator, created_at, updated_at, comment
                   FROM paper_annotations WHERE id = ? AND project_id = ?",
                params![id, project_id],
                annotation_row,
            )
            .map_err(internal)
        })
    }

    pub(super) fn validate_link(
        &self,
        project_id: &str,
        kind: &str,
        id: &str,
    ) -> StorageResult<()> {
        let handle = self.project_handle(project_id)?;
        handle.with_app(|conn| {
            let table = if kind == "note" { "notes" } else { "evidence" };
            let row = conn
                .query_row(
                    &format!("SELECT deleted_at FROM {table} WHERE id = ?"),
                    params![id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(internal)?;
            match row {
                None => Err(AppError::new(
                    ErrorCode::NotFound,
                    format!(
                        "{} {id} 不存在",
                        if kind == "note" { "笔记" } else { "证据" }
                    ),
                )
                .detail(
                    if kind == "note" {
                        "note_id"
                    } else {
                        "evidence_id"
                    },
                    id,
                )),
                Some(Some(_)) => Err(AppError::new(
                    ErrorCode::EntityDeleted,
                    format!(
                        "{} {id} 已删除",
                        if kind == "note" { "笔记" } else { "证据" }
                    ),
                )
                .detail(
                    if kind == "note" {
                        "note_id"
                    } else {
                        "evidence_id"
                    },
                    id,
                )),
                Some(None) => Ok(()),
            }
        })
    }

    /* ---------------------------------------------------- paper notes */

    /// `null` when the paper has no live Paper Note.
    pub fn paper_note(&self, project_id: &str, paper_id: &str) -> StorageResult<Value> {
        self.project_info(project_id)?;
        let handle = self.project_handle(project_id)?;
        let root = self.root()?;
        handle.with_app(|conn| {
            require_linked(conn, project_id, paper_id)?;
            let row = conn
                .query_row(
                    "SELECT id, title, file_path, kind, description, paper_id, meta_json,
                            file_hash, file_mtime, file_state, created_at, updated_at, deleted_at
                       FROM notes
                      WHERE kind = 'paper_note' AND paper_id = ? AND deleted_at IS NULL
                      ORDER BY created_at, id LIMIT 1",
                    params![paper_id],
                    note_row,
                )
                .optional()
                .map_err(internal)?;
            let Some(note) = row else {
                return Ok(Value::Null);
            };
            if !note
                .file_path
                .starts_with(&format!("projects/{project_id}/notes/"))
            {
                return Err(invalid("笔记不属于当前项目", "file_path"));
            }
            let fields = decode_fields(&note.meta_json);
            let (body_md, body_hash) = match read_note_body(&root, &note.file_path) {
                Ok(file) => (
                    split_note_file(&file).to_owned(),
                    Some(super::chunk::hash_text(&file)),
                ),
                Err(_) => (String::new(), note.file_hash.clone()),
            };
            Ok(json!({
                "note": note.to_json(),
                "fields": fields,
                "bodyMd": body_md,
                "bodyHash": body_hash,
            }))
        })
    }
}

/* ------------------------------------------------------------- paper rows */

pub(crate) fn object_path(project_id: &str, hash: &str, kind: &str) -> StorageResult<String> {
    if !is_valid_id(project_id)
        || hash.len() != 64
        || !hash
            .bytes()
            .all(|v| v.is_ascii_hexdigit() && !v.is_ascii_uppercase())
    {
        return Err(invalid("无效的附件摘要或项目", "fileHash"));
    }
    let extension = match kind {
        "pdf" => "pdf",
        "document" | "translation" => "json",
        "file" => "bin",
        _ => return Err(invalid("无效的附件类型", "kind")),
    };
    Ok(format!(
        "projects/{project_id}/attachments/papers/{hash}.{extension}"
    ))
}

fn require_linked(db: &Connection, project: &str, paper: &str) -> StorageResult<()> {
    db.query_row(
        "SELECT 1 FROM project_papers WHERE project_id=? AND paper_id=?",
        params![project, paper],
        |_| Ok(()),
    )
    .optional()
    .map_err(internal)?
    .ok_or_else(|| AppError::new(ErrorCode::NotFound, "论文尚未关联到该项目"))
}

struct PaperRecord {
    id: String,
    zotero_library_id: String,
    zotero_key: String,
    attachment_key: Option<String>,
    raw_metadata: String,
    file_path: Option<String>,
    file_hash: Option<String>,
    file_size: Option<i64>,
    revision_id: Option<String>,
    original_revision: Option<String>,
    file_state: String,
    source_state: String,
    last_synced_at: Option<String>,
    imported_at: String,
    updated_at: String,
}

impl PaperRecord {
    /// Missing row means an unmigrated source. A null primary explicitly clears the PDF.
    fn in_project(mut self, conn: &Connection, project_id: &str) -> StorageResult<Self> {
        let source = conn.query_row(
            "SELECT s.primary_id,s.original_revision,s.synced_at,r.id,r.file_hash,r.file_size,s.attachment_key
             FROM paper_sources s
             LEFT JOIN paper_attachments a ON a.id=s.primary_id AND a.paper_id=s.paper_id
                  AND a.kind='pdf' AND a.removed_at IS NULL
             LEFT JOIN paper_attachment_revisions r ON r.id=a.current_revision AND r.attachment_id=a.id
             WHERE s.paper_id=?", [&self.id],
            |row| Ok((row.get::<_,Option<String>>(0)?,row.get::<_,Option<String>>(1)?,
                  row.get::<_,Option<String>>(2)?,row.get::<_,Option<String>>(3)?,
                  row.get::<_,Option<String>>(4)?,row.get::<_,Option<i64>>(5)?,row.get::<_,Option<String>>(6)?))
        ).optional().map_err(internal)?;
        if let Some((primary, original, synced, revision, hash, size, key)) = source {
            if key.is_some() || original.is_none() {
                self.attachment_key = key;
            }
            self.original_revision = original;
            self.revision_id = revision;
            self.last_synced_at = synced;
            self.file_path = hash
                .as_deref()
                .map(|h| object_path(project_id, h, "pdf"))
                .transpose()?;
            self.file_hash = hash;
            self.file_size = size;
            self.file_state = if primary.is_some() && self.revision_id.is_none() {
                "missing"
            } else {
                "ok"
            }
            .into();
        } else if self
            .file_path
            .as_deref()
            .is_some_and(|p| p != format!("library/papers/{}/source.pdf", self.id))
        {
            return Err(invalid("无效的文献副本路径", "file_path"));
        }
        Ok(self)
    }

    fn broken(&self, root: &Path) -> bool {
        let Some(relative) = self.file_path.as_deref().filter(|v| !v.trim().is_empty()) else {
            return self.file_state == "missing";
        };
        match super::resource::WorkspaceFiles::resolve(root, relative) {
            Ok(file) => self.revision_id.is_some() && self.file_size != Some(file.size as i64),
            Err(_) => true,
        }
    }

    fn view(
        &self,
        metadata: &str,
        meta: &ParsedMetadata,
        note_id: Option<String>,
        linked_at: Option<String>,
        broken: bool,
    ) -> Value {
        let parsed: Value = serde_json::from_str::<Value>(metadata)
            .ok()
            .filter(|value: &Value| value.is_object())
            .unwrap_or_else(|| json!({}));
        json!({
            "id": self.id,
            "zoteroLibraryId": self.zotero_library_id,
            "zoteroKey": self.zotero_key,
            "attachmentKey": self.attachment_key,
            "metadata": parsed,
            "filePath": self.file_path,
            "fileHash": self.file_hash,
            "fileSize": self.file_size,
            "revisionId":self.revision_id,
            "originalRevision":self.original_revision,
            "fileState": if broken { "missing" } else { self.file_state.as_str() },
            "sourceState": self.source_state,
            "lastSyncedAt": self.last_synced_at,
            "importedAt": self.imported_at,
            "updatedAt": self.updated_at,
            "title": meta.title,
            "authors": meta.authors,
            "year": if meta.year == 0 { Value::Null } else { json!(meta.year) },
            "doi": if meta.doi.is_empty() { Value::Null } else { json!(meta.doi) },
            "noteId": note_id,
            "linkedAt": linked_at,
            "broken": broken,
        })
    }
}

struct ParsedMetadata {
    title: String,
    authors: String,
    year: i64,
    doi: String,
}

fn parse_metadata(raw: &str) -> ParsedMetadata {
    let value: Value = serde_json::from_str::<Value>(raw)
        .ok()
        .filter(|value: &Value| value.is_object())
        .unwrap_or_else(|| json!({}));
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let mut authors: Vec<String> = Vec::new();
    if let Some(Value::Array(creators)) = value.get("creators") {
        for creator in creators {
            let last = creator
                .get("lastName")
                .and_then(Value::as_str)
                .unwrap_or("");
            let first = creator
                .get("firstName")
                .and_then(Value::as_str)
                .unwrap_or("");
            let joined = format!("{last} {first}");
            let name = if joined.trim().is_empty() {
                creator
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            } else {
                joined.trim().to_owned()
            };
            if !name.is_empty() {
                authors.push(name);
            }
        }
    }
    let date = text("date");
    let year = date
        .split(|c: char| !c.is_ascii_digit())
        .find(|field| field.len() == 4)
        .and_then(|field| field.parse::<i64>().ok())
        .unwrap_or(0);
    let doi = if text("doi").is_empty() {
        text("DOI")
    } else {
        text("doi")
    };
    ParsedMetadata {
        title: text("title"),
        authors: authors.join(", "),
        year,
        doi,
    }
}

fn paper_row(conn: &Connection, paper_id: &str) -> rusqlite::Result<Option<PaperRecord>> {
    conn.query_row(
        "SELECT id, zotero_library_id, zotero_key, attachment_key, metadata, file_path,
                file_hash, file_size, file_state, source_state, last_synced_at, imported_at,
                updated_at
           FROM papers WHERE id = ?",
        params![paper_id],
        |row| {
            Ok(PaperRecord {
                id: row.get(0)?,
                zotero_library_id: row.get(1)?,
                zotero_key: row.get(2)?,
                attachment_key: row.get(3)?,
                raw_metadata: row.get(4)?,
                file_path: row.get(5)?,
                file_hash: row.get(6)?,
                file_size: row.get(7)?,
                revision_id: None,
                original_revision: None,
                file_state: row.get(8)?,
                source_state: row.get(9)?,
                last_synced_at: row.get(10)?,
                imported_at: row.get(11)?,
                updated_at: row.get(12)?,
            })
        },
    )
    .optional()
}

fn internal(error: impl std::fmt::Display) -> AppError {
    AppError::new(
        ErrorCode::Internal,
        format!("literature query failed: {error}"),
    )
}

/* ----------------------------------------------------------- list filters */

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperFilters {
    pub tag: Option<String>,
    pub author: Option<String>,
    pub year: Option<i64>,
    pub reading_status: Option<String>,
    pub folder_id: Option<Value>,
    pub q: Option<String>,
    pub file_state: Option<String>,
    pub source_state: Option<String>,
    pub has_note: Option<bool>,
}

struct LinkRow {
    pinned: bool,
    paper_id: String,
    linked_at: String,
    reading_status: Option<String>,
    tags: Option<String>,
    metadata: Option<String>,
}

fn link_rows(
    conn: &Connection,
    project_id: &str,
    filters: &PaperFilters,
) -> Result<Vec<LinkRow>, AppError> {
    let (folder_cte, folder_filter) = match &filters.folder_id {
        None => (String::new(), String::new()),
        Some(Value::Null) => (
            String::new(),
            "AND NOT EXISTS (SELECT 1 FROM paper_folder_items i WHERE i.paper_id = p.paper_id)"
                .to_owned(),
        ),
        Some(Value::String(folder_id)) => {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM paper_folders WHERE id = ?",
                    params![folder_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(internal)?;
            if exists.is_none() {
                return Err(AppError::new(ErrorCode::NotFound, "文献文件夹不存在"));
            }
            (
                "WITH RECURSIVE subtree(id) AS (
                   SELECT id FROM paper_folders WHERE id = ?
                   UNION SELECT f.id FROM paper_folders f JOIN subtree s ON f.parent_id = s.id
                 ), filed AS (
                   SELECT f.folder_id, COALESCE(v.primary_id, f.paper_id) AS paper_id
                     FROM paper_folder_items f
                     LEFT JOIN paper_versions v ON f.paper_id = v.paper_id
                 )"
                .to_owned(),
                "AND p.paper_id IN (SELECT paper_id FROM filed WHERE folder_id IN (SELECT id FROM subtree))"
                    .to_owned(),
            )
        }
        Some(_) => return Err(invalid("folderId must be a string or null", "folderId")),
    };
    let sql = format!(
        "{folder_cte} SELECT p.paper_id, p.linked_at, l.reading_status, l.tags, l.metadata, pin.key IS NOT NULL
           FROM project_papers p
           LEFT JOIN project_settings pin ON pin.key = 'literature.pin.' || p.paper_id
           LEFT JOIN paper_library l ON p.paper_id = l.paper_id AND p.project_id = l.project_id
          WHERE p.project_id = ?
            AND p.paper_id NOT IN (SELECT paper_id FROM paper_versions)
            {folder_filter}
          ORDER BY pin.updated_at DESC, p.linked_at DESC, p.paper_id"
    );
    let mut statement = conn.prepare(&sql).map_err(internal)?;
    let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<LinkRow> {
        Ok(LinkRow {
            pinned: row.get(5)?,
            paper_id: row.get(0)?,
            linked_at: row.get(1)?,
            reading_status: row.get(2)?,
            tags: row.get(3)?,
            metadata: row.get(4)?,
        })
    };
    let mut out = Vec::new();
    if let Some(Value::String(folder_id)) = &filters.folder_id {
        let mut rows = statement
            .query_map(params![folder_id, project_id], map_row)
            .map_err(internal)?;
        while let Some(row) = rows.next() {
            out.push(row.map_err(internal)?);
        }
    } else {
        let mut rows = statement
            .query_map(params![project_id], map_row)
            .map_err(internal)?;
        while let Some(row) = rows.next() {
            out.push(row.map_err(internal)?);
        }
    }
    Ok(out)
}

fn note_ids(
    conn: &Connection,
    project_id: &str,
) -> Result<std::collections::HashMap<String, String>, AppError> {
    let _ = project_id;
    let mut statement = conn
        .prepare(
            "SELECT r.dst_id AS paper_id, n.id AS note_id
               FROM entity_relations r
               JOIN notes n ON n.id = r.src_id
              WHERE r.src_type = 'note' AND r.dst_type = 'paper' AND r.relation = 'references'
                AND n.kind = 'paper_note' AND n.deleted_at IS NULL
              ORDER BY r.dst_id, n.created_at, n.id",
        )
        .map_err(internal)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(internal)?;
    let mut out = std::collections::HashMap::new();
    for row in rows {
        let (paper_id, note_id) = row.map_err(internal)?;
        out.entry(paper_id).or_insert(note_id);
    }
    Ok(out)
}

fn folder_ids(conn: &Connection, paper_id: &str) -> Result<Vec<String>, AppError> {
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT folder_id FROM paper_folder_items
              WHERE paper_id = ? OR paper_id IN (SELECT paper_id FROM paper_versions WHERE primary_id = ?)",
        )
        .map_err(internal)?;
    let rows = statement
        .query_map(params![paper_id, paper_id], |row| row.get::<_, String>(0))
        .map_err(internal)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(internal)?);
    }
    Ok(out)
}

fn version_ids(conn: &Connection, paper_id: &str) -> Result<Vec<String>, AppError> {
    let mut statement = conn
        .prepare("SELECT paper_id FROM paper_versions WHERE primary_id = ?")
        .map_err(internal)?;
    let rows = statement
        .query_map(params![paper_id], |row| row.get::<_, String>(0))
        .map_err(internal)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(internal)?);
    }
    Ok(out)
}

/* ------------------------------------------------------------ annotations */

pub struct CreateAnnotation {
    pub page_no: u32,
    pub rects: Vec<super::model::Rect>,
    pub quote: String,
    pub color: Option<String>,
    pub comment: String,
    pub note_id: Option<String>,
    pub evidence_id: Option<String>,
    pub locator: Option<Value>,
}

fn rect_from_value(value: &Value) -> Option<super::model::Rect> {
    let object = value.as_object()?;
    let number = |key: &str| object.get(key).and_then(Value::as_f64);
    let (x, y, width, height) = (
        number("x")?,
        number("y")?,
        number("width")?,
        number("height")?,
    );
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if width < 0.0 || height < 0.0 {
        return None;
    }
    Some(super::model::Rect {
        x,
        y,
        width,
        height,
    })
}

impl CreateAnnotation {
    /// Validates the `annotation` object from the payload.
    pub fn parse(value: &Value) -> Result<Self, AppError> {
        let Some(object) = value.as_object() else {
            return Err(invalid("annotation must be an object", "annotation"));
        };
        let page_no = object
            .get("pageNo")
            .and_then(Value::as_i64)
            .filter(|page| (1..=u32::MAX as i64).contains(page))
            .ok_or_else(|| {
                AppError::new(ErrorCode::InvalidArgument, "page_no 必须是从 1 开始的整数")
                    .detail("field", "page_no")
            })? as u32;
        let rects_value = object
            .get("rects")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("annotation.rects must be an array", "rects"))?;
        let mut rects = Vec::with_capacity(rects_value.len());
        for entry in rects_value {
            let rect = rect_from_value(entry)
                .ok_or_else(|| invalid("annotation rects need finite x/y/width/height", "rects"))?;
            rects.push(rect);
        }
        let quote = object
            .get("quote")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("annotation.quote must be a string", "quote"))?
            .to_owned();
        let optional_text = |key: &str| -> Result<Option<String>, AppError> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(invalid(format!("annotation.{key} must be a string"), key)),
            }
        };
        Ok(Self {
            page_no,
            rects,
            quote,
            color: optional_text("color")?,
            comment: super::reading::comment(object)?.unwrap_or_default().to_owned(),
            note_id: optional_text("noteId")?,
            evidence_id: optional_text("evidenceId")?,
            locator: object.get("locator").filter(|v| v.is_object()).cloned(),
        })
    }
}

pub(super) fn annotation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let rects: String = row.get(6)?;
    let locator: Option<String> = row.get(9)?;
    let rects: Value = serde_json::from_str(&rects).unwrap_or_else(|_| json!([]));
    let locator: Value = locator
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .filter(|value: &Value| value.is_object())
        .unwrap_or(Value::Null);
    Ok(json!({
        "id": row.get::<_, String>(0)?,
        "paperId": row.get::<_, String>(1)?,
        "projectId": row.get::<_, String>(2)?,
        "noteId": row.get::<_, Option<String>>(3)?,
        "evidenceId": row.get::<_, Option<String>>(4)?,
        "pageNo": row.get::<_, i64>(5)?,
        "rects": rects,
        "quote": row.get::<_, String>(7)?,
        "color": row.get::<_, Option<String>>(8)?,
        "locator": locator,
        "createdAt": row.get::<_, String>(10)?,
        "updatedAt": row.get::<_, String>(11)?,
        "comment": row.get::<_, String>(12)?,
    }))
}

/* -------------------------------------------------------------- notes */

struct NoteRow {
    id: String,
    title: String,
    file_path: String,
    kind: String,
    description: String,
    paper_id: Option<String>,
    meta_json: String,
    file_hash: Option<String>,
    file_mtime: Option<String>,
    file_state: String,
    created_at: String,
    updated_at: String,
    deleted_at: Option<String>,
}

impl NoteRow {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "filePath": self.file_path,
            "kind": self.kind,
            "description": self.description,
            "paperId": self.paper_id,
            "metaJson": serde_json::from_str::<Value>(&self.meta_json).ok().filter(Value::is_object),
            "fileHash": self.file_hash,
            "fileMtime": self.file_mtime,
            "fileState": if self.file_state == "missing" { "missing" } else { "ok" },
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
            "deletedAt": self.deleted_at,
        })
    }
}

fn note_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NoteRow> {
    Ok(NoteRow {
        id: row.get(0)?,
        title: row.get(1)?,
        file_path: row.get(2)?,
        kind: row.get(3)?,
        description: row.get(4)?,
        paper_id: row.get(5)?,
        meta_json: row.get(6)?,
        file_hash: row.get(7)?,
        file_mtime: row.get(8)?,
        file_state: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
        deleted_at: row.get(12)?,
    })
}

pub(super) fn decode_fields(raw: &str) -> Value {
    let value: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!({}));
    let candidate = value
        .get("paper_note")
        .filter(|nested| nested.is_object())
        .unwrap_or(&value);
    let field = |key: &str| {
        candidate
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    json!({
        "summary": field("summary"),
        "problem": field("problem"),
        "method": field("method"),
        "contribution": field("contribution"),
        "limitations": field("limitations"),
        "understanding": field("understanding"),
    })
}

fn read_note_body(root: &Path, relative: &str) -> Result<String, String> {
    let path = workspace_path(root, relative)?;
    std::fs::read_to_string(&path)
        .map_err(|error| format!("note file is missing: {relative} ({error})"))
}

/// Strips the leading YAML frontmatter block; a body may legitimately start
/// with `---`, so only a closed block is removed.
pub fn split_note_file(data: &str) -> &str {
    let Some(rest) = data
        .strip_prefix("---\n")
        .or_else(|| data.strip_prefix("---\r\n"))
    else {
        return data;
    };
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        if line.trim_end_matches(['\r', '\n']).trim_end() == "---" {
            return &rest[offset..];
        }
    }
    data
}
