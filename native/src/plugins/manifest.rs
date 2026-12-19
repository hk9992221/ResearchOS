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
    if bytes.is_empty() || bytes.len() > 128 {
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
        if !out.contains(scope) {
            out.push(scope.clone());
        }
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
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(invalid("plugin entry path escapes the plugin folder"));
        }
    }
    Ok(())
}

pub fn parse_manifest(value: &Value) -> Result<Manifest, AppError> {
    let Value::Object(map) = value else {
        return Err(invalid("manifest.json must be an object"));
    };
    let id = string_field(map, "id")?;
    if !validate_plugin_id(&id) {
        return Err(invalid("manifest `id` must be a safe plugin id").detail("field", "id"));
    }
    let name = string_field(map, "name")?;
    if name.trim().is_empty() || name.chars().count() > 200 {
        return Err(invalid("manifest `name` must be 1..200 characters"));
    }
    let version = string_field(map, "version")?;
    if version.trim().is_empty() || version.len() > 64 {
        return Err(invalid(
            "manifest `version` must be a short non-empty string",
        ));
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
    })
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
            ErrorCode::WorkspaceCorrupt,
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
