//! Plugin private key/value storage (`plugin_kv` in `global.db`).
//!
//! Every statement is keyed by the host-injected plugin id, so a plugin can
//! never read, overwrite, list or clear another namespace. Key format, value
//! size, total quota and key count are enforced with the same limits as
//! `packages/core/src/modules/plugins/storage.ts`, and the quota check plus the
//! upsert run inside one transaction.

use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde_json::{Map, Value};

use crate::contracts::{AppError, ErrorCode, WorkspaceId};
use crate::storage::clock::{format_timestamp, now_ms};
use crate::storage::{DatabaseKind, StorageCode, StorageError, WorkspaceSession};

use super::store::{sql_error, storage_error};

pub const KEY_MAX_LENGTH: usize = 256;
pub const MAX_VALUE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 100 * 1024 * 1024;
pub const MAX_KEYS: i64 = 50_000;
pub const LIST_DEFAULT_LIMIT: i64 = 100;
pub const LIST_MAX_LIMIT: i64 = 500;

fn invalid(message: impl Into<String>, field: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message).detail("field", field.to_owned())
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= KEY_MAX_LENGTH
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

/// `global`, or `project:<id>`. Project records are checked again under the DB lock.
pub fn scope_key(project_id: Option<&Value>) -> Result<String, AppError> {
    match project_id {
        None => Ok("global".to_owned()),
        Some(Value::String(value)) if !value.is_empty() => {
            if value.len() > 128 {
                return Err(invalid("projectId exceeds 128 characters", "projectId"));
            }
            Ok(format!("project:{value}"))
        }
        Some(_) => Err(invalid("projectId must be a non-empty string", "projectId")),
    }
}

fn string_param<'a>(params: &'a Map<String, Value>, key: &str) -> Result<&'a str, AppError> {
    match params.get(key) {
        Some(Value::String(value)) => Ok(value),
        _ => Err(invalid(format!("{key} must be a string"), key)),
    }
}

fn required_key(params: &Map<String, Value>) -> Result<String, AppError> {
    let key = string_param(params, "key")?;
    if !valid_key(key) {
        return Err(invalid(
            format!("key must be 1..{KEY_MAX_LENGTH} characters of [a-zA-Z0-9._:-]"),
            "key",
        ));
    }
    Ok(key.to_owned())
}

/// Escapes LIKE wildcards so a prefix matches literally, matching
/// `ESCAPE '\\'` in the statement below.
fn escape_like_prefix(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len());
    for character in prefix.chars() {
        if matches!(character, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(character);
    }
    out
}

pub struct PluginStorage {
    session: Arc<WorkspaceSession>,
}

impl PluginStorage {
    pub fn new(session: Arc<WorkspaceSession>) -> Self {
        Self { session }
    }

    fn with_global<T>(
        &self,
        workspace: &WorkspaceId,
        scope: &str,
        writing: bool,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T, StorageError>,
    ) -> Result<T, AppError> {
        let handle = self
            .session
            .handle(workspace, DatabaseKind::Global)
            .map_err(storage_error)?;
        // Keep the status lookup and the actual KV operation under the same
        // connection lock, so an archive event cannot slip between the two.
        handle
            .with(|db| {
                if let Some(project) = scope.strip_prefix("project:") {
                    let status = db
                        .query_row("SELECT status FROM projects WHERE id=?", [project], |row| {
                            row.get::<_, String>(0)
                        })
                        .optional()
                        .map_err(sql_error)?;
                    match status.as_deref() {
                        None => return Ok(Err(AppError::new(ErrorCode::NotFound, "项目不存在"))),
                        Some("archived") if writing => {
                            return Ok(Err(AppError::new(
                                ErrorCode::ArchivedReadOnly,
                                "项目已归档，只能查看",
                            )))
                        }
                        _ => {}
                    }
                }
                Ok(f(db).map_err(storage_error))
            })
            .map_err(storage_error)?
    }

    pub(super) fn require_writable_project(
        &self,
        workspace: &WorkspaceId,
        project: &str,
    ) -> Result<(), AppError> {
        self.with_global(workspace, &format!("project:{project}"), true, |_| Ok(()))
    }

    pub fn get(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let key = required_key(params)?;
        let scope = scope_key(params.get("projectId"))?;
        let row = self.with_global(workspace, &scope, false, |conn| {
            let mut statement = conn
                .prepare(
                    "SELECT value_json, updated_at FROM plugin_kv \
                     WHERE plugin_id = ?1 AND scope_key = ?2 AND key = ?3",
                )
                .map_err(sql_error)?;
            let mut rows = statement
                .query(rusqlite::params![plugin_id, scope, key])
                .map_err(sql_error)?;
            match rows.next().map_err(sql_error)? {
                Some(row) => {
                    let json: String = row.get(0).map_err(sql_error)?;
                    let updated_at: String = row.get(1).map_err(sql_error)?;
                    Ok(Some((json, updated_at)))
                }
                None => Ok(None),
            }
        })?;
        let mut map = Map::new();
        match row {
            Some((json, updated_at)) => {
                map.insert("found".into(), Value::Bool(true));
                map.insert(
                    "value".into(),
                    serde_json::from_str(&json).unwrap_or(Value::Null),
                );
                map.insert("updatedAt".into(), Value::String(updated_at));
            }
            None => {
                map.insert("found".into(), Value::Bool(false));
            }
        }
        Ok(Value::Object(map))
    }

    pub fn set(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let key = required_key(params)?;
        let scope = scope_key(params.get("projectId"))?;
        let value = params.get("value").ok_or_else(|| {
            invalid(
                "value is required; use storage.delete(key) to remove a key",
                "value",
            )
        })?;
        let json = serde_json::to_string(value).map_err(|error| {
            invalid(format!("value is not JSON-serializable: {error}"), "value")
        })?;
        let byte_size = json.len() as i64;
        if byte_size as usize > MAX_VALUE_BYTES {
            return Err(invalid(
                format!("value exceeds the {MAX_VALUE_BYTES} byte per-key limit"),
                "value",
            ));
        }
        let updated_at = format_timestamp(now_ms());
        let (stored_bytes, stored_at) = self.with_global(workspace, &scope, true, |conn| {
            let tx = conn.unchecked_transaction().map_err(sql_error)?;
            let existing: Option<i64> = {
                let mut statement = tx
                    .prepare(
                        "SELECT byte_size FROM plugin_kv \
                         WHERE plugin_id = ?1 AND scope_key = ?2 AND key = ?3",
                    )
                    .map_err(sql_error)?;
                let mut rows = statement
                    .query(rusqlite::params![plugin_id, scope, key])
                    .map_err(sql_error)?;
                match rows.next().map_err(sql_error)? {
                    Some(row) => Some(row.get(0).map_err(sql_error)?),
                    None => None,
                }
            };
            let (total, count): (i64, i64) = tx
                .query_row(
                    "SELECT COALESCE(SUM(byte_size), 0), COUNT(*) FROM plugin_kv WHERE plugin_id = ?1",
                    [plugin_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(sql_error)?;
            if existing.is_none() && count >= MAX_KEYS {
                return Err(StorageError::new(
                    StorageCode::Conflict,
                    format!("plugin storage quota exceeded: a plugin may hold at most {MAX_KEYS} keys"),
                ));
            }
            let projected = total - existing.unwrap_or(0) + byte_size;
            if projected > MAX_TOTAL_BYTES as i64 {
                return Err(StorageError::new(
                    StorageCode::Conflict,
                    format!(
                        "plugin storage quota exceeded: {MAX_TOTAL_BYTES} bytes per plugin (projected {projected})"
                    ),
                ));
            }
            tx.execute(
                "INSERT INTO plugin_kv(plugin_id, scope_key, key, value_json, byte_size, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(plugin_id, scope_key, key) DO UPDATE SET \
                 value_json = excluded.value_json, byte_size = excluded.byte_size, updated_at = excluded.updated_at",
                rusqlite::params![plugin_id, scope, key, json, byte_size, updated_at],
            )
            .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            Ok((byte_size, updated_at.clone()))
        })?;
        let mut map = Map::new();
        map.insert("byteSize".into(), Value::from(stored_bytes));
        map.insert("updatedAt".into(), Value::String(stored_at));
        Ok(Value::Object(map))
    }

    pub fn delete(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let key = required_key(params)?;
        let scope = scope_key(params.get("projectId"))?;
        let deleted = self.with_global(workspace, &scope, true, |conn| {
            conn.execute(
                "DELETE FROM plugin_kv WHERE plugin_id = ?1 AND scope_key = ?2 AND key = ?3",
                rusqlite::params![plugin_id, scope, key],
            )
            .map_err(sql_error)
            .map(|changes| changes > 0)
        })?;
        let mut map = Map::new();
        map.insert("deleted".into(), Value::Bool(deleted));
        Ok(Value::Object(map))
    }

    pub fn list(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let scope = scope_key(params.get("projectId"))?;
        let limit = match params.get("limit") {
            None | Some(Value::Null) => LIST_DEFAULT_LIMIT,
            Some(Value::Number(number)) => {
                let value = number.as_i64().unwrap_or(-1);
                if !(1..=LIST_MAX_LIMIT).contains(&value) {
                    return Err(invalid(
                        format!("limit must be an integer between 1 and {LIST_MAX_LIMIT}"),
                        "limit",
                    ));
                }
                value
            }
            Some(_) => {
                return Err(invalid(
                    format!("limit must be an integer between 1 and {LIST_MAX_LIMIT}"),
                    "limit",
                ))
            }
        };
        let cursor = match params.get("cursor") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
            Some(_) => return Err(invalid("cursor must be a non-empty string", "cursor")),
        };
        let prefix = match params.get("prefix") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => Some(value.clone()),
            Some(_) => return Err(invalid("prefix must be a string", "prefix")),
        };
        let rows = self.with_global(workspace, &scope, false, |conn| {
            let mut conditions = vec!["plugin_id = ?1", "scope_key = ?2"];
            let mut values: Vec<rusqlite::types::Value> = vec![
                rusqlite::types::Value::Text(plugin_id.to_owned()),
                rusqlite::types::Value::Text(scope.clone()),
            ];
            if let Some(cursor) = &cursor {
                conditions.push("key > ?");
                values.push(rusqlite::types::Value::Text(cursor.clone()));
            }
            if let Some(prefix) = &prefix {
                if !prefix.is_empty() {
                    conditions.push("key LIKE ? ESCAPE '\\'");
                    values.push(rusqlite::types::Value::Text(format!(
                        "{}%",
                        escape_like_prefix(prefix)
                    )));
                }
            }
            let sql = format!(
                "SELECT key, byte_size, updated_at FROM plugin_kv WHERE {} \
                 ORDER BY key COLLATE BINARY ASC LIMIT {}",
                conditions.join(" AND "),
                limit + 1
            );
            let mut statement = conn.prepare(&sql).map_err(sql_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?;
            Ok(rows)
        })?;
        let has_more = rows.len() as i64 > limit;
        let page: Vec<_> = rows.into_iter().take(limit as usize).collect();
        let mut keys = Vec::with_capacity(page.len());
        let mut next_cursor: Option<String> = None;
        for (key, byte_size, updated_at) in page {
            let mut item = Map::new();
            item.insert("key".into(), Value::String(key.clone()));
            item.insert("byteSize".into(), Value::from(byte_size));
            item.insert("updatedAt".into(), Value::String(updated_at));
            keys.push(Value::Object(item));
            next_cursor = Some(key);
        }
        let mut map = Map::new();
        map.insert("keys".into(), Value::Array(keys));
        if has_more {
            if let Some(cursor) = next_cursor {
                map.insert("nextCursor".into(), Value::String(cursor));
            }
        }
        Ok(Value::Object(map))
    }

    pub fn clear(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let scope = scope_key(params.get("projectId"))?;
        let deleted = self.with_global(workspace, &scope, true, |conn| {
            conn.execute(
                "DELETE FROM plugin_kv WHERE plugin_id = ?1 AND scope_key = ?2",
                rusqlite::params![plugin_id, scope],
            )
            .map_err(sql_error)
            .map(|changes| changes as i64)
        })?;
        let mut map = Map::new();
        map.insert("deletedCount".into(), Value::from(deleted));
        Ok(Value::Object(map))
    }
}

/// Keeps `app_error_from_storage` naming used by tests readable.
pub fn error_from_storage(error: StorageError) -> AppError {
    storage_error(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_bounded_and_quota_checked() {
        assert!(valid_key("draft:1"));
        assert!(!valid_key(""));
        assert!(!valid_key("has space"));
        assert!(!valid_key(&"a".repeat(257)));
        assert_eq!(scope_key(None).unwrap(), "global");
        assert_eq!(
            scope_key(Some(&Value::String("p1".into()))).unwrap(),
            "project:p1"
        );
        assert!(scope_key(Some(&Value::String(String::new()))).is_err());
        assert_eq!(escape_like_prefix("a%b_c\\"), "a\\%b\\_c\\\\");
    }
}
