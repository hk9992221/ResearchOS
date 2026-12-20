//! Index persistence: document/chunk writes, the trigram keyword index, status
//! queries and the job rows `search.index.*` exposes.
//!
//! Table names mirror the shipped schema (`index_*` in the project database,
//! `paper_*` in the global one), so an Electron workspace stays readable and
//! `docs/chunks` counts mean the same thing in both builds.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::contracts::error::AppError;
use crate::storage::{session::to_app_error, DbHandle, StorageCode, StorageError};

use super::chunk::fts_tokens;
use super::model::{ChunkHit, DocMeta, EntityType, IndexDoc, SCHEMA_VERSION};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Partition {
    Project,
    Global,
}

impl Partition {
    pub fn docs_table(self) -> &'static str {
        match self {
            Partition::Project => "index_docs",
            Partition::Global => "paper_index_docs",
        }
    }

    pub fn chunks_table(self) -> &'static str {
        match self {
            Partition::Project => "index_chunks",
            Partition::Global => "paper_chunks",
        }
    }

    pub fn fts_table(self) -> &'static str {
        match self {
            Partition::Project => "index_chunks_fts",
            Partition::Global => "paper_fts",
        }
    }

    pub fn jobs_table(self) -> &'static str {
        match self {
            Partition::Project => "index_jobs",
            Partition::Global => "paper_index_jobs",
        }
    }

    pub fn dirty_table(self) -> &'static str {
        match self {
            Partition::Project => "index_dirty",
            Partition::Global => "paper_index_dirty",
        }
    }

    pub fn parse_state_table(self) -> &'static str {
        match self {
            Partition::Project => "paper_parse_state",
            Partition::Global => "paper_parse_state",
        }
    }

    /// Hide superseded revisions, unlinked papers and all global body snippets.
    pub fn visible_docs(self) -> &'static str {
        match self {
            Self::Global=>" AND d.source<>'paper_fulltext'",
            Self::Project=>" AND (d.entity_type<>'paper' OR EXISTS (
                SELECT 1 FROM project_papers p
                LEFT JOIN paper_sources s ON s.paper_id=p.paper_id
                LEFT JOIN paper_attachments a ON a.paper_id=s.paper_id
                    AND a.kind IN ('pdf','document','translation') AND a.removed_at IS NULL
                LEFT JOIN paper_attachment_revisions r ON r.attachment_id=a.id AND r.id=a.current_revision
                WHERE p.project_id=d.project_id AND p.paper_id=d.entity_id AND
                  ((s.paper_id IS NULL AND d.doc_id='paper:'||p.paper_id||':fulltext') OR
                      d.doc_id='paper:'||p.paper_id||':fulltext:'||r.id)))"
        }
    }

    pub fn has_project(self) -> bool {
        self == Partition::Project
    }

    pub fn scope_kind(self) -> &'static str {
        match self {
            Partition::Project => "project",
            Partition::Global => "global",
        }
    }
}

fn storage_error(error: rusqlite::Error) -> StorageError {
    StorageError::new(StorageCode::Internal, error.to_string())
}

/// Method form of [`with_app`] so handlers read like A1's own `DbHandle::with`.
pub trait WithApp {
    fn with_app<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, AppError>,
    ) -> Result<T, AppError>;
}

impl WithApp for DbHandle {
    fn with_app<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        with_app(self, f)
    }
}

/// Runs `f` with A1's connection and keeps the caller's `AppError` codes
/// intact: the inner result travels inside the storage envelope unchanged
/// instead of being flattened into a generic storage failure.
pub fn with_app<T>(
    handle: &DbHandle,
    f: impl FnOnce(&Connection) -> Result<T, AppError>,
) -> Result<T, AppError> {
    handle
        .with(|conn| Ok::<_, StorageError>(f(conn)))
        .map_err(|error| to_app_error(&error))?
}

/// Writes one document, replacing its chunks and FTS rows atomically.
pub fn apply_doc(
    conn: &Connection,
    partition: Partition,
    doc: &IndexDoc,
    status: &str,
    now: &str,
) -> Result<(), StorageError> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|error| storage_error(error))?;
    let docs = partition.docs_table();
    let chunks = partition.chunks_table();
    let fts = partition.fts_table();
    if partition.has_project() {
        tx.execute(
            &format!(
                "INSERT INTO {docs}
                   (doc_id, project_id, source, entity_type, entity_id, title, content_hash, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(doc_id) DO UPDATE SET
                   project_id = excluded.project_id, source = excluded.source,
                   entity_type = excluded.entity_type, entity_id = excluded.entity_id,
                   title = excluded.title, content_hash = excluded.content_hash,
                   updated_at = excluded.updated_at"
            ),
            params![
                doc.doc_id,
                doc.project_id,
                doc.source,
                doc.entity_type,
                doc.entity_id,
                doc.title,
                doc.content_hash,
                doc.updated_at
            ],
        )
        .map_err(|error| storage_error(error))?;
    } else {
        tx.execute(
            &format!(
                "INSERT INTO {docs}
                   (doc_id, source, entity_type, entity_id, title, content_hash, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(doc_id) DO UPDATE SET
                   source = excluded.source, entity_type = excluded.entity_type,
                   entity_id = excluded.entity_id, title = excluded.title,
                   content_hash = excluded.content_hash, updated_at = excluded.updated_at"
            ),
            params![
                doc.doc_id,
                doc.source,
                doc.entity_type,
                doc.entity_id,
                doc.title,
                doc.content_hash,
                doc.updated_at
            ],
        )
        .map_err(|error| storage_error(error))?;
    }
    tx.execute(
        &format!(
            "DELETE FROM {fts} WHERE chunk_id IN (SELECT chunk_id FROM {chunks} WHERE doc_id = ?)"
        ),
        params![doc.doc_id],
    )
    .map_err(|error| storage_error(error))?;
    tx.execute(
        &format!(
            "DELETE FROM {} WHERE doc_id=?",
            super::semantic::table(partition)
        ),
        params![doc.doc_id],
    )
    .map_err(storage_error)?;
    tx.execute(
        &format!("DELETE FROM {chunks} WHERE doc_id = ?"),
        params![doc.doc_id],
    )
    .map_err(|error| storage_error(error))?;
    {
        let mut insert_chunk = tx
            .prepare(&format!(
                "INSERT INTO {chunks} (chunk_id, doc_id, ordinal, text, locator_json, content_hash)
                 VALUES (?, ?, ?, ?, ?, ?)"
            ))
            .map_err(|error| storage_error(error))?;
        let mut chunk_rowid = tx
            .prepare(&format!("SELECT rowid FROM {chunks} WHERE chunk_id = ?"))
            .map_err(|error| storage_error(error))?;
        let mut insert_fts = tx
            .prepare(&format!(
                "INSERT INTO {fts} (rowid, chunk_id, body) VALUES (?, ?, ?)"
            ))
            .map_err(|error| storage_error(error))?;
        for chunk in &doc.chunks {
            insert_chunk
                .execute(params![
                    chunk.chunk_id,
                    chunk.doc_id,
                    chunk.ordinal,
                    chunk.text,
                    chunk.locator.json(),
                    chunk.content_hash
                ])
                .map_err(|error| storage_error(error))?;
            let rowid: i64 = chunk_rowid
                .query_row(params![chunk.chunk_id], |row| row.get(0))
                .map_err(|error| storage_error(error))?;
            insert_fts
                .execute(params![rowid, chunk.chunk_id, chunk.text])
                .map_err(|error| storage_error(error))?;
        }
    }
    tx.execute(
        &format!(
            "UPDATE {docs} SET lang = ?, index_status = ?, parser_version = ?,
               embedding_model_id = '', embedding_dim = 0, indexed_at = ?, error = NULL,
               updated_at = ?
             WHERE doc_id = ?"
        ),
        params![
            doc.lang,
            status,
            doc.parser_version,
            now,
            doc.updated_at,
            doc.doc_id
        ],
    )
    .map_err(|error| storage_error(error))?;
    tx.commit().map_err(|error| storage_error(error))
}

/// Marks a document failed (or stale) with its error text.
pub fn mark_doc_error(
    conn: &Connection,
    partition: Partition,
    doc_id: &str,
    status: &str,
    error: &str,
) -> Result<(), StorageError> {
    conn.execute(
        &format!(
            "UPDATE {} SET index_status = ?, error = ? WHERE doc_id = ?",
            partition.docs_table()
        ),
        params![status, error, doc_id],
    )
    .map(|_| ())
    .map_err(|error| storage_error(error))
}

/// Deletes a document and its chunks (used when an entity vanished).
pub fn delete_doc(
    conn: &Connection,
    partition: Partition,
    doc_id: &str,
) -> Result<(), StorageError> {
    let chunks = partition.chunks_table();
    let fts = partition.fts_table();
    conn.execute(
        &format!(
            "DELETE FROM {fts} WHERE chunk_id IN (SELECT chunk_id FROM {chunks} WHERE doc_id = ?)"
        ),
        params![doc_id],
    )
    .map_err(|error| storage_error(error))?;
    conn.execute(
        &format!(
            "DELETE FROM {} WHERE doc_id=?",
            super::semantic::table(partition)
        ),
        [doc_id],
    )
    .map_err(storage_error)?;
    conn.execute(
        &format!("DELETE FROM {chunks} WHERE doc_id = ?"),
        params![doc_id],
    )
    .map_err(|error| storage_error(error))?;
    conn.execute(
        &format!("DELETE FROM {} WHERE doc_id = ?", partition.docs_table()),
        params![doc_id],
    )
    .map_err(|error| storage_error(error))?;
    Ok(())
}

/// Doc ids still present for the given sources, so a rebuild can tombstone the
/// ones whose entity disappeared.
pub fn stale_doc_ids(
    conn: &Connection,
    partition: Partition,
    sources: &[String],
) -> Result<Vec<String>, StorageError> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    // An incremental pass skips unchanged PDFs. Keep their live revisions.
    let keep = if partition.has_project() {
        format!(
            " AND NOT (d.source='paper_fulltext'{})",
            partition.visible_docs()
        )
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT d.doc_id FROM {} d WHERE d.source IN ({}) AND d.index_status <> 'deleted'{keep}",
        partition.docs_table(),
        placeholders(sources.len())
    );
    let mut statement = conn.prepare(&sql).map_err(|error| storage_error(error))?;
    let args: Vec<&dyn rusqlite::ToSql> = sources
        .iter()
        .map(|source| source as &dyn rusqlite::ToSql)
        .collect();
    let rows = statement
        .query_map(args.as_slice(), |row| row.get::<_, String>(0))
        .map_err(|error| storage_error(error))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|error| storage_error(error))?);
    }
    Ok(out)
}

/* --------------------------------------------------------------- recall */

fn placeholders(count: usize) -> String {
    std::iter::repeat("?")
        .take(count)
        .collect::<Vec<_>>()
        .join(",")
}

/// Trigram FTS recall with the LIKE fallback for short (two-rune CJK) terms.
pub fn query_chunks(
    conn: &Connection,
    partition: Partition,
    project_id: &str,
    text: &str,
    top_k: usize,
    doc_ids: Option<&[String]>,
) -> Result<Vec<ChunkHit>, StorageError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let limit = if top_k == 0 { 50 } else { top_k };
    let tokens = fts_tokens(trimmed);
    if tokens.is_empty() {
        return query_like(conn, partition, project_id, trimmed, limit, doc_ids);
    }
    let fts = partition.fts_table();
    let chunks = partition.chunks_table();
    let docs = partition.docs_table();
    let project_select = if partition.has_project() {
        "d.project_id"
    } else {
        "''"
    };
    let mut sql = format!(
        "SELECT c.chunk_id, c.doc_id, {project_select} AS project_id, c.text, c.locator_json,
                -bm25({fts}) AS score
           FROM {fts} f
           JOIN {chunks} c ON c.rowid = f.rowid
           JOIN {docs} d ON d.doc_id = c.doc_id
          WHERE {fts} MATCH ?"
    );
    let match_expression = tokens
        .iter()
        .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut args: Vec<Value> = vec![Value::String(match_expression)];
    if partition.has_project() {
        sql.push_str(" AND d.project_id = ?");
        args.push(Value::String(project_id.to_owned()));
    }
    sql.push_str(partition.visible_docs());
    if let Some(ids) = doc_ids.filter(|ids| !ids.is_empty()) {
        let key = if partition.has_project() {
            "(CASE WHEN d.source='paper_fulltext' THEN 'paper:'||d.entity_id||':fulltext' ELSE d.doc_id END)"
        } else {
            "d.doc_id"
        };
        sql.push_str(&format!(" AND {key} IN ({})", placeholders(ids.len())));
        for id in ids {
            args.push(Value::String(id.clone()));
        }
    }
    sql.push_str(" ORDER BY bm25(");
    sql.push_str(fts);
    sql.push_str("), c.doc_id, c.ordinal LIMIT ?");
    args.push(Value::Number(serde_json::Number::from(limit as u64)));
    collect_hits(conn, &sql, &args)
}

fn query_like(
    conn: &Connection,
    partition: Partition,
    project_id: &str,
    text: &str,
    limit: usize,
    doc_ids: Option<&[String]>,
) -> Result<Vec<ChunkHit>, StorageError> {
    let chunks = partition.chunks_table();
    let docs = partition.docs_table();
    let project_select = if partition.has_project() {
        "d.project_id"
    } else {
        "''"
    };
    let mut sql = format!(
        "SELECT c.chunk_id, c.doc_id, {project_select} AS project_id, c.text, c.locator_json,
                0.0 AS score
           FROM {chunks} c
           JOIN {docs} d ON d.doc_id = c.doc_id
          WHERE c.text LIKE ? ESCAPE '\\'"
    );
    let escaped = text
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let mut args: Vec<Value> = vec![Value::String(format!("%{escaped}%"))];
    if partition.has_project() {
        sql.push_str(" AND d.project_id = ?");
        args.push(Value::String(project_id.to_owned()));
    }
    sql.push_str(partition.visible_docs());
    if let Some(ids) = doc_ids.filter(|ids| !ids.is_empty()) {
        let key = if partition.has_project() {
            "(CASE WHEN d.source='paper_fulltext' THEN 'paper:'||d.entity_id||':fulltext' ELSE d.doc_id END)"
        } else {
            "d.doc_id"
        };
        sql.push_str(&format!(" AND {key} IN ({})", placeholders(ids.len())));
        for id in ids {
            args.push(Value::String(id.clone()));
        }
    }
    sql.push_str(" ORDER BY c.doc_id, c.ordinal LIMIT ?");
    args.push(Value::Number(serde_json::Number::from(limit as u64)));
    collect_hits(conn, &sql, &args)
}

fn collect_hits(
    conn: &Connection,
    sql: &str,
    args: &[Value],
) -> Result<Vec<ChunkHit>, StorageError> {
    let mut statement = conn.prepare(sql).map_err(|error| storage_error(error))?;
    let owned: Vec<rusqlite::types::Value> = args
        .iter()
        .map(|value| match value {
            Value::String(text) => rusqlite::types::Value::Text(text.clone()),
            Value::Number(number) => rusqlite::types::Value::Integer(number.as_i64().unwrap_or(0)),
            _ => rusqlite::types::Value::Null,
        })
        .collect();
    let params: Vec<&dyn rusqlite::ToSql> = owned
        .iter()
        .map(|value| value as &dyn rusqlite::ToSql)
        .collect();
    let rows = statement
        .query_map(params.as_slice(), |row| {
            Ok(ChunkHit {
                chunk_id: row.get(0)?,
                doc_id: row.get(1)?,
                project_id: row.get(2)?,
                text: row.get(3)?,
                locator_json: row.get(4)?,
                score: row.get(5)?,
            })
        })
        .map_err(|error| storage_error(error))?;
    let mut hits = Vec::new();
    for row in rows {
        hits.push(row.map_err(|error| storage_error(error))?);
    }
    Ok(hits)
}

/// Document metadata for recall hits, keyed by doc id.
pub fn doc_metas(
    conn: &Connection,
    partition: Partition,
    doc_ids: &[String],
) -> Result<Map<String, Value>, StorageError> {
    let mut out = Map::new();
    if doc_ids.is_empty() {
        return Ok(out);
    }
    let project_select = if partition.has_project() {
        "project_id"
    } else {
        "''"
    };
    let sql = format!(
        "SELECT doc_id, source, entity_type, entity_id, title, lang, updated_at, index_status,
                {project_select}
           FROM {} WHERE doc_id IN ({})",
        partition.docs_table(),
        placeholders(doc_ids.len())
    );
    let mut statement = conn.prepare(&sql).map_err(|error| storage_error(error))?;
    let params: Vec<&dyn rusqlite::ToSql> = doc_ids
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();
    let rows = statement
        .query_map(params.as_slice(), |row| {
            let meta: DocMeta = DocMeta {
                doc_id: row.get(0)?,
                source: row.get(1)?,
                entity_type: row.get(2)?,
                entity_id: row.get(3)?,
                title: row.get(4)?,
                lang: row.get(5)?,
                updated_at: row.get(6)?,
                status: row.get(7)?,
                project_id: row.get(8)?,
            };
            Ok(meta)
        })
        .map_err(|error| storage_error(error))?;
    for row in rows {
        let meta = row.map_err(|error| storage_error(error))?;
        out.insert(
            meta.doc_id.clone(),
            json!({
                "docId": meta.doc_id,
                "source": meta.source,
                "entityType": meta.entity_type,
                "entityId": meta.entity_id,
                "title": meta.title,
                "lang": meta.lang,
                "updatedAt": meta.updated_at,
                "status": meta.status,
                "projectId": meta.project_id,
            }),
        );
    }
    Ok(out)
}

/* ----------------------------------------------------------------- status */

#[derive(Debug, Clone, PartialEq)]
pub struct JobRecord {
    pub job_id: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub reparse_pdf: bool,
    pub rebuild_vector: bool,
    pub state: String,
    pub total: i64,
    pub processed: i64,
    pub failed: i64,
    pub last_error: Option<String>,
    pub cancel_requested: bool,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl JobRecord {
    pub fn to_json(&self) -> Value {
        json!({
            "jobId": self.job_id,
            "scopeKind": self.scope_kind,
            "scopeId": self.scope_id,
            "reparsePdf": self.reparse_pdf,
            "rebuildVector": self.rebuild_vector,
            "state": self.state,
            "total": self.total,
            "processed": self.processed,
            "failed": self.failed,
            "lastError": self.last_error,
            "cancelRequested": self.cancel_requested,
            "createdAt": self.created_at,
            "startedAt": self.started_at,
            "finishedAt": self.finished_at,
        })
    }
}

fn job_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
    Ok(JobRecord {
        job_id: row.get(0)?,
        scope_kind: row.get(1)?,
        scope_id: row.get(2)?,
        reparse_pdf: row.get::<_, i64>(3)? != 0,
        rebuild_vector: row.get::<_, i64>(4)? != 0,
        state: row.get(5)?,
        total: row.get(6)?,
        processed: row.get(7)?,
        failed: row.get(8)?,
        last_error: row.get(9)?,
        cancel_requested: row.get::<_, i64>(10)? != 0,
        created_at: row.get(11)?,
        started_at: row.get(12)?,
        finished_at: row.get(13)?,
    })
}

const JOB_COLUMNS: &str = "job_id, scope_kind, scope_id, reparse_pdf, rebuild_vector, status,
  total, processed, failed, last_error, cancel_requested, created_at, started_at, finished_at";

pub fn create_job(
    conn: &Connection,
    partition: Partition,
    job_id: &str,
    scope_kind: &str,
    scope_id: &str,
    reparse_pdf: bool,
    rebuild_vector: bool,
    now: &str,
) -> Result<(), StorageError> {
    conn.execute(
        &format!(
            "INSERT INTO {} (job_id, scope_kind, scope_id, reparse_pdf, rebuild_vector, status,
                total, processed, failed, last_error, cancel_requested, created_at)
             VALUES (?, ?, ?, ?, ?, 'pending', 0, 0, 0, NULL, 0, ?)",
            partition.jobs_table()
        ),
        params![
            job_id,
            scope_kind,
            scope_id,
            i64::from(reparse_pdf),
            i64::from(rebuild_vector),
            now
        ],
    )
    .map(|_| ())
    .map_err(|error| storage_error(error))
}

pub fn job(
    conn: &Connection,
    partition: Partition,
    job_id: &str,
) -> Result<Option<JobRecord>, StorageError> {
    conn.query_row(
        &format!(
            "SELECT {JOB_COLUMNS} FROM {} WHERE job_id = ?",
            partition.jobs_table()
        ),
        params![job_id],
        job_from_row,
    )
    .optional()
    .map_err(|error| storage_error(error))
}

pub fn recent_jobs(
    conn: &Connection,
    partition: Partition,
    limit: usize,
) -> Result<Vec<JobRecord>, StorageError> {
    let mut statement = conn
        .prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM {} ORDER BY created_at DESC, job_id DESC LIMIT ?",
            partition.jobs_table()
        ))
        .map_err(|error| storage_error(error))?;
    let rows = statement
        .query_map(params![limit as i64], job_from_row)
        .map_err(|error| storage_error(error))?;
    let mut jobs = Vec::new();
    for row in rows {
        jobs.push(row.map_err(|error| storage_error(error))?);
    }
    Ok(jobs)
}

pub fn active_job(
    conn: &Connection,
    partition: Partition,
) -> Result<Option<JobRecord>, StorageError> {
    conn.query_row(
        &format!(
            "SELECT {JOB_COLUMNS} FROM {} WHERE status IN ('pending','running')
              ORDER BY created_at DESC, job_id DESC LIMIT 1",
            partition.jobs_table()
        ),
        [],
        job_from_row,
    )
    .optional()
    .map_err(|error| storage_error(error))
}

pub fn mark_running(
    conn: &Connection,
    partition: Partition,
    job_id: &str,
    total: i64,
    now: &str,
) -> Result<(), StorageError> {
    conn.execute(
        &format!(
            "UPDATE {} SET status = 'running', total = ?, started_at = COALESCE(started_at, ?)
             WHERE job_id = ?",
            partition.jobs_table()
        ),
        params![total, now, job_id],
    )
    .map(|_| ())
    .map_err(|error| storage_error(error))
}

pub fn update_progress(
    conn: &Connection,
    partition: Partition,
    job_id: &str,
    processed: i64,
    failed: i64,
) -> Result<(), StorageError> {
    conn.execute(
        &format!(
            "UPDATE {} SET processed = ?, failed = ? WHERE job_id = ?",
            partition.jobs_table()
        ),
        params![processed, failed, job_id],
    )
    .map(|_| ())
    .map_err(|error| storage_error(error))
}

pub fn finish_job(
    conn: &Connection,
    partition: Partition,
    job_id: &str,
    state: &str,
    last_error: Option<&str>,
    now: &str,
) -> Result<(), StorageError> {
    conn.execute(
        &format!(
            "UPDATE {} SET status = ?, last_error = ?, finished_at = ? WHERE job_id = ?",
            partition.jobs_table()
        ),
        params![state, last_error, now, job_id],
    )
    .map(|_| ())
    .map_err(|error| storage_error(error))
}

pub fn request_cancel(
    conn: &Connection,
    partition: Partition,
    job_id: &str,
    now: &str,
) -> Result<Option<JobRecord>, StorageError> {
    let Some(current) = job(conn, partition, job_id)? else {
        return Ok(None);
    };
    if matches!(current.state.as_str(), "done" | "failed" | "canceled") {
        return Ok(Some(current));
    }
    if current.state == "pending" {
        conn.execute(
            &format!(
                "UPDATE {} SET status = 'canceled', cancel_requested = 1, finished_at = ?
                 WHERE job_id = ?",
                partition.jobs_table()
            ),
            params![now, job_id],
        )
        .map_err(|error| storage_error(error))?;
    } else {
        conn.execute(
            &format!(
                "UPDATE {} SET cancel_requested = 1 WHERE job_id = ?",
                partition.jobs_table()
            ),
            params![job_id],
        )
        .map_err(|error| storage_error(error))?;
    }
    job(conn, partition, job_id)
}

/// `IndexStatus` plus the scope envelope the command returns.
pub fn index_status(
    conn: &Connection,
    partition: Partition,
    scope_kind: &str,
    scope_id: &str,
    running: &[String],
) -> Result<Value, StorageError> {
    let docs_table = partition.docs_table();
    let chunks_table = partition.chunks_table();
    let project_condition = if partition.has_project() {
        " AND d.project_id = ?"
    } else {
        ""
    };
    let project_condition = format!("{project_condition}{}", partition.visible_docs());
    let scope_arg = if partition.has_project() {
        scope_id
    } else {
        ""
    };
    let scope_args: &[&dyn rusqlite::ToSql] = if partition.has_project() {
        &[&scope_arg]
    } else {
        &[]
    };
    let count = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<i64, StorageError> {
        conn.query_row(sql, args, |row| row.get(0))
            .map_err(|error| storage_error(error))
    };
    let docs = count(
        &format!(
            "SELECT count(*) FROM {docs_table} d WHERE index_status <> 'deleted'{project_condition}"
        ),
        scope_args,
    )?;
    let chunks = count(
        &format!(
            "SELECT count(*) FROM {chunks_table} c JOIN {docs_table} d ON d.doc_id = c.doc_id
              WHERE d.index_status <> 'deleted'{project_condition}"
        ),
        scope_args,
    )?;
    let dirty = count(
        &format!("SELECT count(*) FROM {}", partition.dirty_table()),
        &[],
    )?;
    let failed = count(
        &format!(
            "SELECT count(*) FROM {docs_table} d WHERE index_status = 'failed'{project_condition}"
        ),
        scope_args,
    )?;
    let stale_docs = count(
        &format!(
            "SELECT count(*) FROM {docs_table} d WHERE index_status IN ('stale','index_stale'){project_condition}"
        ),
        scope_args,
    )?;
    let last_indexed: Option<String> = conn
        .query_row(
            &format!("SELECT max(indexed_at) FROM {docs_table} d WHERE 1=1{project_condition}"),
            scope_args,
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| storage_error(error))?
        .flatten();
    let last_error: Option<String> = conn
        .query_row(
            &format!(
                "SELECT error FROM {docs_table} d WHERE error IS NOT NULL AND error <> ''{project_condition}
                  ORDER BY updated_at DESC LIMIT 1"
            ),
            scope_args,
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| storage_error(error))?
        .flatten();
    let active = active_job(conn, partition)?;
    let jobs = recent_jobs(conn, partition, 10)?;
    // The SQL row finishes before the shared job tracker publishes its terminal
    // snapshot. Keep the scope busy until the corresponding worker releases it.
    let active = active.or_else(|| {
        let mut job = jobs
            .iter()
            .find(|job| {
                matches!(job.state.as_str(), "done" | "failed") && running.contains(&job.job_id)
            })?
            .clone();
        job.state = "running".into();
        job.finished_at = None;
        Some(job)
    });
    let indexing = active.is_some();
    let progress = match &active {
        Some(job) if job.total > 0 => (job.processed as f64) / (job.total as f64),
        Some(_) => 0.0,
        None => {
            let latest = jobs
                .iter()
                .find(|job| matches!(job.state.as_str(), "done" | "failed"));
            match latest {
                Some(job) if job.total > 0 => (job.processed as f64) / (job.total as f64),
                _ => 0.0,
            }
        }
    };
    let job_error = jobs.iter().find_map(|job| job.last_error.clone());
    let active_jobs: Vec<Value> = active.iter().map(job_view).collect();
    Ok(json!({
        "scope": scope_kind,
        "projectId": if scope_kind == "project" { Value::String(scope_id.to_owned()) } else { Value::Null },
        "vectorAvailable": false,
        "fts5Available": true,
        "docs": docs,
        "chunks": chunks,
        "dirty": dirty,
        "failed": failed,
        "indexing": indexing,
        "progress": progress,
        "lastIndexedAt": last_indexed,
        "lastError": last_error.or(job_error),
        "stale": dirty > 0 || stale_docs > 0,
        "schemaVersion": SCHEMA_VERSION.to_string(),
        "parserVersion": if partition.has_project() { "md-1" } else { "pdf-1" },
        "embeddingModel": "",
        "activeJobs": active_jobs,
        "rerankStatus": "unavailable",
    }))
}

/// Job state names on the wire: the legacy IPC mapped the stored states before
/// returning them (`pending`→`queued`, `done`→`succeeded`, `canceled`→`cancelled`).
pub fn wire_state(state: &str) -> &str {
    match state {
        "pending" => "queued",
        "done" => "succeeded",
        "canceled" => "cancelled",
        other => other,
    }
}

fn job_view(job: &JobRecord) -> Value {
    json!({
        "jobId": job.job_id,
        "scope": if job.scope_kind == "project" { "project" } else { "global" },
        "projectId": if job.scope_kind == "project" && !job.scope_id.is_empty() {
            Value::String(job.scope_id.clone())
        } else {
            Value::Null
        },
        "state": wire_state(&job.state),
        "total": job.total,
        "processed": job.processed,
        "failed": job.failed,
        "lastError": job.last_error,
        "cancelRequested": job.cancel_requested,
    })
}

/// Entity types this build indexes; used to reject unknown filter values.
pub fn is_entity_type(value: &str) -> bool {
    EntityType::parse(value).is_some()
}
