//! Installed plugin manifests: parsing, validation and entry resolution.
//!
//! Mirrors `packages/core/src/modules/plugins/manifest.ts` for the fields the
//! native host acts on. Installation, download and market metadata stay out of
//! scope: this module only reads a folder that is already installed under
//! `<workspace>/plugins/<id>` and refuses anything that leaves that folder.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::contracts::{AppError, ErrorCode};

use super::permissions::is_permission;

/// `PLUGIN_ID_PATTERN` in `packages/core/src/modules/plugins/manifest.ts`.
pub fn validate_plugin_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 || !safe_segment(value) {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
    })
}

/// A manifest is small metadata, never a bundle.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// `bootstrap.ts` refuses a main script above this size before evaluating it.
pub const MAX_MAIN_SCRIPT_BYTES: u64 = 5 * 1024 * 1024;
/// `protocol.ts` asset cap.
pub const MAX_ASSET_BYTES: u64 = 32 * 1024 * 1024;

pub const API_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: u32,
    pub description: String,
    pub main: String,
    pub renderer: Option<String>,
    pub permissions: Vec<String>,
    pub contributes: Value,
    pub activation_events: Option<Vec<String>>,
}

/// One validated contribution row: `{id, title, permissions?}`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandContribution {
    pub id: String,
    pub title: String,
    pub permissions: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditorContribution {
    pub id: String,
    pub title: String,
    pub command: String,
    pub permissions: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PanelContribution {
    pub id: String,
    pub title: String,
    pub entry: String,
    pub permissions: Option<Vec<String>>,
}

/// An installed plugin folder with its entry scripts resolved.
#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    pub manifest: Manifest,
    pub dir: PathBuf,
    pub main_path: PathBuf,
    pub renderer_path: Option<PathBuf>,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message)
}

fn string_field(map: &Map<String, Value>, key: &str) -> Result<String, AppError> {
    match map.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => {
            Err(invalid(format!("manifest `{key}` must be a string"))
                .detail("field", key.to_owned()))
        }
        None => {
            Err(invalid(format!("manifest is missing `{key}`")).detail("field", key.to_owned()))
        }
    }
}

fn optional_string(map: &Map<String, Value>, key: &str) -> Result<Option<String>, AppError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => {
            Err(invalid(format!("manifest `{key}` must be a string"))
                .detail("field", key.to_owned()))
        }
    }
}

fn permission_list(map: &Map<String, Value>, key: &str) -> Result<Vec<String>, AppError> {
    let Some(value) = map.get(key) else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err(
            invalid(format!("manifest `{key}` must be an array")).detail("field", key.to_owned())
        );
    };
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let Value::String(scope) = item else {
            return Err(
                invalid(format!("manifest `{key}` must hold permission strings"))
                    .detail("field", key.to_owned()),
            );
        };
        if !is_permission(scope) {
            return Err(
                invalid(format!("manifest declares unknown permission {scope}"))
                    .detail("field", key.to_owned())
                    .detail("permission", scope.clone()),
            );
        }
        if out.contains(scope) {
            return Err(invalid("duplicate permission"));
        }
        out.push(scope.clone());
    }
    Ok(out)
}

/// A relative, normal entry path: no absolute paths, no `..`, no separators a
/// plugin could use to reach outside its folder.
pub fn validate_relative_path(relative: &str) -> Result<(), AppError> {
    if relative.is_empty() || relative.len() > 1024 {
        return Err(invalid("plugin entry path must be 1..1024 characters"));
    }
    if relative.contains('\\') || relative.contains('\0') {
        return Err(invalid("plugin entry path must use forward slashes"));
    }
    if relative.starts_with('/') {
        return Err(invalid("plugin entry path must be relative"));
    }
    for segment in relative.split('/') {
        if !safe_segment(segment) {
            return Err(invalid("plugin entry path escapes the plugin folder"));
        }
    }
    Ok(())
}

pub fn parse_manifest(value: &Value) -> Result<Manifest, AppError> {
    let Value::Object(map) = value else {
        return Err(invalid("manifest.json must be an object"));
    };
    allowed_keys(
        map,
        &[
            "id",
            "name",
            "version",
            "apiVersion",
            "description",
            "main",
            "renderer",
            "permissions",
            "contributes",
            "activationEvents",
        ],
    )?;
    let id = string_field(map, "id")?;
    if !validate_plugin_id(&id) {
        return Err(invalid("manifest `id` must be a safe plugin id").detail("field", "id"));
    }
    let name = string_field(map, "name")?;
    if name.trim().is_empty() || name.chars().count() > 120 {
        return Err(invalid("manifest `name` must be 1..120 characters"));
    }
    let version = string_field(map, "version")?;
    if semver::Version::parse(&version).is_err() || version.len() > 64 {
        return Err(invalid("manifest `version` must be a semantic version"));
    }
    let api_version = match map.get("apiVersion") {
        Some(Value::Number(number)) => number
            .as_u64()
            .ok_or_else(|| invalid("manifest `apiVersion` must be a positive integer"))?,
        Some(_) => return Err(invalid("manifest `apiVersion` must be a number")),
        None => return Err(invalid("manifest is missing `apiVersion`")),
    };
    if api_version != u64::from(API_VERSION) {
        return Err(AppError::new(
            ErrorCode::Unsupported,
            format!("plugin apiVersion {api_version} is not supported by this host"),
        )
        .detail("apiVersion", api_version)
        .detail("supported", API_VERSION));
    }
    let main = string_field(map, "main")?;
    validate_relative_path(&main)?;
    let renderer = optional_string(map, "renderer")?;
    if let Some(entry) = renderer.as_deref() {
        validate_relative_path(entry)?;
    }
    for path in std::iter::once(main.as_str()).chain(renderer.as_deref()) {
        if path.len() > 300
            || !matches!(
                path.rsplit_once('.')
                    .map(|(_, ext)| ext.to_ascii_lowercase())
                    .as_deref(),
                Some("js" | "mjs" | "cjs")
            )
        {
            return Err(invalid("plugin entry must be a JavaScript file"));
        }
    }
    if !map.contains_key("permissions") {
        return Err(invalid("required permissions array"));
    }
    let permissions = permission_list(map, "permissions")?;
    if permissions.contains(&"network".to_owned()) && map.get("networkDomains").is_some() {
        // The manifest never carries its own allow-list; it is granted by a
        // human at enable time (29 §4).
        return Err(
            invalid("manifest must not declare networkDomains").detail("field", "networkDomains")
        );
    }
    let contributes = match map.get("contributes") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(Value::Object(_)) => map
            .get("contributes")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new())),
        Some(_) => return Err(invalid("manifest `contributes` must be an object")),
    };
    validate_contributions(&contributes, &permissions)?;
    if optional_string(map, "description")?.is_some_and(|d| d.chars().count() > 2000) {
        return Err(invalid("description exceeds 2000 characters"));
    }
    let activation_events = map
        .get("activationEvents")
        .map(|events| parse_events(events, &contributes))
        .transpose()?;
    Ok(Manifest {
        id,
        name,
        version,
        api_version: API_VERSION,
        description: optional_string(map, "description")?.unwrap_or_default(),
        main,
        renderer,
        permissions,
        contributes,
        activation_events,
    })
}

pub(super) fn valid_contribution_id(id: &str) -> bool {
    id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}

fn parse_events(value: &Value, contributes: &Value) -> Result<Vec<String>, AppError> {
    let events = value
        .as_array()
        .filter(|list| list.len() <= 200)
        .ok_or_else(|| invalid("activationEvents must be an array of at most 200 events"))?;
    let mut result = Vec::new();
    for item in events {
        let event = item
            .as_str()
            .ok_or_else(|| invalid("activationEvents must contain strings"))?;
        if result.iter().any(|prior| prior == event) {
            return Err(invalid("activationEvents must be unique"));
        }
        if !matches!(event, "onPanel" | "onCommand" | "onWorkspaceOpen") {
            let (kind, id) = event
                .split_once(':')
                .ok_or_else(|| invalid("unknown activation event"))?;
            let has_id = |group: &str| -> Result<bool, AppError> {
                Ok(contribution_items(contributes, group)?
                    .iter()
                    .any(|row| row.get("id").and_then(Value::as_str) == Some(id)))
            };
            let valid = valid_contribution_id(id)
                && match kind {
                    "onPanel" => has_id("sidebar")? || has_id("inspector")?,
                    "onCommand" => has_id("commands")?,
                    "onEvent" => true,
                    _ => false,
                };
            if !valid {
                return Err(invalid(format!(
                    "unknown activation event or contribution {event}"
                )));
            }
        }
        result.push(event.to_owned());
    }
    Ok(result)
}

fn contribution_items<'a>(
    contributes: &'a Value,
    key: &str,
) -> Result<Vec<&'a Map<String, Value>>, AppError> {
    let Some(value) = contributes.get(key) else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err(invalid(format!("`contributes.{key}` must be an array")));
    };
    items
        .iter()
        .map(|item| {
            item.as_object()
                .ok_or_else(|| invalid(format!("`contributes.{key}` rows must be objects")))
        })
        .collect()
}

impl Manifest {
    /// The existing contributions snapshot also carries activation metadata.
    pub fn snapshot(&self) -> Value {
        let mut value = self.contributes.clone();
        if let Some(map) = value.as_object_mut() {
            map.remove("activationEvents");
            if let Some(events) = &self.activation_events {
                map.insert("activationEvents".into(), serde_json::json!(events));
            }
        }
        value
    }

    pub fn commands(&self) -> Result<Vec<CommandContribution>, AppError> {
        contribution_items(&self.contributes, "commands")?
            .into_iter()
            .map(|row| {
                Ok(CommandContribution {
                    id: string_field(row, "id")?,
                    title: string_field(row, "title")?,
                    permissions: if row.contains_key("permissions") {
                        Some(permission_list(row, "permissions")?)
                    } else {
                        None
                    },
                })
            })
            .collect()
    }

    pub fn editor(&self) -> Result<Vec<EditorContribution>, AppError> {
        contribution_items(&self.contributes, "editor")?
            .into_iter()
            .map(|row| {
                Ok(EditorContribution {
                    id: string_field(row, "id")?,
                    title: string_field(row, "title")?,
                    command: string_field(row, "command")?,
                    permissions: if row.contains_key("permissions") {
                        Some(permission_list(row, "permissions")?)
                    } else {
                        None
                    },
                })
            })
            .collect()
    }

    /// Sidebar rows, used for panel mounting and panel-scoped permissions.
    pub fn sidebar(&self) -> Result<Vec<PanelContribution>, AppError> {
        contribution_items(&self.contributes, "sidebar")?
            .into_iter()
            .map(|row| {
                Ok(PanelContribution {
                    id: string_field(row, "id")?,
                    title: string_field(row, "title")?,
                    entry: string_field(row, "entry")?,
                    permissions: if row.contains_key("permissions") {
                        Some(permission_list(row, "permissions")?)
                    } else {
                        None
                    },
                })
            })
            .collect()
    }

    pub fn inspector(&self) -> Result<Vec<PanelContribution>, AppError> {
        contribution_items(&self.contributes, "inspector")?
            .into_iter()
            .map(|row| {
                Ok(PanelContribution {
                    id: string_field(row, "id")?,
                    title: string_field(row, "title")?,
                    entry: string_field(row, "entry")?,
                    permissions: if row.contains_key("permissions") {
                        Some(permission_list(row, "permissions")?)
                    } else {
                        None
                    },
                })
            })
            .collect()
    }
}

/// Resolves one entry script inside `dir`, refusing symlinks, non-files and
/// anything above `max_bytes`.
pub fn resolve_entry(dir: &Path, relative: &str, max_bytes: u64) -> Result<PathBuf, AppError> {
    validate_relative_path(relative)?;
    let path = dir.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
    crate::storage::workspace::ensure_inside(dir, &path)
        .map_err(|e| AppError::new(ErrorCode::PathEscape, e.message()))?;
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
        AppError::new(
            ErrorCode::NotFound,
            format!("plugin entry {relative} is missing: {error}"),
        )
        .detail("entry", relative.to_owned())
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(AppError::new(
            ErrorCode::PathEscape,
            format!("plugin entry {relative} must be a regular file"),
        )
        .detail("entry", relative.to_owned()));
    }
    if metadata.len() > max_bytes {
        return Err(AppError::new(
            ErrorCode::LimitExceeded,
            format!("plugin entry {relative} exceeds {max_bytes} bytes"),
        )
        .detail("entry", relative.to_owned())
        .detail("bytes", metadata.len()));
    }
    Ok(path)
}

/// Reads and validates the manifest of an installed plugin folder.
pub fn load(dir: &Path) -> Result<InstalledPlugin, AppError> {
    let manifest_path = resolve_entry(dir, "manifest.json", MAX_MANIFEST_BYTES)?;
    let bytes = std::fs::read(&manifest_path).map_err(|error| {
        AppError::new(
            ErrorCode::NotFound,
            format!("manifest.json cannot be read: {error}"),
        )
    })?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        AppError::new(
            ErrorCode::InvalidArgument,
            format!("manifest.json is not valid JSON: {error}"),
        )
    })?;
    let manifest = parse_manifest(&value)?;
    let main_path = resolve_entry(dir, &manifest.main, MAX_MAIN_SCRIPT_BYTES)?;
    let renderer_path = match manifest.renderer.as_deref() {
        Some(entry) => Some(resolve_entry(dir, entry, MAX_MAIN_SCRIPT_BYTES)?),
        None => None,
    };
    Ok(InstalledPlugin {
        manifest,
        dir: dir.to_path_buf(),
        main_path,
        renderer_path,
    })
}

fn safe_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment.ends_with(['.', ' '])
        || segment
            .chars()
            .any(|c| c.is_control() || "<>:\"|?*".contains(c))
    {
        return false;
    }
    let base = segment
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_lowercase();
    !matches!(
        base.as_str(),
        "con" | "nul" | "prn" | "aux" | "conin$" | "conout$"
    ) && !(base.len() == 4
        && (base.starts_with("com") || base.starts_with("lpt"))
        && base.as_bytes()[3].is_ascii_digit())
}
fn allowed_keys(row: &Map<String, Value>, fields: &[&str]) -> Result<(), AppError> {
    if let Some(key) = row.keys().find(|key| !fields.contains(&key.as_str())) {
        return Err(invalid(format!("unknown plugin manifest field {key}")));
    }
    Ok(())
}
fn validate_contributions(value: &Value, declared: &[String]) -> Result<(), AppError> {
    let mut seen = std::collections::HashSet::new();
    for (kind, rows) in value
        .as_object()
        .ok_or_else(|| invalid("expected contributions"))?
    {
        let rows = rows
            .as_array()
            .ok_or_else(|| invalid("expected contribution array"))?;
        let fields: &[&str] = match kind.as_str() {
            "settings" if rows.len() <= 32 => &["id", "title", "type", "host"],
            "commands" => &["id", "title", "permissions"],
            "editor" => &["id", "title", "command", "permissions"],
            "sidebar" => &["id", "title", "icon", "entry", "scope", "permissions"],
            "inspector" => &["id", "title", "entry", "permissions"],
            _ => return Err(invalid("unknown contribution category")),
        };
        for row in rows {
            let row = row
                .as_object()
                .ok_or_else(|| invalid("invalid contribution"))?;
            allowed_keys(row, fields)?;
            let id = string_field(row, "id")?;
            let title = string_field(row, "title")?;
            if !valid_contribution_id(&id)
                || !seen.insert(id)
                || seen.len() > 200
                || title.trim().is_empty()
                || title.chars().count() > 200
            {
                return Err(invalid("invalid or duplicate contribution"));
            }
            if kind == "settings" {
                match string_field(row, "type")?.as_str() {
                    "text" | "boolean" if !row.contains_key("host") => {}
                    "secret" if declared.iter().any(|scope| scope == "network") => {
                        let host = string_field(row, "host")?;
                        let allowed = super::permissions::normalize_network_domains(Some(
                            std::slice::from_ref(&host),
                        ))?;
                        if host.starts_with("*.") || allowed.first() != Some(&host) {
                            return Err(invalid("expected a single lowercase token host"));
                        }
                    }
                    _ => {
                        return Err(invalid(
                            "invalid plugin setting or missing network permission",
                        ))
                    }
                }
                continue;
            }
            if kind == "editor" && !valid_contribution_id(&string_field(row, "command")?) {
                return Err(invalid("invalid editor command"));
            }
            if fields.contains(&"entry") {
                let entry = string_field(row, "entry")?;
                validate_relative_path(&entry)?;
                if entry.len() > 200
                    || !entry.as_bytes()[0].is_ascii_alphanumeric()
                    || !entry
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
                {
                    return Err(invalid("invalid panel entry"));
                }
            }
            if row
                .get("scope")
                .is_some_and(|s| s != "workspace" && s != "project")
                || row
                    .get("icon")
                    .is_some_and(|i| i.as_str().is_none_or(|s| s.chars().count() > 64))
            {
                return Err(invalid("invalid sidebar options"));
            }
            let requested = permission_list(row, "permissions")?;
            super::permissions::contribution_scopes(declared, Some(&requested))?;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_and_entry_paths_are_contained() {
        assert!(validate_plugin_id("org.researchos.reader-plus"));
        assert!(!validate_plugin_id("Reader"));
        assert!(!validate_plugin_id("../escape"));
        assert!(validate_relative_path("renderer.js").is_ok());
        for bad in ["../x", "/etc/passwd", "a//b", "a/./b", "a\\b"] {
            assert!(validate_relative_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn activation_events_are_validated_against_contributions() {
        let mut manifest = json!({
            "id": "lab", "name": "Lab", "version": "1.0.0",
            "apiVersion": 1, "main": "main.js", "permissions": [],
            "contributes": {
                "commands": [{"id": "run", "title": "Run"}],
                "sidebar": [{"id": "view", "title": "View", "entry": "renderer"}]
            }
        });
        for events in [
            json!([]),
            json!(["onPanel", "onCommand", "onWorkspaceOpen"]),
            json!(["onPanel:view", "onCommand:run", "onEvent:project.changed"]),
        ] {
            manifest["activationEvents"] = events;
            assert!(parse_manifest(&manifest).is_ok());
        }
        for events in [
            json!(null),
            json!(["onPanel:run"]),
            json!(["onCommand:missing"]),
            json!(["onEvent:"]),
            json!(["onPanel", "onPanel"]),
            json!(["*"]),
        ] {
            manifest["activationEvents"] = events;
            assert!(parse_manifest(&manifest).is_err(), "{manifest}");
        }
    }

    #[test]
    fn manifest_rejects_unknown_permissions_and_api_versions() {
        let base = json!({
            "id": "org.example.demo",
            "name": "Demo",
            "version": "1.0.0",
            "apiVersion": 1,
            "main": "main.js",
            "permissions": ["literature.read"]
        });
        assert!(parse_manifest(&base).is_ok());
        let mut wrong_api = base.clone();
        wrong_api["apiVersion"] = json!(2);
        assert_eq!(
            parse_manifest(&wrong_api).unwrap_err().code(),
            ErrorCode::Unsupported
        );
        let mut unknown = base;
        unknown["permissions"] = json!(["root.shell"]);
        assert_eq!(
            parse_manifest(&unknown).unwrap_err().code(),
            ErrorCode::InvalidArgument
        );
    }
}
