//! Project-scoped FTS and vector recall, reciprocal-rank fusion and reranking.

use std::collections::HashMap;
use std::sync::Arc;

use rusqlite::params;
use serde_json::{json, Map, Value};

use crate::contracts::error::{AppError, ErrorCode};
use crate::storage::DbHandle;

use super::chunk::{fold_runes, truncate_runes};
use super::model::{
    ChunkHit, DocMeta, Highlight, JumpTarget, Locator, ScoreBreakdown, SearchHit, Snippet,
};
use super::store::{doc_metas, query_chunks, Partition};

pub const MAX_QUERY_RUNES: usize = 512;
pub const KEYWORD_TOP_K: usize = 50;
const RRF_K: f64 = 60.0;
const KEYWORD_WEIGHT: f64 = 1.0;
const SNIPPET_RUNES: usize = 200;

/* --------------------------------------------------------------- normalise */

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NormalizedQuery {
    pub raw: String,
    pub text: String,
    pub phrases: Vec<String>,
    pub terms: Vec<String>,
    pub lang: String,
}

fn closes_phrase(opener: char, rune: char) -> bool {
    match opener {
        '“' => rune == '”',
        '‘' => rune == '’',
        '「' => rune == '」',
        _ => rune == opener,
    }
}

fn is_open_quote(rune: char) -> bool {
    matches!(rune, '"' | '\'' | '“' | '‘' | '「')
}

/// Removes quoted fragments and returns them as must-conditions.
pub fn split_phrases(input: &str) -> (String, Vec<String>) {
    let runes: Vec<char> = input.chars().collect();
    let mut phrases = Vec::new();
    let mut text = String::new();
    let mut opener: Option<char> = None;
    let mut start = 0usize;
    for (index, rune) in runes.iter().enumerate() {
        let rune = *rune;
        match opener {
            None => {
                if is_open_quote(rune) {
                    opener = Some(rune);
                    start = index + 1;
                    text.push(' ');
                } else {
                    text.push(rune);
                }
            }
            Some(open) => {
                if closes_phrase(open, rune) {
                    let phrase: String = runes[start..index].iter().collect();
                    let phrase = phrase.trim();
                    if !phrase.is_empty() {
                        phrases.push(phrase.to_owned());
                    }
                    opener = None;
                    text.push(' ');
                }
            }
        }
    }
    if opener.is_some() {
        text.extend(runes[start..].iter());
    }
    (text, phrases)
}

fn highlight_terms(text: &str, phrases: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut field = String::new();
    {
        let flush = |field: &mut String, out: &mut Vec<String>| {
            let value = field.trim().to_owned();
            if value.chars().count() >= 2 && !out.iter().any(|seen| seen == &value) {
                out.push(value);
            }
            field.clear();
        };
        for c in text.chars() {
            if c.is_alphanumeric() {
                field.push(c);
            } else {
                flush(&mut field, &mut out);
            }
        }
        flush(&mut field, &mut out);
    }
    for phrase in phrases {
        let value = phrase.trim().to_owned();
        if value.chars().count() >= 2 && !out.iter().any(|seen| seen == &value) {
            out.push(value);
        }
    }
    out
}

/// The input cap applies before normalization.
pub fn normalize_query(raw: &str) -> Result<NormalizedQuery, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(NormalizedQuery::default());
    }
    let runes = trimmed.chars().count();
    if runes > MAX_QUERY_RUNES {
        return Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("search query is {runes} runes (limit {MAX_QUERY_RUNES})"),
        ));
    }
    use unicode_normalization::UnicodeNormalization;
    let folded = trimmed.nfkc().collect::<String>().to_lowercase();
    let (text, phrases) = split_phrases(&folded);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lang = super::extract::detect_lang(&format!("{text} {}", phrases.join(" ")));
    let terms = highlight_terms(&text, &phrases);
    Ok(NormalizedQuery {
        raw: trimmed.to_owned(),
        text,
        phrases,
        terms,
        lang,
    })
}

pub fn retrieval_text(query: &NormalizedQuery) -> String {
    if !query.text.is_empty() {
        query.text.clone()
    } else {
        query.phrases.join(" ")
    }
}

pub fn contains_phrases(folded: &str, phrases: &[String]) -> bool {
    phrases.iter().all(|phrase| folded.contains(phrase))
}

/* ----------------------------------------------------------------- snippet */

fn index_of_runes(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .find(|index| haystack[*index..*index + needle.len()] == *needle)
}

/// Builds a snippet around the first term match with rune-offset highlights.
pub fn build_snippet(text: &str, terms: &[String], max_runes: usize, locator: &Locator) -> Snippet {
    let runes: Vec<char> = text.chars().collect();
    if runes.is_empty() {
        return Snippet {
            text: String::new(),
            highlights: Vec::new(),
            locator: locator.clone(),
        };
    }
    let folded: Vec<char> = fold_runes(text).chars().collect();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut first: Option<usize> = None;
    for term in terms {
        let needle: Vec<char> = term.to_lowercase().chars().collect();
        let mut cursor = 0usize;
        while let Some(found) = index_of_runes(&folded[cursor..], &needle) {
            let start = cursor + found;
            if first.is_none() {
                first = Some(start);
            }
            ranges.push((start, start + needle.len()));
            cursor = start + needle.len().max(1);
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => merged.push((start, end)),
        }
    }

    let window_start = first.map_or(0, |position| position.saturating_sub(max_runes / 4));
    let window_end = (window_start + max_runes).min(runes.len());
    let prefix = if window_start > 0 { "…" } else { "" };
    let suffix = if window_end < runes.len() { "…" } else { "" };
    let body: String = runes[window_start..window_end].iter().collect();
    let snippet_text = format!("{prefix}{body}{suffix}");
    let offset = prefix.chars().count();
    let mut highlights: Vec<Highlight> = Vec::new();
    for (start, end) in merged {
        if end <= window_start || start >= window_end {
            continue;
        }
        highlights.push(Highlight {
            start: (start.max(window_start) - window_start + offset) as u32,
            end: (end.min(window_end) - window_start + offset) as u32,
        });
    }
    Snippet {
        text: snippet_text,
        highlights,
        locator: locator.clone(),
    }
}

/* ------------------------------------------------------------------ request */

#[derive(Debug, Clone, Default)]
pub struct Filters {
    pub sources: Vec<String>,
    pub entity_types: Vec<String>,
    pub paper_ids: Vec<String>,
    pub updated_after: Option<String>,
}

#[derive(Debug, Clone)]
pub struct QueryRequest {
    pub normalized: NormalizedQuery,
    pub project_id: String,
    pub project_name: String,
    pub archived: bool,
    pub filters: Filters,
    pub limit: usize,
    pub offset: usize,
    pub include_deleted: bool,
}

/// One recall target: a partition's database plus the project it belongs to.
pub struct Target {
    pub key: String,
    pub partition: Partition,
    pub handle: Arc<DbHandle>,
    pub project_id: String,
    pub name: String,
    pub archived: bool,
    /// Global targets reached from a project scope only see linked papers.
    pub restricted: Option<Vec<String>>,
}

struct DocAgg {
    target: usize,
    meta: DocMeta,
    chunks: Vec<(ChunkHit, u32)>,
    score: f64,
    keyword_rank: u32,
    vector_rank: u32,
}

fn paper_ids_restriction(filters: &Filters) -> Option<Vec<String>> {
    if filters.paper_ids.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for id in &filters.paper_ids {
        out.push(format!("paper:{id}:metadata"));
        out.push(format!("paper:{id}:fulltext"));
    }
    Some(out)
}

fn allows_meta(meta: &DocMeta, filters: &Filters, include_deleted: bool) -> bool {
    if !include_deleted && meta.status == "deleted" {
        return false;
    }
    if !filters.sources.is_empty() && !filters.sources.iter().any(|source| source == &meta.source) {
        return false;
    }
    if !filters.entity_types.is_empty()
        && !filters
            .entity_types
            .iter()
            .any(|kind| kind == &meta.entity_type)
    {
        return false;
    }
    if let Some(after) = &filters.updated_after {
        if meta.updated_at.as_str() < after.as_str() {
            return false;
        }
    }
    true
}

fn meta_value(meta: &DocMeta) -> Value {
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
    })
}

fn meta_from_value(value: &Value) -> DocMeta {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    DocMeta {
        doc_id: text("docId"),
        source: text("source"),
        entity_type: text("entityType"),
        entity_id: text("entityId"),
        title: text("title"),
        lang: text("lang"),
        updated_at: text("updatedAt"),
        status: text("status"),
        project_id: value
            .get("projectId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    }
}

/// Runs one search request and returns the `SearchResponse` object.
pub(super) fn run(
    global: &Arc<DbHandle>,
    targets: &[Target],
    request: &QueryRequest,
    mut ranking: super::semantic::Ranking,
) -> Result<Value, AppError> {
    let started = std::time::Instant::now();
    if request.normalized.text.is_empty() && request.normalized.phrases.is_empty() {
        return browse(global, targets, request, started);
    }
    let restriction = paper_ids_restriction(&request.filters);
    let mut aggregated: Vec<DocAgg> = Vec::new();
    let mut partial = false;
    for (target_index, target) in targets.iter().enumerate() {
        let allowed = match (&target.restricted, &restriction) {
            (Some(linked), Some(selected)) => Some(
                linked
                    .iter()
                    .filter(|id| selected.contains(id))
                    .cloned()
                    .collect::<Vec<_>>(),
            ),
            (Some(linked), None) => Some(linked.clone()),
            (None, Some(selected)) => Some(selected.clone()),
            (None, None) => None,
        };
        if allowed.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        let semantic = ranking.recall(target, allowed.as_deref())?;
        let recalled = match recall(target, request, allowed, semantic) {
            Ok(value) => value,
            Err(error) => {
                if request.project_id.is_empty() {
                    partial = true;
                    continue;
                }
                return Err(error);
            }
        };
        let (hits, metas) = recalled;
        let mut by_doc: HashMap<String, usize> = HashMap::new();
        let mut rank_by_source = [0u32; 2];
        for (hit, vector) in &hits {
            rank_by_source[*vector as usize] += 1;
            let rank = rank_by_source[*vector as usize];
            let contribution = KEYWORD_WEIGHT / (RRF_K + f64::from(rank));
            let slot = match by_doc.get(&hit.doc_id).copied() {
                Some(slot) => slot,
                None => {
                    let meta = metas
                        .get(&hit.doc_id)
                        .map(meta_from_value)
                        .unwrap_or_else(|| DocMeta {
                            doc_id: hit.doc_id.clone(),
                            source: String::new(),
                            entity_type: String::new(),
                            entity_id: String::new(),
                            title: String::new(),
                            lang: String::new(),
                            updated_at: String::new(),
                            status: String::new(),
                            project_id: None,
                        });
                    aggregated.push(DocAgg {
                        target: target_index,
                        meta,
                        chunks: Vec::new(),
                        score: 0.0,
                        keyword_rank: 0,
                        vector_rank: 0,
                    });
                    let slot = aggregated.len() - 1;
                    by_doc.insert(hit.doc_id.clone(), slot);
                    slot
                }
            };
            let doc = &mut aggregated[slot];
            let score = if let Some((chunk, prior)) = doc
                .chunks
                .iter_mut()
                .find(|(chunk, _)| chunk.chunk_id == hit.chunk_id)
            {
                *prior = (*prior).min(rank);
                chunk.score += contribution;
                chunk.score
            } else {
                let mut chunk = hit.clone();
                chunk.score = contribution;
                doc.chunks.push((chunk, rank));
                contribution
            };
            doc.score = doc.score.max(score);
            let best = if *vector {
                &mut doc.vector_rank
            } else {
                &mut doc.keyword_rank
            };
            if *best == 0 || rank < *best {
                *best = rank;
            }
        }
    }
    for doc in &mut aggregated {
        doc.chunks.sort_by(|left, right| {
            right
                .0
                .score
                .total_cmp(&left.0.score)
                .then(left.1.cmp(&right.1))
                .then(left.0.chunk_id.cmp(&right.0.chunk_id))
        });
        doc.chunks.truncate(3);
    }

    // Merge: one global paper combines its metadata and full-text documents.
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    let mut group_order: Vec<String> = Vec::new();
    for (index, doc) in aggregated.iter().enumerate() {
        let key = if targets[doc.target].partition == Partition::Global
            && doc.meta.entity_type == "paper"
        {
            format!("global/paper:{}", doc.meta.entity_id)
        } else {
            format!("{}/{}", targets[doc.target].key, doc.meta.doc_id)
        };
        if !groups.contains_key(&key) {
            group_order.push(key.clone());
        }
        groups.entry(key).or_default().push(index);
    }

    let mut merged: Vec<(f64, u32, String, Vec<usize>)> = Vec::new();
    for key in group_order {
        let Some(indexes) = groups.remove(&key) else {
            continue;
        };
        let mut docs: Vec<usize> = indexes;
        // The document that produced the best-ranked chunk represents the
        // merged hit, so a title/metadata match stays a `paper_metadata` hit
        // instead of being hidden behind the paper's full text.
        docs.sort_by(|left, right| {
            aggregated[*right]
                .score
                .partial_cmp(&aggregated[*left].score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(
                    aggregated[*left]
                        .meta
                        .doc_id
                        .cmp(&aggregated[*right].meta.doc_id),
                )
        });
        let score = docs
            .iter()
            .map(|index| aggregated[*index].score)
            .fold(0.0f64, f64::max);
        let rank = docs
            .iter()
            .map(|index| aggregated[*index].keyword_rank)
            .filter(|rank| *rank > 0)
            .min()
            .unwrap_or(0);
        let doc_id = aggregated[docs[0]].meta.doc_id.clone();
        merged.push((score, rank, doc_id, docs));
    }
    merged.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(left.1.cmp(&right.1))
            .then(left.2.cmp(&right.2))
    });

    let total = merged.len();
    let mut hits: Vec<Value> = Vec::new();
    for entry in merged.iter().take((request.offset + request.limit).max(30)) {
        let docs: Vec<&DocAgg> = entry.3.iter().map(|index| &aggregated[*index]).collect();
        if let Some(hit) = assemble(global, targets, &docs, request, entry.1, entry.0)? {
            hits.push(serde_json::to_value(&hit).unwrap_or(Value::Null));
        }
    }
    ranking.rerank(&request.normalized.raw, &mut hits);
    let hits = hits
        .into_iter()
        .skip(request.offset)
        .take(request.limit)
        .collect::<Vec<_>>();
    let has_more = request.offset + hits.len() < total;
    Ok(json!({
        "hits": hits,
        "total": total,
        "hasMore": has_more,
        "partial": partial,
        "degraded": ranking.degraded,
        "tookMs": started.elapsed().as_millis() as u64,
        "timings": {"normalize": 0, "total": started.elapsed().as_millis() as u64},
        "indexEpoch": "",
    }))
}

fn recall(
    target: &Target,
    request: &QueryRequest,
    doc_restriction: Option<Vec<String>>,
    semantic: Vec<ChunkHit>,
) -> Result<(Vec<(ChunkHit, bool)>, Map<String, Value>), AppError> {
    let text = retrieval_text(&request.normalized);
    let phrases = request.normalized.phrases.clone();
    let filters = request.filters.clone();
    let include_deleted = request.include_deleted;
    let project_id = target.project_id.clone();
    let partition = target.partition;
    let (hits, metas) = crate::library::store::with_app(&target.handle, |conn| {
        let hits = query_chunks(
            conn,
            partition,
            &project_id,
            &text,
            KEYWORD_TOP_K,
            doc_restriction.as_deref(),
        )
        .map_err(|error| {
            AppError::new(
                ErrorCode::Internal,
                format!("keyword recall failed: {error}"),
            )
        })?;
        let hits: Vec<ChunkHit> = if phrases.is_empty() {
            hits
        } else {
            hits.into_iter()
                .filter(|hit| contains_phrases(&fold_runes(&hit.text), &phrases))
                .collect()
        };
        let hits = hits
            .into_iter()
            .map(|v| (v, false))
            .chain(
                semantic
                    .into_iter()
                    .filter(|h| contains_phrases(&fold_runes(&h.text), &phrases))
                    .map(|v| (v, true)),
            )
            .collect::<Vec<_>>();
        let mut doc_ids: Vec<String> = Vec::new();
        for (hit, _) in &hits {
            if !doc_ids.iter().any(|id| id == &hit.doc_id) {
                doc_ids.push(hit.doc_id.clone());
            }
        }
        let metas = doc_metas(conn, partition, &doc_ids).map_err(|error| {
            AppError::new(
                ErrorCode::Internal,
                format!("index metadata failed: {error}"),
            )
        })?;
        Ok((hits, metas))
    })?;
    let hits = hits
        .into_iter()
        .filter(|(hit, _)| {
            metas
                .get(&hit.doc_id)
                .map(|meta| allows_meta(&meta_from_value(meta), &filters, include_deleted))
                .unwrap_or(false)
        })
        .collect();
    Ok((hits, metas))
}

fn assemble(
    global: &Arc<DbHandle>,
    targets: &[Target],
    docs: &[&DocAgg],
    request: &QueryRequest,
    keyword_rank: u32,
    fusion: f64,
) -> Result<Option<SearchHit>, AppError> {
    let Some(primary) = docs.first() else {
        return Ok(None);
    };
    let meta = primary.meta.clone();
    let mut best: Option<&ChunkHit> = None;
    for doc in docs {
        for (chunk, _) in &doc.chunks {
            if best.is_none_or(|current| chunk.score > current.score) {
                best = Some(chunk);
            }
        }
    }
    let locator = best
        .map(|chunk| Locator::from_json(&chunk.locator_json))
        .unwrap_or_default();
    let mut updated_at = meta.updated_at.clone();
    let mut deleted = meta.status == "deleted";
    for doc in docs {
        if doc.meta.updated_at > updated_at {
            updated_at = doc.meta.updated_at.clone();
        }
        if doc.meta.status == "deleted" {
            deleted = true;
        }
    }
    let mut title = meta.title.clone();
    if title.trim().is_empty() {
        if let Some(chunk) = best {
            title = truncate_runes(&chunk.text, 80);
        }
    }
    let mut snippets = Vec::new();
    for doc in docs {
        for (chunk, _) in &doc.chunks {
            if snippets.len() >= 3 {
                break;
            }
            snippets.push(build_snippet(
                &chunk.text,
                &request.normalized.terms,
                SNIPPET_RUNES,
                &Locator::from_json(&chunk.locator_json),
            ));
        }
    }
    let target = &targets[primary.target];
    let (paper_id, pdf_path) = jump_paths(global, &meta)?;
    let project_id = if meta.entity_type == "paper" {
        request.project_id.clone()
    } else {
        target.project_id.clone()
    };
    let project_name = if meta.entity_type == "paper" {
        request.project_name.clone()
    } else {
        target.name.clone()
    };
    Ok(Some(SearchHit {
        doc_id: meta.doc_id.clone(),
        source: meta.source.clone(),
        entity_type: meta.entity_type.clone(),
        entity_id: meta.entity_id.clone(),
        project_id: project_id.clone(),
        project_name: project_name.clone(),
        archived: target.archived,
        deleted,
        title,
        snippets,
        locator: locator.clone(),
        score: ScoreBreakdown {
            keyword_rank,
            vector_rank: docs
                .iter()
                .map(|d| d.vector_rank)
                .filter(|v| *v > 0)
                .min()
                .unwrap_or(0),
            fusion,
            rerank: None,
        },
        updated_at,
        target: JumpTarget {
            kind: meta.entity_type.clone(),
            project_id: if meta.entity_type == "paper" {
                String::new()
            } else {
                project_id
            },
            entity_id: meta.entity_id.clone(),
            locator: locator.to_value(),
            paper_id,
            pdf_path,
            source: meta.source.clone(),
        },
    }))
}

/// `paperId` + absolute `pdfPath` for a hit.
fn jump_paths(global: &Arc<DbHandle>, meta: &DocMeta) -> Result<(String, String), AppError> {
    if meta.entity_type != "paper" {
        return Ok((String::new(), String::new()));
    }
    let paper_id = meta.entity_id.clone();
    let path: Option<String> = crate::library::store::with_app(global, |conn| {
        Ok(conn
            .query_row(
                "SELECT file_path FROM papers WHERE id = ?",
                params![paper_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten())
    })?;
    Ok((paper_id, path.unwrap_or_default()))
}

/* ------------------------------------------------------------------ browse */

fn browse(
    global: &Arc<DbHandle>,
    targets: &[Target],
    request: &QueryRequest,
    started: std::time::Instant,
) -> Result<Value, AppError> {
    let mut rows: Vec<(String, DocMeta, usize)> = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let partition = target.partition;
        let project_id = target.project_id.clone();
        let include_deleted = request.include_deleted;
        let filters = request.filters.clone();
        let docs = crate::library::store::with_app(&target.handle, |conn| {
            let sql = format!(
                "SELECT doc_id, source, entity_type, entity_id, title, lang, updated_at, index_status, {}
                   FROM {} WHERE 1=1 {}
                   ORDER BY updated_at DESC, doc_id",
                if partition.has_project() {
                    "project_id"
                } else {
                    "''"
                },
                partition.docs_table(),
                if partition.has_project() {
                    "AND project_id = ?"
                } else {
                    ""
                }
            );
            let mut statement = conn
                .prepare(&sql)
                .map_err(|error| AppError::new(ErrorCode::Internal, error.to_string()))?;
            let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<DocMeta> {
                Ok(DocMeta {
                    doc_id: row.get(0)?,
                    source: row.get(1)?,
                    entity_type: row.get(2)?,
                    entity_id: row.get(3)?,
                    title: row.get(4)?,
                    lang: row.get(5)?,
                    updated_at: row.get(6)?,
                    status: row.get(7)?,
                    project_id: row.get(8).ok(),
                })
            };
            let mut out = Vec::new();
            if partition.has_project() {
                let mut rows = statement
                    .query(params![project_id])
                    .map_err(|error| AppError::new(ErrorCode::Internal, error.to_string()))?;
                while let Some(row) = rows
                    .next()
                    .map_err(|error| AppError::new(ErrorCode::Internal, error.to_string()))?
                {
                    out.push(
                        map_row(row).map_err(|error| {
                            AppError::new(ErrorCode::Internal, error.to_string())
                        })?,
                    );
                }
            } else {
                let mut rows = statement
                    .query([])
                    .map_err(|error| AppError::new(ErrorCode::Internal, error.to_string()))?;
                while let Some(row) = rows
                    .next()
                    .map_err(|error| AppError::new(ErrorCode::Internal, error.to_string()))?
                {
                    out.push(
                        map_row(row).map_err(|error| {
                            AppError::new(ErrorCode::Internal, error.to_string())
                        })?,
                    );
                }
            }
            Ok(out)
        })?;
        for doc in docs {
            if target
                .restricted
                .as_ref()
                .is_some_and(|ids| !ids.contains(&doc.doc_id))
                || !allows_meta(&doc, &filters, include_deleted)
            {
                continue;
            }
            rows.push((doc.updated_at.clone(), doc, index));
        }
    }
    rows.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then(left.1.doc_id.cmp(&right.1.doc_id))
    });
    let total = rows.len();
    let mut hits = Vec::new();
    for (_, doc, target_index) in rows.into_iter().skip(request.offset).take(request.limit) {
        let target = &targets[target_index];
        let paper_id = if doc.entity_type == "paper" {
            doc.entity_id.clone()
        } else {
            String::new()
        };
        let pdf_path = if paper_id.is_empty() {
            String::new()
        } else {
            global
                .with(|conn| {
                    Ok(conn
                        .query_row(
                            "SELECT file_path FROM papers WHERE id = ?",
                            params![paper_id],
                            |row| row.get::<_, Option<String>>(0),
                        )
                        .ok()
                        .flatten()
                        .unwrap_or_default())
                })
                .unwrap_or_default()
        };
        let locator = Locator::default();
        let mut target_json = Map::new();
        target_json.insert("kind".into(), json!(doc.entity_type));
        target_json.insert("projectId".into(), json!(target.project_id));
        target_json.insert("entityId".into(), json!(doc.entity_id));
        target_json.insert("locator".into(), locator.to_value());
        target_json.insert("paperId".into(), json!(paper_id));
        target_json.insert("pdfPath".into(), json!(pdf_path));
        target_json.insert("source".into(), json!(doc.source));
        hits.push(json!({
            "docId": doc.doc_id,
            "source": doc.source,
            "entityType": doc.entity_type,
            "entityId": doc.entity_id,
            "projectId": target.project_id,
            "projectName": target.name,
            "archived": target.archived,
            "deleted": doc.status == "deleted",
            "title": doc.title,
            "snippet":"",
            "snippets": [],
            "locator": locator.to_value(),
            "score": {"keywordRank": 0, "vectorRank": 0, "fusion": 0.0, "rerank": null},
            "updatedAt": doc.updated_at,
            "target": Value::Object(target_json),
        }));
    }
    Ok(json!({
        "hits": hits,
        "total": total,
        "hasMore": request.offset + hits.len() < total,
        "partial": false,
        "degraded": [],
        "tookMs": started.elapsed().as_millis() as u64,
        "timings": {"normalize": 0, "total": started.elapsed().as_millis() as u64},
        "indexEpoch": "",
    }))
}

/// Convenience for callers that hold a metadata map row.
pub fn meta_to_value(meta: &DocMeta) -> Value {
    meta_value(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_become_must_conditions() {
        let (text, phrases) = split_phrases("量子纠缠 \"sparse attention\" 图谱");
        assert_eq!(phrases, vec!["sparse attention"]);
        assert_eq!(
            text.split_whitespace().collect::<Vec<_>>(),
            vec!["量子纠缠", "图谱"]
        );
    }

    #[test]
    fn smart_quotes_close_on_their_own_pair() {
        let (_, phrases) = split_phrases("“量子纠缠”");
        assert_eq!(phrases, vec!["量子纠缠"]);
    }

    #[test]
    fn query_cap_is_enforced() {
        let long = "字".repeat(MAX_QUERY_RUNES + 1);
        let error = normalize_query(&long).expect_err("cap");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
    }

    #[test]
    fn snippets_highlight_the_matched_run() {
        let snippet = build_snippet(
            "这里讨论稀疏注意力与长上下文。",
            &["稀疏注意力".to_owned()],
            50,
            &Locator::default(),
        );
        assert_eq!(snippet.highlights.len(), 1);
        let runes: Vec<char> = snippet.text.chars().collect();
        let start = snippet.highlights[0].start as usize;
        let end = snippet.highlights[0].end as usize;
        let highlighted: String = runes[start..end].iter().collect();
        assert_eq!(highlighted, "稀疏注意力");
    }
}
