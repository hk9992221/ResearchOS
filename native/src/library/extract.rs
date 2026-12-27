//! Extract project records, notes, ideas and experiment snapshots, plus global papers.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Map, Value};

use super::chunk::{
    chunk_markdown, chunk_pdf_blocks, hash_text, is_cjk, join_chunk_text, PdfBlock,
};
use super::model::{
    paper_fulltext_doc_id, paper_metadata_doc_id, Chunk, ExtractProblem, ExtractResult, IndexDoc,
    Locator, PARSER_VERSION_MARKDOWN, PARSER_VERSION_PDF,
};
use super::pdf;

/// `papers` row needed by the extractor.
#[derive(Debug, Clone)]
pub struct PaperSource {
    pub id: String,
    pub metadata: String,
    pub file_path: Option<String>,
    pub file_hash: Option<String>,
    pub updated_at: String,
}

fn error_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Resolves a workspace-relative path, refusing anything that escapes the root.
pub fn workspace_path(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative = relative.trim();
    if relative.is_empty() {
        return Err("path is empty".to_owned());
    }
    if relative.starts_with('/') || relative.starts_with('\\') || relative.contains(':') {
        return Err(format!("path {relative:?} is not workspace-relative"));
    }
    let mut path = root.to_path_buf();
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return Err(format!("path {relative:?} escapes the workspace")),
            other => path.push(other),
        }
    }
    let base = root.canonicalize().map_err(error_text)?;
    let resolved = path.canonicalize().map_err(error_text)?;
    if !resolved.starts_with(&base) {
        return Err("path escapes the workspace".into());
    }
    Ok(resolved)
}

fn read_note_body(root: &Path, relative: &str) -> Result<String, String> {
    let path = workspace_path(root, relative)?;
    std::fs::read_to_string(&path)
        .map(|raw| {
            let body = crate::knowledge::markdown::split(&raw).body;
            if crate::knowledge::html::source(body).is_some() {
                crate::knowledge::html::text(body).into_owned()
            } else {
                raw
            }
        })
        .map_err(|error| format!("note file is missing: {relative} ({error})"))
}

/// `detectLang` from query.ts: 20% CJK already defeats word analysis.
pub fn detect_lang(text: &str) -> String {
    let mut cjk = 0u32;
    let mut latin = 0u32;
    for c in text.chars() {
        if is_cjk(c) {
            cjk += 1;
        } else if c.is_alphabetic() {
            latin += 1;
        }
    }
    if cjk == 0 && latin == 0 {
        return String::new();
    }
    if cjk > 0 && latin == 0 {
        return "zh".to_owned();
    }
    if cjk * 4 >= latin {
        "zh".to_owned()
    } else {
        "en".to_owned()
    }
}

/// `markdownDoc`: title + body, chunks from the Markdown body only.
#[allow(clippy::too_many_arguments)]
pub fn markdown_doc(
    doc_id: &str,
    project_id: &str,
    source: &'static str,
    entity_type: &'static str,
    entity_id: &str,
    title: &str,
    body: &str,
    updated_at: &str,
) -> IndexDoc {
    let chunks = chunk_markdown(doc_id, body);
    IndexDoc {
        doc_id: doc_id.to_owned(),
        project_id: project_id.to_owned(),
        source,
        entity_type,
        entity_id: entity_id.to_owned(),
        title: title.to_owned(),
        lang: detect_lang(&format!("{title}\n{body}")),
        updated_at: updated_at.to_owned(),
        content_hash: hash_text(&format!("{title}\u{0}{body}")),
        parser_version: PARSER_VERSION_MARKDOWN,
        chunks,
        no_text: false,
    }
}

/* ------------------------------------------------------------ paper metadata */

fn meta_authors(metadata: &Map<String, Value>) -> String {
    let mut names: Vec<String> = Vec::new();
    if let Some(Value::Array(creators)) = metadata.get("creators") {
        for creator in creators {
            let Value::Object(creator) = creator else {
                continue;
            };
            let text = |key: &str| -> String {
                creator
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            };
            let joined = format!("{} {}", text("lastName"), text("firstName"));
            let name = if joined.trim().is_empty() {
                text("name")
            } else {
                joined.trim().to_owned()
            };
            if !name.is_empty() {
                names.push(name);
            }
        }
    }
    names.join("; ")
}

fn meta_tags(metadata: &Map<String, Value>) -> String {
    let mut tags: Vec<String> = Vec::new();
    if let Some(Value::Array(items)) = metadata.get("tags") {
        for item in items {
            let Value::Object(item) = item else {
                continue;
            };
            let tag = item.get("tag").and_then(Value::as_str).unwrap_or("").trim();
            if !tag.is_empty() {
                tags.push(tag.to_owned());
            }
        }
    }
    tags.join(", ")
}

fn meta_year(date: &str) -> String {
    for field in date.split(|c: char| !c.is_ascii_digit()) {
        if field.len() == 4 {
            if let Ok(year) = field.parse::<i32>() {
                if (1000..=2999).contains(&year) {
                    return field.to_owned();
                }
            }
        }
    }
    String::new()
}

/// Searchable metadata text, one field per line so a hit points at a field.
pub fn meta_text(metadata: &Map<String, Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut add = |label: &str, value: String| {
        if !value.trim().is_empty() {
            parts.push(format!("{label}: {value}"));
        }
    };
    let text = |key: &str| -> String {
        metadata
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    add("Title", text("title"));
    add("Type", text("itemType"));
    add("Authors", meta_authors(metadata));
    add("Year", meta_year(&text("date")));
    add("Venue", text("publicationTitle"));
    add("DOI", text("DOI"));
    add("URL", text("url"));
    add("Abstract", text("abstractNote"));
    add("Tags", meta_tags(metadata));
    add("Language", text("language"));
    parts.join("\n")
}

pub fn paper_metadata_chunks(doc_id: &str, metadata: &Map<String, Value>) -> Vec<Chunk> {
    let mut chunks: Vec<Chunk> = Vec::new();
    for (index, line) in meta_text(metadata).split('\n').enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let ordinal = chunks.len() as u32;
        chunks.push(Chunk {
            chunk_id: super::chunk::chunk_id(doc_id, ordinal),
            doc_id: doc_id.to_owned(),
            ordinal,
            text: line.to_owned(),
            content_hash: hash_text(line),
            locator: Locator {
                block_no: Some(index as u32),
                heading: Some("Metadata".to_owned()),
                ..Locator::default()
            },
        });
    }
    chunks
}

fn metadata_object(raw: &str) -> Result<Map<String, Value>, String> {
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Ok(Map::new()),
        Err(error) => Err(error.to_string()),
    }
}

fn paper_title(metadata: &Map<String, Value>) -> String {
    let title = metadata
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if title.is_empty() {
        "Untitled paper".to_owned()
    } else {
        title.to_owned()
    }
}

/* ------------------------------------------------------------------ sources */

fn field_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().into(),
        Value::Null => String::new(),
        Value::Array(items) => items
            .iter()
            .map(field_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}
fn other_sources(
    conn: &Connection,
    root: &Path,
    p: &str,
    output: &mut ExtractResult,
) -> rusqlite::Result<()> {
    let mut fields =
        conn.prepare("SELECT database_id,id,name FROM db_fields WHERE deleted_at IS NULL")?;
    let mut names =
        std::collections::HashMap::<String, std::collections::HashMap<String, String>>::new();
    let mut rows = fields.query([])?;
    while let Some(row) = rows.next()? {
        names
            .entry(row.get(0)?)
            .or_default()
            .insert(row.get(1)?, row.get(2)?);
    }
    let mut records = conn.prepare(
        "SELECT r.id,r.database_id,r.title,r.data,n.file_path,r.updated_at FROM db_records r
        LEFT JOIN notes n ON n.id=r.note_id AND n.kind='db_record' AND n.deleted_at IS NULL
        WHERE r.deleted_at IS NULL ORDER BY r.id",
    )?;
    let mut rows = records.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let doc_id = format!("db_record:{id}");
        let db: String = row.get(1)?;
        let title: String = row.get(2)?;
        let data: String = row.get(3)?;
        let note: Option<String> = row.get(4)?;
        let date: String = row.get(5)?;
        let values = match serde_json::from_str::<Map<String, Value>>(if data.trim().is_empty() {
            "{}"
        } else {
            &data
        }) {
            Ok(v) => v,
            Err(e) => {
                output.problems.push(ExtractProblem {
                    doc_id,
                    error: e.to_string(),
                });
                continue;
            }
        };
        let mut entries = values
            .into_iter()
            .filter_map(|(k, v)| {
                let value = field_text(&v);
                let name = names
                    .get(&db)
                    .and_then(|fields| fields.get(&k))
                    .cloned()
                    .unwrap_or_default();
                (!value.is_empty()).then_some((name, value, k))
            })
            .collect::<Vec<_>>();
        entries.sort();
        let mut doc = markdown_doc(&doc_id, p, "db_record", "db_record", &id, &title, "", &date);
        for (name, value, field) in entries {
            let ordinal = doc.chunks.len() as u32;
            let name = if name.is_empty() { "field" } else { &name };
            let text = format!("{name}: {value}");
            doc.chunks.push(Chunk {
                chunk_id: super::chunk::chunk_id(&doc_id, ordinal),
                doc_id: doc_id.clone(),
                ordinal,
                content_hash: hash_text(&text),
                text,
                locator: Locator {
                    block_no: Some(ordinal),
                    heading: Some(title.clone()),
                    field_id: Some(field),
                    ..Locator::default()
                },
            });
        }
        if let Some(note) = note {
            let body = match read_note_body(root, &note) {
                Ok(b) => b,
                Err(error) => {
                    output.problems.push(ExtractProblem { doc_id, error });
                    continue;
                }
            };
            for mut chunk in chunk_markdown(&doc_id, &body) {
                chunk.ordinal = doc.chunks.len() as u32;
                chunk.chunk_id = super::chunk::chunk_id(&doc_id, chunk.ordinal);
                chunk.locator.heading.get_or_insert_with(|| title.clone());
                doc.chunks.push(chunk);
            }
        }
        let body = join_chunk_text(&doc.chunks);
        doc.lang = detect_lang(&format!("{title}\n{body}"));
        doc.content_hash = hash_text(&format!("{title}\0{body}"));
        output.docs.push(doc);
    }
    let mut ideas=conn.prepare("SELECT id,title,description,status,rejection_reason,updated_at FROM ideas WHERE deleted_at IS NULL ORDER BY id")?;
    let mut rows = ideas.query([])?;
    while let Some(row) = rows.next()? {
        let (id, title, description, status, reason, at): (
            String,
            String,
            String,
            String,
            String,
            String,
        ) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
        );
        let description = crate::knowledge::html::text(&description);
        let mut body = format!("{title}\n\n{description}");
        if !status.is_empty() {
            body.push_str(&format!("\n\nStatus: {status}"))
        }
        if !reason.is_empty() {
            body.push_str(&format!("\n\nRejection reason: {reason}"))
        }
        output.docs.push(markdown_doc(
            &format!("idea:{id}"),
            p,
            "idea",
            "idea",
            &id,
            &title,
            &body,
            &at,
        ));
    }
    let mut experiments=conn.prepare("SELECT e.id,e.title,max(e.updated_at,s.created_at),s.ai_analysis
        FROM experiments e JOIN snapshots s ON s.id=(SELECT id FROM snapshots WHERE target_type='experiment' AND target_id=e.id
        AND CASE WHEN json_valid(ai_analysis) THEN json_extract(ai_analysis,'$.kind') END=? ORDER BY created_at DESC,id DESC LIMIT 1)
        WHERE e.deleted_at IS NULL ORDER BY e.id")?;
    for (key, source) in [
        ("outline", "experiment_outline"),
        ("results", "experiment_results"),
    ] {
        let mut rows = experiments.query([key])?;
        while let Some(row) = rows.next()? {
            let (id, title, at, data): (String, String, String, String) =
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            let value: Value = serde_json::from_str(&data).unwrap_or_default();
            if let Some(body) = value["content_md"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                output.docs.push(markdown_doc(
                    &format!("experiment:{id}:{key}"),
                    p,
                    source,
                    "experiment",
                    &id,
                    &title,
                    body,
                    &at,
                ))
            }
        }
    }
    Ok(())
}
pub fn project_docs(
    conn: &Connection,
    root: &Path,
    p: &str,
) -> Result<ExtractResult, crate::storage::StorageError> {
    let mut output = note_docs(conn, root, p);
    other_sources(conn, root, p, &mut output).map_err(|error| {
        crate::storage::StorageError::new(crate::storage::StorageCode::Internal, error.to_string())
    })?;
    Ok(output)
}

/// Every Markdown note in the project (`scratchpad` and `paper_note` kinds).
pub fn note_docs(conn: &Connection, root: &Path, project_id: &str) -> ExtractResult {
    let mut result = ExtractResult::default();
    let mut statement = match conn.prepare(
        "SELECT id, title, file_path, kind, updated_at FROM notes
          WHERE deleted_at IS NULL AND kind IN ('scratchpad','paper_note')
          ORDER BY id",
    ) {
        Ok(statement) => statement,
        Err(error) => {
            result.problems.push(ExtractProblem {
                doc_id: "notes".to_owned(),
                error: error_text(error),
            });
            return result;
        }
    };
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    });
    let Ok(rows) = rows else {
        return result;
    };
    for row in rows.flatten() {
        let (note_id, title, file_path, kind, updated_at) = row;
        let doc_id = format!("note:{note_id}");
        match read_note_body(root, &file_path) {
            Ok(body) => {
                let source = if kind == "paper_note" {
                    "paper_note"
                } else {
                    "scratchpad"
                };
                result.docs.push(markdown_doc(
                    &doc_id,
                    project_id,
                    source,
                    "note",
                    &note_id,
                    &title,
                    &body,
                    &updated_at,
                ));
            }
            Err(error) => result.problems.push(ExtractProblem { doc_id, error }),
        }
    }
    result
}

/// The shared library contains metadata only. A body belongs to a project.
pub fn paper_docs(_root: &Path, paper: &PaperSource, _reparse_pdf: bool) -> ExtractResult {
    let mut result = ExtractResult::default();
    let metadata_doc_id = paper_metadata_doc_id(&paper.id);
    let metadata = match metadata_object(&paper.metadata) {
        Ok(metadata) => metadata,
        Err(error) => {
            result.problems.push(ExtractProblem {
                doc_id: metadata_doc_id,
                error: format!("paper {} metadata is not JSON: {error}", paper.id),
            });
            return result;
        }
    };
    let title = paper_title(&metadata);
    let meta = meta_text(&metadata);
    result.docs.push(IndexDoc {
        doc_id: metadata_doc_id.clone(),
        project_id: String::new(),
        source: "paper_metadata",
        entity_type: "paper",
        entity_id: paper.id.clone(),
        title: title.clone(),
        lang: detect_lang(&meta),
        updated_at: paper.updated_at.clone(),
        content_hash: hash_text(&meta),
        parser_version: PARSER_VERSION_MARKDOWN,
        chunks: paper_metadata_chunks(&metadata_doc_id, &metadata),
        no_text: false,
    });

    result
}

/// Collect all current project PDFs before parsing, including supplemental files.
pub fn project_pdfs(
    db: &Connection,
    project_id: &str,
    papers: &std::collections::HashMap<String, PaperSource>,
    reparse: bool,
) -> Result<Vec<(PaperSource, Option<String>)>, crate::contracts::AppError> {
    use crate::contracts::{AppError, ErrorCode};
    let internal = |e: rusqlite::Error| AppError::new(ErrorCode::Internal, e.to_string());
    let mut statement=db.prepare(
        "SELECT p.paper_id,s.paper_id,r.id,r.file_hash,l.metadata
         FROM project_papers p
         LEFT JOIN paper_sources s ON s.paper_id=p.paper_id
         LEFT JOIN paper_attachments a ON a.paper_id=s.paper_id AND a.kind='pdf' AND a.removed_at IS NULL
         LEFT JOIN paper_attachment_revisions r ON r.attachment_id=a.id AND r.id=a.current_revision
         LEFT JOIN paper_library l ON l.project_id=p.project_id AND l.paper_id=p.paper_id
         WHERE p.project_id=?"
    ).map_err(internal)?;
    let mut indexed=db.prepare(
        "SELECT EXISTS(SELECT 1 FROM index_docs WHERE doc_id=? AND project_id=? AND index_status IN ('ok','no_text'))"
    ).map_err(internal)?;
    let mut rows = statement.query([project_id]).map_err(internal)?;
    let mut sources = Vec::new();
    while let Some(row) = rows.next().map_err(internal)? {
        let id = row.get::<_, String>(0).map_err(internal)?;
        let Some(mut paper) = papers.get(&id).cloned() else {
            continue;
        };
        let managed = row.get::<_, Option<String>>(1).map_err(internal)?.is_some();
        let revision = row.get::<_, Option<String>>(2).map_err(internal)?;
        if managed {
            let Some(ref revision) = revision else {
                continue;
            };
            let doc_id = format!("{}:{revision}", paper_fulltext_doc_id(&id));
            if !reparse
                && indexed
                    .query_row(rusqlite::params![doc_id, project_id], |r| {
                        r.get::<_, bool>(0)
                    })
                    .map_err(internal)?
            {
                continue;
            }
            let hash = row.get::<_, String>(3).map_err(internal)?;
            paper.file_path = Some(super::literature::object_path(project_id, &hash, "pdf")?);
            paper.file_hash = Some(hash);
        } else if !super::ids::is_valid_id(&id)
            || paper.file_path.as_deref() != Some(&format!("library/papers/{id}/source.pdf"))
        {
            continue;
        }
        if let Some(metadata) = row.get::<_, Option<String>>(4).map_err(internal)? {
            paper.metadata = metadata;
        }
        sources.push((paper, revision));
    }
    Ok(sources)
}

pub fn project_pdf_doc(
    root: &Path,
    project_id: &str,
    paper: &PaperSource,
    revision: Option<&str>,
) -> ExtractResult {
    let mut result = ExtractResult::default();
    let title = paper_title(&metadata_object(&paper.metadata).unwrap_or_default());
    let mut full_doc_id = paper_fulltext_doc_id(&paper.id);
    if let Some(id) = revision {
        full_doc_id.push(':');
        full_doc_id.push_str(id);
    }
    let Some(relative) = paper
        .file_path
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return result;
    };
    let absolute = match super::resource::WorkspaceFiles::resolve(root, relative)
        .map(|file| file.absolute)
        .map_err(error_text)
    {
        Ok(path) => path,
        Err(error) => {
            result.problems.push(ExtractProblem {
                doc_id: full_doc_id,
                error,
            });
            return result;
        }
    };
    let data = match std::fs::read(&absolute) {
        Ok(data) => data,
        Err(error) => {
            result.problems.push(ExtractProblem {
                doc_id: full_doc_id,
                error: format!("PDF copy is missing ({error})"),
            });
            return result;
        }
    };
    if paper
        .file_hash
        .as_deref()
        .is_some_and(|hash| hash != crate::storage::sha256::hex_digest(&data))
    {
        result.problems.push(ExtractProblem {
            doc_id: full_doc_id,
            error: "PDF content changed".into(),
        });
        return result;
    }
    let parsed = match pdf::parse(&data) {
        Ok(parsed) => parsed,
        Err(error) => {
            result.problems.push(ExtractProblem {
                doc_id: full_doc_id,
                error,
            });
            return result;
        }
    };
    if parsed.blocks.is_empty() {
        result.docs.push(IndexDoc {
            doc_id: full_doc_id.clone(),
            project_id: project_id.to_owned(),
            source: "paper_fulltext",
            entity_type: "paper",
            entity_id: paper.id.clone(),
            title: title.clone(),
            lang: String::new(),
            updated_at: paper.updated_at.clone(),
            content_hash: hash_text(&format!(
                "no_text\u{0}{}\u{0}{title}",
                paper.file_hash.clone().unwrap_or_default()
            )),
            parser_version: PARSER_VERSION_PDF,
            chunks: Vec::new(),
            no_text: true,
        });
        return result;
    }
    let blocks: Vec<PdfBlock> = parsed.blocks;
    let mut chunks = chunk_pdf_blocks(&full_doc_id, &blocks);
    for chunk in &mut chunks {
        chunk.locator.revision_id = revision.map(str::to_owned);
    }
    let text = join_chunk_text(&chunks);
    result.docs.push(IndexDoc {
        doc_id: full_doc_id,
        project_id: project_id.to_owned(),
        source: "paper_fulltext",
        entity_type: "paper",
        entity_id: paper.id.clone(),
        title: title.clone(),
        lang: detect_lang(&text),
        updated_at: paper.updated_at.clone(),
        content_hash: hash_text(&format!(
            "{}\u{0}{title}\u{0}{text}",
            paper.file_hash.clone().unwrap_or_default()
        )),
        parser_version: PARSER_VERSION_PDF,
        chunks,
        no_text: false,
    });
    result
}

/// Loads every paper row the global index covers.
pub fn paper_sources(conn: &Connection) -> Result<Vec<PaperSource>, crate::storage::StorageError> {
    use crate::storage::{StorageCode, StorageError};
    let storage =
        |error: rusqlite::Error| StorageError::new(StorageCode::Internal, error.to_string());
    let mut statement = conn
        .prepare("SELECT id, metadata, file_path, file_hash, updated_at FROM papers ORDER BY id")
        .map_err(storage)?;
    let rows = statement
        .query_map([], |row| {
            Ok(PaperSource {
                id: row.get(0)?,
                metadata: row.get(1)?,
                file_path: row.get(2)?,
                file_hash: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })
        .map_err(storage)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage)
}
