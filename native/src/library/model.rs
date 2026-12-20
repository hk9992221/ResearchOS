//! Value types shared by the literature and search commands.
//!
//! Shapes mirror `packages/core/src/modules/search/types.ts` (chunks, locators,
//! hits) and the shared `PaperView` / `PaperAnnotation` / `PaperNoteView`
//! projections. Field order matches the Electron JSON because the stored
//! `locator_json` strings are compared byte for byte by fixtures.

use std::fmt;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{json, Map, Value};

/// One normalised highlight rectangle, `{x,y,width,height}` in page fractions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Where a chunk sits inside its source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Locator {
    pub revision_id: Option<String>,
    pub document_id: Option<String>,
    pub translation_id: Option<String>,
    pub block_id: Option<String>,
    pub page_no: Option<u32>,
    pub block_no: Option<u32>,
    pub char_start: Option<u32>,
    pub char_end: Option<u32>,
    pub heading: Option<String>,
    pub field_id: Option<String>,
    pub rects: Option<Vec<Rect>>,
}

impl Locator {
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        // Electron writes `pageNo` before `blockNo` for PDF chunks and starts
        // with `blockNo` for Markdown chunks; preserve that order.
        if let Some(revision) = &self.revision_id {
            map.insert("revisionId".into(), json!(revision));
        }
        for (key, id) in [
            ("documentId", &self.document_id),
            ("translationId", &self.translation_id),
            ("blockId", &self.block_id),
        ] {
            if let Some(value) = id {
                map.insert(key.into(), json!(value));
            }
        }
        if self.page_no.is_some() {
            map.insert("pageNo".into(), json!(self.page_no));
        }
        if self.block_no.is_some() {
            map.insert("blockNo".into(), json!(self.block_no));
        }
        if self.char_start.is_some() {
            map.insert("charStart".into(), json!(self.char_start));
        }
        if self.char_end.is_some() {
            map.insert("charEnd".into(), json!(self.char_end));
        }
        if let Some(heading) = &self.heading {
            map.insert("heading".into(), Value::String(heading.clone()));
        }
        if let Some(field_id) = &self.field_id {
            map.insert("fieldId".into(), Value::String(field_id.clone()));
        }
        if let Some(rects) = &self.rects {
            map.insert(
                "rects".into(),
                serde_json::to_value(rects).unwrap_or(Value::Null),
            );
        }
        Value::Object(map)
    }

    pub fn json(&self) -> String {
        self.to_value().to_string()
    }

    /// Tolerant read of a persisted locator, matching `parseLocatorJson`.
    pub fn from_json(raw: &str) -> Locator {
        if raw.trim().is_empty() {
            return Locator::default();
        }
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return Locator::default();
        };
        let Value::Object(map) = value else {
            return Locator::default();
        };
        let number = |key: &str| -> Option<u32> {
            map.get(key).and_then(|value| match value {
                Value::Number(number) => number.as_u64().map(|n| n as u32),
                _ => None,
            })
        };
        let text = |key: &str| -> Option<String> {
            map.get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let rects = map.get("rects").and_then(|value| {
            let items = value.as_array()?;
            let mut out = Vec::new();
            for item in items {
                let object = item.as_object()?;
                let field = |key: &str| -> Option<f64> { object.get(key).and_then(Value::as_f64) };
                if let (Some(x), Some(y), Some(width), Some(height)) =
                    (field("x"), field("y"), field("width"), field("height"))
                {
                    out.push(Rect {
                        x,
                        y,
                        width,
                        height,
                    });
                }
            }
            Some(out)
        });
        Locator {
            revision_id: text("revisionId"),
            document_id: text("documentId"),
            translation_id: text("translationId"),
            block_id: text("blockId"),
            page_no: number("pageNo"),
            block_no: number("blockNo"),
            char_start: number("charStart"),
            char_end: number("charEnd"),
            heading: text("heading"),
            field_id: text("fieldId"),
            rects,
        }
    }
}

/// A searchable slice of one document.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub chunk_id: String,
    pub doc_id: String,
    pub ordinal: u32,
    pub text: String,
    pub locator: Locator,
    pub content_hash: String,
}

/// One index document (`index_docs` / `paper_index_docs` row plus its chunks).
#[derive(Debug, Clone, PartialEq)]
pub struct IndexDoc {
    pub doc_id: String,
    pub project_id: String,
    pub source: &'static str,
    pub entity_type: &'static str,
    pub entity_id: String,
    pub title: String,
    pub lang: String,
    pub updated_at: String,
    pub content_hash: String,
    pub parser_version: &'static str,
    pub chunks: Vec<Chunk>,
    /// A parsed PDF without a text layer; persisted as `no_text`.
    pub no_text: bool,
}

/// A failed document extraction, persisted as `failed` + `error`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractProblem {
    pub doc_id: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtractResult {
    pub docs: Vec<IndexDoc>,
    pub problems: Vec<ExtractProblem>,
}

/// Entity kinds the index understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityType {
    Paper,
    Note,
    DbRecord,
    Idea,
    Experiment,
}

impl EntityType {
    pub fn as_str(self) -> &'static str {
        match self {
            EntityType::Paper => "paper",
            EntityType::Note => "note",
            EntityType::DbRecord => "db_record",
            EntityType::Idea => "idea",
            EntityType::Experiment => "experiment",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "paper" => Some(EntityType::Paper),
            "note" => Some(EntityType::Note),
            "db_record" => Some(EntityType::DbRecord),
            "idea" => Some(EntityType::Idea),
            "experiment" => Some(EntityType::Experiment),
            _ => None,
        }
    }
}

/// The eight indexable sources (`SourceType` in types.ts).
pub fn is_source_type(value: &str) -> bool {
    matches!(
        value,
        "paper_metadata"
            | "paper_fulltext"
            | "paper_note"
            | "scratchpad"
            | "db_record"
            | "idea"
            | "experiment_outline"
            | "experiment_results"
    )
}

pub const PARSER_VERSION_MARKDOWN: &str = "md-1";
pub const PARSER_VERSION_PDF: &str = "pdf-1";
pub const SCHEMA_VERSION: i64 = 1;

pub fn paper_metadata_doc_id(paper_id: &str) -> String {
    format!("paper:{paper_id}:metadata")
}

pub(super) fn base_doc_id(id: &str) -> &str {
    id.split_once(":fulltext:")
        .filter(|_| id.starts_with("paper:"))
        .map_or(id, |(prefix, _)| &id[..prefix.len() + ":fulltext".len()])
}

pub fn paper_fulltext_doc_id(paper_id: &str) -> String {
    format!("paper:{paper_id}:fulltext")
}

/// One recall row returned by the keyword index.
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkHit {
    pub chunk_id: String,
    pub doc_id: String,
    pub project_id: String,
    pub text: String,
    pub locator_json: String,
    pub score: f64,
}

/// Document metadata joined with a recall hit.
#[derive(Debug, Clone, PartialEq)]
pub struct DocMeta {
    pub doc_id: String,
    pub source: String,
    pub entity_type: String,
    pub entity_id: String,
    pub title: String,
    pub lang: String,
    pub updated_at: String,
    pub status: String,
    pub project_id: Option<String>,
}

/// Serialised `ScoreBreakdown`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreBreakdown {
    pub keyword_rank: u32,
    pub vector_rank: u32,
    pub fusion: f64,
    pub rerank: Option<f64>,
}

/// One highlighted run inside a snippet, in rune offsets.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Highlight {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snippet {
    pub text: String,
    pub highlights: Vec<Highlight>,
    pub locator: Locator,
}

impl Serialize for Snippet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("text", &self.text)?;
        map.serialize_entry("highlights", &self.highlights)?;
        map.serialize_entry("locator", &self.locator.to_value())?;
        map.end()
    }
}

/// `JumpTarget` — what the renderer opens for a hit.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JumpTarget {
    pub kind: String,
    pub project_id: String,
    pub entity_id: String,
    pub locator: Value,
    pub paper_id: String,
    pub pdf_path: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub doc_id: String,
    pub source: String,
    pub entity_type: String,
    pub entity_id: String,
    pub project_id: String,
    pub project_name: String,
    pub archived: bool,
    pub deleted: bool,
    pub title: String,
    pub snippets: Vec<Snippet>,
    pub locator: Locator,
    pub score: ScoreBreakdown,
    pub updated_at: String,
    pub target: JumpTarget,
}

impl Serialize for SearchHit {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(15))?;
        map.serialize_entry("docId", &self.doc_id)?;
        map.serialize_entry("source", &self.source)?;
        map.serialize_entry("entityType", &self.entity_type)?;
        map.serialize_entry("entityId", &self.entity_id)?;
        map.serialize_entry("projectId", &self.project_id)?;
        map.serialize_entry("projectName", &self.project_name)?;
        map.serialize_entry("archived", &self.archived)?;
        map.serialize_entry("deleted", &self.deleted)?;
        map.serialize_entry("title", &self.title)?;
        // The legacy IPC view carried both the primary snippet text and the
        // full list; renderers read `snippet` for the compact hit row.
        let snippet = self
            .snippets
            .first()
            .map(|snippet| snippet.text.as_str())
            .unwrap_or("");
        map.serialize_entry("snippet", snippet)?;
        map.serialize_entry("snippets", &self.snippets)?;
        map.serialize_entry("locator", &self.locator.to_value())?;
        map.serialize_entry("score", &self.score)?;
        map.serialize_entry("updatedAt", &self.updated_at)?;
        map.serialize_entry("target", &self.target)?;
        map.end()
    }
}

/// Presentation name for a project; used in hit payloads and errors.
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub archived: bool,
}

impl fmt::Debug for ProjectRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectRow")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("archived", &self.archived)
            .finish()
    }
}
