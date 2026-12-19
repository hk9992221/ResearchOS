//! `plugins.commands.list`: the host-owned command table.
//!
//! Same rule as `packages/core/src/modules/plugins/commands.ts`: a contribution
//! is active only while the plugin is enabled, and only while every scope the
//! contribution asks for is still granted. Nothing is cached here — the table
//! is recomputed from the persisted rows, so revoking a scope removes the
//! dependent commands on the very next call.

use serde_json::{Map, Value};

use crate::contracts::{AppError, ErrorCode};

use super::permissions::{contribution_scopes, scopes_satisfied};
use super::store::PluginRecord;

struct RegisteredCommand {
    id: String,
    title: String,
    plugin_id: String,
    required: Vec<String>,
}

fn rows<'a>(contributions: &'a Value, key: &str) -> Result<Vec<&'a Map<String, Value>>, AppError> {
    let Some(value) = contributions.get(key) else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err(AppError::new(
            ErrorCode::WorkspaceCorrupt,
            format!("plugin contributions `{key}` must be an array"),
        ));
    };
    items
        .iter()
        .map(|item| {
            item.as_object().ok_or_else(|| {
                AppError::new(
                    ErrorCode::WorkspaceCorrupt,
                    format!("plugin contributions `{key}` rows must be objects"),
                )
            })
        })
        .collect()
}

fn text(row: &Map<String, Value>, key: &str) -> Result<String, AppError> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::WorkspaceCorrupt,
                format!("plugin contribution row is missing `{key}`"),
            )
        })
}

fn explicit_scopes(row: &Map<String, Value>) -> Option<Vec<String>> {
    row.get("permissions")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn register(record: &PluginRecord, out: &mut Vec<RegisteredCommand>) -> Result<(), AppError> {
    let declared = &record.permissions;
    for command in rows(&record.contributions, "commands")? {
        let required = contribution_scopes(declared, explicit_scopes(command).as_deref())?;
        out.push(RegisteredCommand {
            id: text(command, "id")?,
            title: text(command, "title")?,
            plugin_id: record.id.clone(),
            required,
        });
    }
    for editor in rows(&record.contributions, "editor")? {
        let command_id = text(editor, "command")?;
        // Editor entries execute an existing command; registering the same id
        // twice would make `plugins.commands.list` ambiguous.
        if out.iter().any(|existing| existing.id == command_id) {
            continue;
        }
        let required = contribution_scopes(declared, explicit_scopes(editor).as_deref())?;
        out.push(RegisteredCommand {
            id: command_id,
            title: text(editor, "title")?,
            plugin_id: record.id.clone(),
            required,
        });
    }
    Ok(())
}

/// Active commands, sorted by id, for every enabled plugin with its grants.
pub fn list(records: &[PluginRecord]) -> Result<Vec<Value>, AppError> {
    let mut registered: Vec<RegisteredCommand> = Vec::new();
    for record in records {
        if !record.enabled {
            continue;
        }
        register(record, &mut registered)?;
    }
    let mut active: Vec<Value> = registered
        .into_iter()
        .filter(|command| {
            scopes_satisfied(&command.required, &granted_for(records, &command.plugin_id))
        })
        .map(|command| {
            let mut map = Map::new();
            map.insert("id".into(), Value::String(command.id));
            map.insert("title".into(), Value::String(command.title));
            map.insert("pluginId".into(), Value::String(command.plugin_id));
            Value::Object(map)
        })
        .collect();
    active.sort_by(|left, right| {
        let left = left.get("id").and_then(Value::as_str).unwrap_or_default();
        let right = right.get("id").and_then(Value::as_str).unwrap_or_default();
        left.cmp(right)
    });
    Ok(active)
}

fn granted_for(records: &[PluginRecord], plugin_id: &str) -> Vec<String> {
    records
        .iter()
        .find(|record| record.id == plugin_id)
        .map(|record| record.granted.clone())
        .unwrap_or_default()
}
