//! Draft handoff (29 §4): planning an import of the Electron WebView's
//! localStorage drafts into the Tauri build.
//!
//! The original versioned planner below is pure. The desktop app accepts
//! the raw renderer-state export through renderer_entries. Existing WebView
//! entries win on conflict and the incoming copy is always retained.
//!
//! Rules (idempotent, so a retry after a crash is safe):
//! - same key, same content hash → `SkipIdentical` (a re-import changes nothing);
//! - same key, different content, incoming `updatedAt` newer → `ReplaceNewer`;
//! - same key, different content, existing newer or equal → `KeepExisting`
//!   (recorded as a conflict, never silently overwritten);
//! - malformed keys reject the whole export: a partial draft import is worse
//!   than a failed one.
//!
//! Content hashes use the same SHA-256 as the storage layer, so A3 can compare
//! "old hash" (computed by the export step) with "new hash" without a second
//! convention.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::contracts::{AppError, ErrorCode, RequestContext};
use crate::storage::sha256::hex_digest;

use super::dashboard::DRAFT_STORAGE_PREFIX;

/// Version of the export document this planner understands.
pub const DRAFT_EXPORT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftKind {
    Body,
    Fields,
}

impl DraftKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::Fields => "fields",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "body" => Some(Self::Body),
            "fields" => Some(Self::Fields),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftEntry {
    pub key: String,
    pub kind: DraftKind,
    pub root: String,
    pub project_id: String,
    pub note_id: String,
    pub content: String,
    pub updated_at: String,
}

impl DraftEntry {
    pub fn content_hash(&self) -> String {
        hex_digest(self.content.as_bytes())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeSnapshot {
    pub pinned: Vec<String>,
    pub capture: Option<String>,
    pub recent: Vec<Value>,
    pub positions: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftExport {
    pub version: u32,
    pub root: String,
    pub drafts: Vec<DraftEntry>,
    pub home: HomeSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingDraft {
    pub content_hash: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportAction {
    Import,
    SkipIdentical,
    ReplaceNewer,
    KeepExisting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub key: String,
    pub incoming_updated_at: String,
    pub existing_updated_at: String,
    pub resolution: ImportAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportItem {
    pub key: String,
    pub action: ImportAction,
    pub content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPlan {
    pub items: Vec<ImportItem>,
    pub conflicts: Vec<Conflict>,
    pub home: HomeSnapshot,
    pub home_conflicts: Vec<String>,
}

impl ImportPlan {
    pub fn count(&self, action: ImportAction) -> usize {
        self.items
            .iter()
            .filter(|item| item.action == action)
            .count()
    }
}

/// Parses the export document. Keys carry the same shape the renderer writes:
/// `researchos.draft.v1:` + `JSON.stringify(['noteDraft', root, projectId,
/// noteId, kind])`.
pub fn parse_export(value: &Value) -> Result<DraftExport, AppError> {
    let envelope = value
        .as_object()
        .ok_or_else(|| invalid_export("expected an object"))?;
    let version = envelope
        .get("version")
        .and_then(Value::as_u64)
        .filter(|version| *version == u64::from(DRAFT_EXPORT_VERSION))
        .ok_or_else(|| invalid_export("unsupported version"))? as u32;
    let root = envelope
        .get("root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .ok_or_else(|| invalid_export("missing root"))?;
    let drafts = envelope
        .get("drafts")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_export("missing drafts array"))?;

    let mut entries = Vec::with_capacity(drafts.len());
    for draft in drafts {
        let object = draft
            .as_object()
            .ok_or_else(|| invalid_export("draft is not an object"))?;
        let key = object
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_export("draft is missing its key"))?;
        let content = object
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_export("draft is missing its content"))?;
        let updated_at = object
            .get("updatedAt")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| invalid_export("draft is missing updatedAt"))?;
        let (kind, entry_root, project_id, note_id) = parse_key(key)?;
        if entry_root != root {
            return Err(invalid_export("workspace mismatch"));
        }
        entries.push(DraftEntry {
            key: key.to_owned(),
            kind,
            root: entry_root,
            project_id,
            note_id,
            content: content.to_owned(),
            updated_at: updated_at.to_owned(),
        });
    }

    let home = match envelope.get("home") {
        None | Some(Value::Null) => HomeSnapshot::default(),
        Some(home) => parse_home(home)?,
    };

    Ok(DraftExport {
        version,
        root: root.to_owned(),
        drafts: entries,
        home,
    })
}

fn parse_key(key: &str) -> Result<(DraftKind, String, String, String), AppError> {
    let encoded = key
        .strip_prefix(DRAFT_STORAGE_PREFIX)
        .ok_or_else(|| invalid_key(key, "missing draft prefix"))?;
    let parts: Vec<Value> =
        serde_json::from_str(encoded).map_err(|_| invalid_key(key, "key is not a JSON array"))?;
    if parts.len() != 5 || parts.first().and_then(Value::as_str) != Some("noteDraft") {
        return Err(invalid_key(key, "unexpected draft key shape"));
    }
    let text = |index: usize| {
        parts
            .get(index)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| invalid_key(key, "draft key fields must be strings"))
    };
    let kind = text(4)?;
    let kind = DraftKind::parse(&kind).ok_or_else(|| invalid_key(key, "unknown draft kind"))?;
    Ok((kind, text(1)?, text(2)?, text(3)?))
}

fn parse_home(value: &Value) -> Result<HomeSnapshot, AppError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid_export("home is not an object"))?;
    let pinned = match object.get("pinned") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid_export("pinned ids must be strings"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(invalid_export("pinned must be an array")),
    };
    let capture = match object.get("capture") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.clone()),
        Some(_) => return Err(invalid_export("capture must be a string or null")),
    };
    let list = |field: &str| -> Result<Vec<Value>, AppError> {
        match object.get(field) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => Ok(items.clone()),
            Some(_) => Err(invalid_export(&format!("{field} must be an array"))),
        }
    };
    Ok(HomeSnapshot {
        pinned,
        capture,
        recent: list("recent")?,
        positions: list("positions")?,
    })
}

/// Plans the import. `existing` maps draft keys to the hashes already stored;
/// `existing_home` is the home state in the new build.
pub fn plan_import(
    export: &DraftExport,
    existing: &BTreeMap<String, ExistingDraft>,
    existing_home: &HomeSnapshot,
    ctx: &RequestContext,
) -> Result<ImportPlan, AppError> {
    ctx.check_cancelled()?;
    let mut items = Vec::with_capacity(export.drafts.len());
    let mut conflicts = Vec::new();

    for draft in &export.drafts {
        ctx.check_cancelled()?;
        let content_hash = draft.content_hash();
        let (action, conflict) = match existing.get(&draft.key) {
            None => (ImportAction::Import, None),
            Some(current) if current.content_hash == content_hash => {
                (ImportAction::SkipIdentical, None)
            }
            Some(current) if draft.updated_at > current.updated_at => (
                ImportAction::ReplaceNewer,
                Some(Conflict {
                    key: draft.key.clone(),
                    incoming_updated_at: draft.updated_at.clone(),
                    existing_updated_at: current.updated_at.clone(),
                    resolution: ImportAction::ReplaceNewer,
                }),
            ),
            Some(current) => (
                ImportAction::KeepExisting,
                Some(Conflict {
                    key: draft.key.clone(),
                    incoming_updated_at: draft.updated_at.clone(),
                    existing_updated_at: current.updated_at.clone(),
                    resolution: ImportAction::KeepExisting,
                }),
            ),
        };
        if let Some(conflict) = conflict {
            conflicts.push(conflict);
        }
        items.push(ImportItem {
            key: draft.key.clone(),
            action,
            content_hash,
        });
    }

    let (home, home_conflicts) = merge_home(&export.home, existing_home);
    Ok(ImportPlan {
        items,
        conflicts,
        home,
        home_conflicts,
    })
}

/// The old window is the source for first migration, but it must not erase
/// state the new build already has:
/// - `pinned`: export order first, then ids only in the new build;
/// - `capture`: the export value when present, otherwise the new build's;
/// - `recent`/`positions`: keys only in the new build are kept; an existing key
///   wins and is reported as a conflict.
fn merge_home(export: &HomeSnapshot, existing: &HomeSnapshot) -> (HomeSnapshot, Vec<String>) {
    let mut conflicts = Vec::new();

    let mut pinned = Vec::with_capacity(export.pinned.len() + existing.pinned.len());
    for id in export.pinned.iter().chain(existing.pinned.iter()) {
        if !pinned.contains(id) {
            pinned.push(id.clone());
        }
    }
    if export.pinned != existing.pinned && !existing.pinned.is_empty() {
        conflicts.push("home.pinned".to_owned());
    }
    if export.capture != existing.capture && existing.capture.is_some() {
        conflicts.push("home.capture".to_owned());
    }

    let merged_positions = merge_by_key(
        &existing.positions,
        &export.positions,
        "home.positions",
        &mut conflicts,
    );
    let merged_recent = merge_by_key(
        &existing.recent,
        &export.recent,
        "home.recent",
        &mut conflicts,
    );

    (
        HomeSnapshot {
            pinned,
            capture: export.capture.clone().or_else(|| existing.capture.clone()),
            recent: merged_recent,
            positions: merged_positions,
        },
        conflicts,
    )
}

fn merge_by_key(
    existing: &[Value],
    incoming: &[Value],
    label: &str,
    conflicts: &mut Vec<String>,
) -> Vec<Value> {
    let key_of = |value: &Value| -> Option<String> {
        value
            .get("projectId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| Some(value.to_string()))
    };
    let mut merged: Vec<Value> = existing.to_vec();
    let mut seen: Vec<String> = existing.iter().filter_map(key_of).collect();
    let mut conflicted = false;
    for value in incoming {
        if let Some(key) = key_of(value) {
            if seen.contains(&key) {
                conflicted = true;
                continue;
            }
            seen.push(key);
        }
        merged.push(value.clone());
    }
    if conflicted {
        conflicts.push(label.to_owned());
    }
    merged
}

fn invalid_export(reason: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, "Invalid draft export").detail("reason", reason)
}

fn invalid_key(key: &str, reason: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, "Invalid draft key")
        .detail("key", key)
        .detail("reason", reason)
}

/// The Electron exporter stores the raw localStorage strings. Only entries
/// for this one workspace may cross into the isolated WebView.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RendererExport {
    format: String,
    root: String,
    exported_at: String,
    entries: Vec<RawEntry>,
}

#[derive(serde::Deserialize)]
struct RawEntry {
    key: String,
    value: String,
}

#[derive(serde::Serialize)]
struct HandoffEntry {
    key: String,
    value: String,
    digest: String,
}

fn validate_entry(root: &str, entry: &RawEntry) -> Result<(), AppError> {
    use super::dashboard::{capture_key, pinned_key, position_key, recent_key};
    let key = &entry.key;
    let invalid = || invalid_export("invalid entry or workspace mismatch");
    if key == &capture_key(root) {
        return Ok(());
    }
    let value: Value = serde_json::from_str(&entry.value).map_err(|_| invalid())?;
    if key.starts_with(DRAFT_STORAGE_PREFIX) {
        let (kind, owner, project, note) = parse_key(key).map_err(|_| invalid())?;
        let canonical = serde_json::json!(["noteDraft", root, project, note, kind.as_str()]);
        if owner != root
            || project.is_empty()
            || note.is_empty()
            || *key != format!("{DRAFT_STORAGE_PREFIX}{canonical}")
            || !value["hash"].is_string()
        {
            return Err(invalid());
        }
        let text = value["markdown"].as_str().ok_or_else(invalid)?;
        if kind == DraftKind::Fields {
            let fields: Value = serde_json::from_str(text).map_err(|_| invalid())?;
            for name in [
                "summary",
                "problem",
                "method",
                "contribution",
                "limitations",
                "understanding",
            ] {
                if !fields[name].is_string() {
                    return Err(invalid());
                }
            }
        }
        return Ok(());
    }
    let items = value.as_array().ok_or_else(invalid)?;
    if key == &pinned_key(root) && items.iter().all(Value::is_string) {
        return Ok(());
    }
    if !items.iter().all(Value::is_object) {
        return Err(invalid());
    }
    if key == &recent_key(root) {
        return Ok(());
    }
    if let Some(raw) = key.strip_prefix("researchos.positions.v1:") {
        let (owner, project): (String, String) =
            serde_json::from_str(raw).map_err(|_| invalid())?;
        if owner == root && !project.is_empty() && key == &position_key(root, &project) {
            return Ok(());
        }
    }
    Err(invalid())
}

/// Validate every record before publishing any of them. A stable digest
/// includes the key and the original version token, but no export timestamp.
pub(super) fn renderer_entries(bytes: &[u8], root: &str) -> Result<String, AppError> {
    let export: RendererExport =
        serde_json::from_slice(bytes).map_err(|_| invalid_export("invalid renderer document"))?;
    if export.format != "researchos.renderer-state.v1"
        || export.root != root
        || crate::storage::clock::parse_timestamp(&export.exported_at).is_none()
    {
        return Err(invalid_export(
            "renderer version, workspace or timestamp mismatch",
        ));
    }
    let mut checked = Vec::new();
    for entry in export.entries {
        validate_entry(root, &entry)?;
        let value = if entry.key.starts_with(DRAFT_STORAGE_PREFIX) {
            let draft: Value =
                serde_json::from_str(&entry.value).map_err(|_| invalid_export("invalid draft"))?;
            serde_json::json!([draft["hash"], draft["markdown"]]).to_string()
        } else {
            entry.value.clone()
        };
        let digest = hex_digest(serde_json::json!([entry.key, value]).to_string().as_bytes());
        checked.push(HandoffEntry {
            key: entry.key,
            value: entry.value,
            digest,
        });
    }
    serde_json::to_string(&checked).map_err(|_| invalid_export("cannot prepare renderer handoff"))
}
