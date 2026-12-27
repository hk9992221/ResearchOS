//! `notes.*`: listing, reading, body reads, optimistic body saves and the
//! ten-deep version history.
//!
//! The Markdown file is the body authority and the `notes` row is the typed
//! metadata authority, exactly like the Electron `NoteFileService`. A save is
//! one transaction with one atomic file replacement; if the database half
//! fails, the previous bytes are put back so the two sides never disagree.

use std::fs;
use std::path::Path;

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::contracts::error::{AppError, ErrorCode};
use crate::storage::clock::{format_timestamp, now_ms};
use crate::storage::{DbHandle, StorageCode, StorageError};

use super::domain::{field_error, sql_error, with_db, Args, Domain, ProjectMeta};
use super::markdown;
use super::write;

/// The body limit shared with the Electron create/save paths.
pub(crate) const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
pub(super) const NOTE_KINDS: &[&str] = &["scratchpad", "paper_note", "db_record", "overview"];

/// The MCP list has no body field. Probe only the beginning of each file for
/// its format, then read more only for an HTML preview, outside the DB lock.
fn preview(domain: &Domain, pid: &str, item: &mut Value, with_text: bool) -> Option<()> {
    use std::io::Read;
    let path = write::note_path(domain.root(), pid, item["filePath"].as_str()?).ok()?;
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref().take(8192).read_to_end(&mut bytes).ok()?;
    let initial = String::from_utf8_lossy(&bytes);
    let split = markdown::split(&initial);
    if super::html::source(split.body).is_none()
        && (bytes.len() < 8192
            || !initial.starts_with("---")
            || (split.meta.is_some() && split.body.len() >= 32))
    {
        return None;
    }
    if with_text || super::html::source(split.body).is_none() {
        file.take(MAX_BODY_BYTES as u64)
            .read_to_end(&mut bytes)
            .ok()?;
    }
    let raw = String::from_utf8_lossy(&bytes);
    let body = markdown::split(&raw).body;
    super::html::source(body)?;
    item["contentFormat"] = json!("html");
    if with_text {
        item["preview"] = json!(super::html::preview(body));
    }
    Some(())
}

/* -------------------------------------------------------------------- list */

pub fn list(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let project_id = args.required_str("projectId")?;
    let project = domain.project(&project_id)?;
    let kind = match args.opt_str("kind")? {
        None => None,
        Some(kind) if kind.is_empty() => None,
        Some(kind) if NOTE_KINDS.contains(&kind.as_str()) => Some(kind),
        Some(kind) => return Err(field_error("kind", &format!("invalid note kind {kind:?}"))),
    };
    let query = args.opt_str("q")?.unwrap_or_default().trim().to_owned();
    let tags = args.opt_strings("tags")?;
    let limit = match args.opt_i64("limit")? {
        None | Some(0) => 100i64,
        Some(value) if value > 0 => value.min(500),
        Some(_) => 100,
    };
    let offset = args.opt_i64("offset")?.unwrap_or(0).max(0);
    let include_deleted = args.opt_bool("includeDeleted")?.unwrap_or(false);

    let handle = domain.project_handle(&project.id)?;
    let mut page = with_db(&handle, |conn| {
        let mut where_parts: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(kind) = &kind {
            where_parts.push("kind = ?".to_owned());
            values.push(kind.clone().into());
        }
        if !query.is_empty() {
            where_parts.push("instr(lower(title), lower(?)) > 0".to_owned());
            values.push(query.clone().into());
        }
        if !include_deleted {
            where_parts.push("deleted_at IS NULL".to_owned());
        }
        if let Some(filter) = args.get("lecture") {
            let filter = Args::object(filter, "lecture")?;
            let source = "CASE WHEN json_valid(meta_json) THEN meta_json ELSE '{}' END";
            where_parts.push(format!("json_type({source},'$.lecture')='object'"));
            if let Some(course) = filter.opt_str("course")?.filter(|v| !v.trim().is_empty()) {
                where_parts.push(format!(
                    "instr(lower(json_extract({source},'$.lecture.course')),lower(?))>0"
                ));
                values.push(course.trim().to_string().into());
            }
            if let Some(date) = filter.opt_str("date")? {
                if !super::support::valid_date(&date) {
                    return Err(super::support::invalid("date"));
                }
                where_parts.push(format!("json_extract({source},'$.lecture.date')=?"));
                values.push(date.into());
            }
            if let Some(reviewed) = filter.opt_bool("reviewed")? {
                where_parts.push(format!("json_extract({source},'$.lecture.reviewed')=?"));
                values.push(i64::from(reviewed).into());
            }
        }
        let tag_values: Vec<&String> = tags.iter().filter(|tag| !tag.is_empty()).collect();
        if !tag_values.is_empty() {
            let mut clauses = Vec::with_capacity(tag_values.len());
            for tag in &tag_values {
                clauses.push(
                    "EXISTS (SELECT 1 FROM entity_tags et JOIN tags t ON t.id = et.tag_id \
                     WHERE et.entity_type = 'note' AND et.entity_id = notes.id AND t.deleted_at IS NULL \
                     AND (et.tag_id = ? OR lower(t.name) = lower(?)))"
                        .to_owned(),
                );
                values.push((*tag).clone().into());
                values.push((*tag).clone().into());
            }
            where_parts.push(format!("({})", clauses.join(" OR ")));
        }
        let clause = if where_parts.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", where_parts.join(" AND "))
        };
        let total: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM notes{clause}"),
                params_from_iter(values.iter()),
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let mut page_values = values.clone();
        page_values.push(limit.into());
        page_values.push(offset.into());
        let mut statement = conn
            .prepare(&format!(
                "SELECT id, title, description, file_path, kind, created_at, updated_at,
                        deleted_at, file_hash, file_mtime, file_state, paper_id, meta_json
                   FROM notes{clause} ORDER BY updated_at DESC, id DESC LIMIT ? OFFSET ?"
            ))
            .map_err(sql_error)?;
        let rows = statement
            .query_map(params_from_iter(page_values.iter()), read_note_row)
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;

        let mut tag_statement = conn
            .prepare(
                "SELECT t.name FROM entity_tags et JOIN tags t ON t.id = et.tag_id
                  WHERE et.entity_type = 'note' AND et.entity_id = ? AND t.deleted_at IS NULL ORDER BY t.name",
            )
            .map_err(sql_error)?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let names = tag_statement
                .query_map([&row.id], |tag| tag.get::<_, String>(0))
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?;
            items.push(row.to_json(&names));
        }
        Ok(json!({ "items": items, "total": total, "limit": limit, "offset": offset }))
    })?;
    if domain.actor == "mcp" {
        for item in page["items"].as_array_mut().into_iter().flatten() {
            preview(
                domain,
                &project.id,
                item,
                args.get("view").and_then(Value::as_str) == Some("summary"),
            );
        }
    }
    Ok(page)
}

/* --------------------------------------------------------------------- get */

pub fn get(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let (project, note) = load(domain, args)?;
    let handle = domain.project_handle(&project.id)?;
    let names = tags_of(&handle, &note.id)?;
    let mut data = note.to_json(&names);
    if domain.actor == "mcp" && args.get("includeBody") == Some(&Value::Bool(false)) {
        preview(domain, &project.id, &mut data, false);
    }
    Ok(data)
}

/* ---------------------------------------------------------------- body.get */

pub fn body(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let (project, note) = load_live(domain, args)?;
    let handle = domain.project_handle(&project.id)?;
    let path = write::note_path(domain.root(), &project.id, &note.file_path)?;
    match write::read_bytes(&path)? {
        None => {
            if !project.archived && note.file_state != "missing" {
                with_db(&handle, |conn| {
                    conn.execute(
                        "UPDATE notes SET file_state = 'missing' WHERE id = ? AND file_state <> 'missing'",
                        [&note.id],
                    )
                    .map_err(sql_error)?;
                    Ok(())
                })?;
            }
            Ok(json!({
                "noteId": note.id,
                "markdown": "",
                "hash": "",
                "state": "missing",
            }))
        }
        Some(bytes) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let split = markdown::split(&text);
            Ok(json!({
                "noteId": note.id,
                "markdown": split.body,
                "hash": write::hash_of(&bytes),
                "state": "ok",
            }))
        }
    }
}

/* -------------------------------------------------------------- saveBody */

enum Fail {
    App(AppError),
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for Fail {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

impl From<AppError> for Fail {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

pub fn save_body(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let project_id = args.required_str("projectId")?;
    let note_id = args.required_str("noteId")?;
    let markdown = match args.get("markdown") {
        Some(Value::String(text)) => text.clone(),
        None | Some(Value::Null) => return Err(field_error("markdown", "markdown is required")),
        Some(_) => return Err(field_error("markdown", "markdown must be a string")),
    };
    let base_hash = match args.get("baseHash") {
        Some(Value::String(text)) => text.clone(),
        None | Some(Value::Null) => return Err(field_error("baseHash", "baseHash is required")),
        Some(_) => return Err(field_error("baseHash", "baseHash must be a string")),
    };
    if markdown.len() > MAX_BODY_BYTES {
        return Err(AppError::new(
            ErrorCode::LimitExceeded,
            "note body exceeds the 5 MiB limit",
        )
        .detail("limitBytes", MAX_BODY_BYTES));
    }

    let project = domain.require_writable(&project_id)?;
    let handle = domain.project_handle(&project.id)?;
    let note = with_db(&handle, |conn| load_note(conn, &note_id))?
        .ok_or_else(|| note_not_found(&note_id))?;
    if note.deleted_at.is_some() {
        return Err(AppError::new(
            ErrorCode::EntityDeleted,
            format!("note {note_id} is deleted"),
        ));
    }

    let path = write::note_path(domain.root(), &project.id, &note.file_path)?;
    let previous = write::read_bytes(&path)?;
    if previous.is_none() && markdown.is_empty() && base_hash.is_empty() {
        return Err(AppError::new(
            ErrorCode::NoteFileMissing,
            "cannot save an empty draft over a missing body",
        ));
    }
    let disk_text = previous
        .as_deref()
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_default();
    let disk_hash = previous.as_deref().map(write::hash_of).unwrap_or_default();
    let disk = markdown::split(&disk_text);
    if super::html::unsupported(disk.body) {
        return Err(AppError::new(
            ErrorCode::Conflict,
            "Unknown HTML version is read-only",
        ));
    }
    let tags = tags_of(&handle, &note_id)?;
    let meta = markdown::merge_meta(
        markdown::meta_from_row(
            &note.id,
            &note.kind,
            &note.title,
            &note.description,
            &tags,
            &note.created_at,
            &note.updated_at,
        ),
        disk.meta.clone(),
    );
    let submitted = markdown::join(&meta, &markdown);
    let submitted_bytes = submitted.into_bytes();
    let submitted_hash = write::hash_of(&submitted_bytes);

    if disk_hash != base_hash && submitted_hash != disk_hash {
        return Err(
            AppError::new(ErrorCode::Conflict, "note body changed on disk")
                .detail("expectedHash", base_hash.clone())
                .detail("diskHash", disk_hash.clone())
                .detail("currentHash", disk_hash.clone())
                // Legacy key spellings, kept byte-compatible for old renderers.
                .detail("expected_hash", base_hash)
                .detail("disk_hash", disk_hash),
        );
    }

    let version = match write::current_stat(&path)? {
        Some(stat) if disk.body != markdown => Some((disk.body.to_owned(), stat.mtime)),
        _ => None,
    };

    let mut failure: Option<AppError> = None;
    let mut restored: Option<AppError> = None;
    let outcome = handle.with(|conn| {
        match write_and_record(
            conn,
            domain.actor,
            &note,
            &path,
            previous.as_deref(),
            &submitted_bytes,
            version,
            &mut failure,
            &mut restored,
        ) {
            Ok(outcome) => Ok(outcome),
            Err(Fail::App(error)) => {
                failure = Some(error);
                Err(StorageError::new(
                    StorageCode::Internal,
                    "note save aborted",
                ))
            }
            Err(Fail::Sql(error)) => Err(StorageError::new(
                StorageCode::Internal,
                format!("sqlite: {error}"),
            )),
        }
    });
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(storage) => {
            if let Some(error) = restored {
                return Err(error.detail("restoreFailed", true));
            }
            return Err(failure.unwrap_or_else(|| crate::storage::session::to_app_error(&storage)));
        }
    };

    let mut payload = serde_json::Map::new();
    payload.insert("projectId".into(), json!(project.id));
    payload.insert("entityType".into(), json!("note"));
    payload.insert("entityId".into(), json!(note.id));
    payload.insert("op".into(), json!("updated"));
    domain.emit("entity.changed", payload)?;

    Ok(json!({
        "noteId": note.id,
        "fileHash": outcome.hash,
        "fileMtime": outcome.mtime,
        "savedAt": outcome.saved_at,
    }))
}

struct SaveOutcome {
    hash: String,
    mtime: String,
    saved_at: String,
}

#[allow(clippy::too_many_arguments)]
fn write_and_record(
    conn: &Connection,
    actor: &str,
    note: &NoteRow,
    path: &Path,
    previous: Option<&[u8]>,
    submitted: &[u8],
    version: Option<(String, String)>,
    failure: &mut Option<AppError>,
    restored: &mut Option<AppError>,
) -> Result<SaveOutcome, Fail> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let latest = load_note(&tx, &note.id)?.ok_or_else(|| note_not_found(&note.id))?;
    if latest.deleted_at.is_some() {
        return Err(AppError::new(ErrorCode::EntityDeleted, "note is deleted").into());
    }
    let current = write::read_bytes(path)?;
    if latest.updated_at != note.updated_at || current.as_deref() != previous {
        let hash = current.as_deref().map(write::hash_of).unwrap_or_default();
        return Err(
            AppError::new(ErrorCode::Conflict, "note changed during save")
                .detail("currentHash", hash.clone())
                .detail("diskHash", hash)
                .into(),
        );
    }
    if let Some((body, saved_at)) = version {
        tx.execute(
            "INSERT INTO note_versions(note_id, markdown, saved_at) VALUES (?, ?, ?)",
            params![note.id, body, saved_at],
        )?;
        tx.execute(
            "DELETE FROM note_versions WHERE note_id = ? AND id IN
              (SELECT id FROM note_versions WHERE note_id = ? ORDER BY id DESC LIMIT -1 OFFSET 10)",
            params![note.id, note.id],
        )?;
    }

    let stat = match write::write_atomic(path, submitted) {
        Ok(stat) => stat,
        Err(error) => {
            // Nothing on disk changed yet; roll the transaction back.
            *failure = Some(error);
            return Err(Fail::Sql(rusqlite::Error::ExecuteReturnedResults));
        }
    };

    // The row's `updated_at` is the save moment, not the file's mtime: an
    // atomic replace may land in the same millisecond as the old stat.
    let saved_at = format_timestamp(now_ms());
    let written = tx.execute(
        "UPDATE notes SET file_hash = ?, file_mtime = ?, file_state = 'ok', updated_at = ?
          WHERE id = ?",
        params![stat.hash, stat.mtime, saved_at, note.id],
    );
    match written {
        Ok(changed) if changed > 0 => {}
        Ok(_) => {
            restore(path, previous, restored);
            *failure = Some(note_not_found(&note.id));
            return Err(Fail::Sql(rusqlite::Error::ExecuteReturnedResults));
        }
        Err(error) => {
            restore(path, previous, restored);
            return Err(Fail::Sql(error));
        }
    }

    if let Err(error) = super::support::activity(
        &tx,
        "note.updated",
        "note",
        &note.id,
        "更新笔记",
        json!({}),
        (actor, &saved_at),
    ) {
        restore(path, previous, restored);
        return Err(Fail::App(error));
    }

    if let Err(error) = tx.commit() {
        restore(path, previous, restored);
        return Err(Fail::Sql(error));
    }
    Ok(SaveOutcome {
        hash: stat.hash,
        mtime: stat.mtime,
        saved_at,
    })
}

/// Puts the previous bytes back after a failed save; a note that had no file
/// gets its freshly created file removed again.
fn restore(path: &Path, previous: Option<&[u8]>, failure: &mut Option<AppError>) {
    let result = match previous {
        Some(bytes) => write::write_atomic(path, bytes).map(|_| ()),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(AppError::new(
                ErrorCode::Internal,
                format!("restore failed: {error}"),
            )),
        },
    };
    if let Err(error) = result {
        *failure = Some(error);
    }
}

/* ------------------------------------------------------------- history.list */

pub fn history_list(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let (project, note) = load_live(domain, args)?;
    let handle = domain.project_handle(&project.id)?;
    with_db(&handle, |conn| {
        let mut statement = conn
            .prepare(
                "SELECT id, saved_at AS savedAt, CASE WHEN markdown GLOB '<!-- researchos:html:v*' THEN markdown ELSE substr(markdown,1,100) END AS preview
                   FROM note_versions WHERE note_id = ? ORDER BY id DESC LIMIT 10",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([&note.id], |row| {
                Ok(json!({
                    "id": row.get::<_, i64>(0)?,
                    "savedAt": row.get::<_, String>(1)?,
                    "preview": super::html::text(&row.get::<_, String>(2)?).chars().take(100).collect::<String>(),
                }))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        Ok(Value::Array(rows))
    })
}

/* -------------------------------------------------------------- history.get */

pub fn history_get(domain: &Domain, args: &Args) -> Result<Value, AppError> {
    let (project, note) = load_live(domain, args)?;
    let version_id = args
        .opt_i64("versionId")?
        .ok_or_else(|| field_error("versionId", "versionId is required"))?;
    let handle = domain.project_handle(&project.id)?;
    let markdown = with_db(&handle, |conn| {
        conn.query_row(
            "SELECT markdown FROM note_versions WHERE note_id = ? AND id = ?",
            params![note.id, version_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)
    })?;
    match markdown {
        Some(markdown) => Ok(json!({ "markdown": markdown })),
        None => Err(AppError::new(ErrorCode::NotFound, "note version not found")),
    }
}

/* ------------------------------------------------------------------ rows */

#[derive(Clone, Debug)]
pub struct NoteRow {
    pub id: String,
    pub title: String,
    pub description: String,
    pub file_path: String,
    pub kind: String,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
    pub file_hash: Option<String>,
    pub file_mtime: Option<String>,
    pub file_state: String,
    pub paper_id: Option<String>,
    pub meta_json: String,
}

impl NoteRow {
    pub(super) fn to_json(&self, tags: &[String]) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "filePath": self.file_path,
            "kind": self.kind,
            "description": self.description,
            "paperId": self.paper_id,
            "metaJson": parse_meta_json(&self.meta_json),
            "tags": tags,
            "fileHash": self.file_hash,
            "fileMtime": self.file_mtime,
            "fileState": self.file_state,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
            "deletedAt": self.deleted_at,
        })
    }
}

/// `noteToDto` semantics: an empty column is `null`, anything unparsable is
/// an empty object (never `null`, never an error).
fn parse_meta_json(raw: &str) -> Value {
    if raw.is_empty() {
        return Value::Null;
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    }
}

fn read_note_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NoteRow> {
    Ok(NoteRow {
        id: row.get(0)?,
        title: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        description: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        file_path: row.get(3)?,
        kind: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
        deleted_at: row.get(7)?,
        file_hash: row.get(8)?,
        file_mtime: row.get(9)?,
        file_state: row
            .get::<_, Option<String>>(10)?
            .unwrap_or_else(|| "ok".to_owned()),
        paper_id: row.get(11)?,
        meta_json: row.get::<_, Option<String>>(12)?.unwrap_or_default(),
    })
}

pub(super) fn load_note(conn: &Connection, note_id: &str) -> Result<Option<NoteRow>, AppError> {
    conn.query_row(
        "SELECT id, title, description, file_path, kind, created_at, updated_at,
                deleted_at, file_hash, file_mtime, file_state, paper_id, meta_json
           FROM notes WHERE id = ?",
        [note_id],
        read_note_row,
    )
    .optional()
    .map_err(sql_error)
}

/// Resolves `projectId` + `noteId` and returns both rows.
fn load(domain: &Domain, args: &Args) -> Result<(ProjectMeta, NoteRow), AppError> {
    let project_id = args.required_str("projectId")?;
    let note_id = args.required_str("noteId")?;
    if !crate::storage::workspace::is_valid_id(&note_id) {
        return Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("invalid entity id {note_id:?}"),
        )
        .detail("field", "noteId"));
    }
    let project = domain.project(&project_id)?;
    let handle = domain.project_handle(&project.id)?;
    let note = with_db(&handle, |conn| load_note(conn, &note_id))?
        .ok_or_else(|| note_not_found(&note_id))?;
    Ok((project, note))
}

/// `requireNoteRow`: a soft-deleted note is `ENTITY_DELETED`, not `NOT_FOUND`.
pub(super) fn load_live(domain: &Domain, args: &Args) -> Result<(ProjectMeta, NoteRow), AppError> {
    let (project, note) = load(domain, args)?;
    if note.deleted_at.is_some() {
        return Err(AppError::new(
            ErrorCode::EntityDeleted,
            format!("note {} is deleted", note.id),
        )
        .detail("entityType", "note")
        .detail("entityId", note.id));
    }
    Ok((project, note))
}

fn note_not_found(note_id: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, format!("note {note_id} not found"))
}

fn tags_of(handle: &DbHandle, note_id: &str) -> Result<Vec<String>, AppError> {
    with_db(handle, |conn| {
        let mut statement = conn
            .prepare(
                "SELECT t.name FROM entity_tags et JOIN tags t ON t.id = et.tag_id
                  WHERE et.entity_type = 'note' AND et.entity_id = ? AND t.deleted_at IS NULL ORDER BY t.name",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([note_id], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        Ok(rows)
    })
}
