//! Persistence for installed plugins (global `plugins` table).
//!
//! Every statement goes through A1's [`WorkspaceSession`] handle for
//! `global.db`; this module never opens a database, applies a migration or
//! invents a second schema. Column layout and defaults mirror
//! `packages/core/src/modules/plugins/store.ts`.

use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::Row;
use serde_json::{Map, Value};

use crate::contracts::{AppError, ErrorCode, WorkspaceId};
use crate::storage::clock::{format_timestamp, now_ms};
use crate::storage::{DatabaseKind, DbHandle, StorageError, WorkspaceSession};

/// One row of `plugins`, decoded exactly as the renderer's `PluginInfo` needs.
#[derive(Clone, Debug)]
pub struct PluginRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: u32,
    pub description: String,
    pub path: String,
    pub enabled: bool,
    pub permissions: Vec<String>,
    pub granted: Vec<String>,
    pub network_domains: Vec<String>,
    pub contributions: Value,
    pub warnings: Vec<String>,
    pub last_error: Option<String>,
    pub installed_at: String,
    pub updated_at: String,
    pub source_type: String,
    pub source_url: String,
    pub registry_id: String,
    pub auto_update: bool,
    pub available_version: Option<String>,
    pub update_requires_approval: bool,
    pub last_checked_at: Option<String>,
    pub renderer: Option<String>,
}

/// `storage::StorageError` → the shared error taxonomy. Storage codes carry
/// meaning the renderer already understands, so they are mapped, not flattened.
pub fn storage_error(error: StorageError) -> AppError {
    use crate::storage::StorageCode;
    let code = match error.code() {
        StorageCode::NotWorkspace => ErrorCode::NotWorkspace,
        StorageCode::NotFound => ErrorCode::NotFound,
        StorageCode::Conflict => ErrorCode::Conflict,
        StorageCode::SchemaTooNew => ErrorCode::SchemaTooNew,
        StorageCode::MigrationTampered => ErrorCode::MigrationTampered,
        StorageCode::WorkspaceCorrupt => ErrorCode::WorkspaceCorrupt,
        StorageCode::InvalidSettingKey => ErrorCode::InvalidArgument,
        StorageCode::Internal => ErrorCode::Internal,
    };
    AppError::new(code, error.message().to_owned())
}

pub fn sql_error(error: rusqlite::Error) -> StorageError {
    StorageError::new(
        crate::storage::StorageCode::Internal,
        format!("plugin storage query failed: {error}"),
    )
}

fn column_text(row: &Row<'_>, index: usize) -> Result<String, rusqlite::Error> {
    match row.get::<_, Option<String>>(index)? {
        Some(value) => Ok(value),
        None => Ok(String::new()),
    }
}

fn string_list(text: &str) -> Vec<String> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(items)) => items
            .into_iter()
            .filter_map(|item| match item {
                Value::String(value) => Some(value),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn optional_text(row: &Row<'_>, index: usize) -> Result<Option<String>, rusqlite::Error> {
    row.get(index)
}

const COLUMNS: &str =
    "id, name, version, api_version, description, path, enabled, permissions_json, \
granted_json, network_domains_json, contributions_json, warnings_json, last_error, installed_at, \
updated_at, source_type, source_url, registry_id, auto_update, available_version, \
update_requires_approval, last_checked_at, renderer";

fn decode(row: &Row<'_>) -> Result<PluginRecord, rusqlite::Error> {
    let api_version: i64 = row.get(3)?;
    let enabled: i64 = row.get(6)?;
    let auto_update: i64 = row.get(18)?;
    let update_requires_approval: i64 = row.get(20)?;
    let contributions_json = column_text(row, 10)?;
    let contributions = serde_json::from_str::<Value>(&contributions_json)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Map::new()));
    Ok(PluginRecord {
        id: column_text(row, 0)?,
        name: column_text(row, 1)?,
        version: column_text(row, 2)?,
        api_version: api_version.max(0) as u32,
        description: column_text(row, 4)?,
        path: column_text(row, 5)?,
        enabled: enabled != 0,
        permissions: string_list(&column_text(row, 7)?),
        granted: string_list(&column_text(row, 8)?),
        network_domains: string_list(&column_text(row, 9)?),
        contributions,
        warnings: string_list(&column_text(row, 11)?),
        last_error: optional_text(row, 12)?,
        installed_at: column_text(row, 13)?,
        updated_at: column_text(row, 14)?,
        source_type: column_text(row, 15)?,
        source_url: column_text(row, 16)?,
        registry_id: column_text(row, 17)?,
        auto_update: auto_update != 0,
        available_version: optional_text(row, 19)?,
        update_requires_approval: update_requires_approval != 0,
        last_checked_at: optional_text(row, 21)?,
        renderer: optional_text(row, 22)?,
    })
}

/// `{...}` for one row: the `PluginInfo` shape from
/// `packages/shared/src/plugin-api.ts`.
pub fn to_info(record: &PluginRecord) -> Value {
    let mut contributions = Map::new();
    for key in ["commands", "sidebar", "inspector", "editor"] {
        let list = record
            .contributions
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        contributions.insert(key.to_owned(), Value::Array(list));
    }
    if let Some(settings) = record
        .contributions
        .get("settings")
        .filter(|v| v.is_array())
    {
        contributions.insert("settings".into(), settings.clone());
    }
    let mut map = Map::new();
    map.insert("id".into(), Value::String(record.id.clone()));
    map.insert("name".into(), Value::String(record.name.clone()));
    map.insert("version".into(), Value::String(record.version.clone()));
    map.insert("apiVersion".into(), Value::from(record.api_version));
    map.insert(
        "description".into(),
        Value::String(record.description.clone()),
    );
    map.insert("enabled".into(), Value::Bool(record.enabled));
    map.insert("path".into(), Value::String(record.path.clone()));
    map.insert(
        "installedAt".into(),
        Value::String(record.installed_at.clone()),
    );
    map.insert("updatedAt".into(), Value::String(record.updated_at.clone()));
    map.insert(
        "sourceType".into(),
        Value::String(record.source_type.clone()),
    );
    map.insert("sourceUrl".into(), Value::String(record.source_url.clone()));
    map.insert(
        "registryId".into(),
        Value::String(record.registry_id.clone()),
    );
    map.insert("autoUpdate".into(), Value::Bool(record.auto_update));
    map.insert(
        "availableVersion".into(),
        record
            .available_version
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    map.insert(
        "updateRequiresApproval".into(),
        Value::Bool(record.update_requires_approval),
    );
    map.insert(
        "lastCheckedAt".into(),
        record
            .last_checked_at
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    map.insert(
        "renderer".into(),
        record
            .renderer
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    map.insert("permissions".into(), json_strings(&record.permissions));
    map.insert("granted".into(), json_strings(&record.granted));
    map.insert(
        "networkDomains".into(),
        json_strings(&record.network_domains),
    );
    map.insert("contributions".into(), Value::Object(contributions));
    map.insert("warnings".into(), json_strings(&record.warnings));
    map.insert(
        "lastError".into(),
        record
            .last_error
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    Value::Object(map)
}

fn json_strings(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::String).collect())
}

pub struct PluginStore {
    pub(super) session: Arc<WorkspaceSession>,
}

impl PluginStore {
    pub fn new(session: Arc<WorkspaceSession>) -> Self {
        Self { session }
    }

    pub(super) fn global(&self, workspace: &WorkspaceId) -> Result<Arc<DbHandle>, AppError> {
        self.session
            .handle(workspace, DatabaseKind::Global)
            .map_err(storage_error)
    }

    pub fn list(&self, workspace: &WorkspaceId) -> Result<Vec<PluginRecord>, AppError> {
        let handle = self.global(workspace)?;
        handle
            .with(|conn| {
                let sql =
                    format!("SELECT {COLUMNS} FROM plugins ORDER BY installed_at ASC, id ASC");
                let mut statement = conn.prepare(&sql).map_err(sql_error)?;
                let rows = statement
                    .query_map([], decode)
                    .map_err(sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql_error)?;
                Ok(rows)
            })
            .map_err(storage_error)
    }

    pub fn get(&self, workspace: &WorkspaceId, plugin_id: &str) -> Result<PluginRecord, AppError> {
        let handle = self.global(workspace)?;
        let record = handle
            .with(|conn| {
                let sql = format!("SELECT {COLUMNS} FROM plugins WHERE id = ?1");
                let mut statement = conn.prepare(&sql).map_err(sql_error)?;
                let mut rows = statement.query([plugin_id]).map_err(sql_error)?;
                match rows.next().map_err(sql_error)? {
                    Some(row) => Ok(Some(decode(row).map_err(sql_error)?)),
                    None => Ok(None),
                }
            })
            .map_err(storage_error)?;
        record.ok_or_else(|| {
            AppError::new(
                ErrorCode::NotFound,
                format!("plugin {plugin_id} is not installed"),
            )
            .detail("pluginId", plugin_id.to_owned())
        })
    }

    /// Workspace `<root>/plugins`.
    pub fn plugins_root(&self) -> Result<PathBuf, AppError> {
        let root = self
            .session
            .root()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "no workspace is open"))?;
        let path = root.join("plugins");
        crate::storage::workspace::ensure_inside(&root, &path).map_err(storage_error)?;
        Ok(path)
    }

    /// Folder of one installed plugin, refusing a row that points outside
    /// `<root>/plugins`.
    pub fn plugin_dir(&self, plugin_id: &str, record: &PluginRecord) -> Result<PathBuf, AppError> {
        if !super::manifest::validate_plugin_id(plugin_id) {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "invalid plugin id",
            ));
        }
        let plugins_root = self.plugins_root()?;
        let relative = if record.path.trim().is_empty() {
            format!("plugins/{plugin_id}")
        } else {
            record.path.clone()
        };
        let expected = format!("plugins/{plugin_id}");
        if relative != expected {
            return Err(AppError::new(
                ErrorCode::PathEscape,
                format!("plugin {plugin_id} row points at {relative}, not {expected}"),
            ));
        }
        let path = plugins_root.join(plugin_id);
        crate::storage::workspace::ensure_inside(&plugins_root, &path).map_err(storage_error)?;
        Ok(path)
    }

    pub fn activation(
        &self,
        workspace: &WorkspaceId,
        record: &PluginRecord,
    ) -> Result<super::activation::Policy, AppError> {
        super::activation::Policy::load(&self.session, workspace, &record.id, &record.contributions)
    }

    pub fn set_activation(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        setting: &str,
    ) -> Result<(), AppError> {
        self.save_setting(workspace, &super::activation::key(plugin_id), setting)
    }

    pub(super) fn save_setting(
        &self,
        workspace: &WorkspaceId,
        key: &str,
        setting: &str,
    ) -> Result<(), AppError> {
        let handle = self.global(workspace)?;
        handle.with(|conn| {
            conn.execute(
                "INSERT INTO settings(key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
                rusqlite::params![key, setting, format_timestamp(now_ms())],
            ).map_err(sql_error)?;
            Ok(())
        }).map_err(storage_error)
    }

    // Removing activationEvents must not convert an unapproved, on-demand
    // installation into a legacy background plugin on update or hot reload.
    pub(super) fn preserve_activation(
        &self,
        workspace: &WorkspaceId,
        previous: &PluginRecord,
        manifest: &super::manifest::Manifest,
    ) -> Result<bool, AppError> {
        if previous.contributions.get("activationEvents").is_some()
            && manifest.activation_events.is_none()
        {
            let policy = self.activation(workspace, previous)?;
            if policy.mode == "developer" && !policy.background {
                self.set_activation(workspace, &previous.id, "onDemand")?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    // Removing the package also removes its background consent. A new install
    // with the same id must start with a fresh decision.
    pub(super) fn remove(&self, workspace: &WorkspaceId, id: &str) -> Result<(), AppError> {
        let key = super::activation::key(id);
        self.global(workspace)?
            .with(|db| {
                let tx = db.unchecked_transaction().map_err(sql_error)?;
                let deleted = tx
                    .execute("DELETE FROM plugins WHERE id=?", [id])
                    .map_err(sql_error)?;
                if deleted != 1 {
                    return Err(StorageError::new(
                        crate::storage::StorageCode::Conflict,
                        "plugin registration changed during uninstall",
                    ));
                }
                tx.execute(
                    "DELETE FROM settings WHERE key IN (?, ?)",
                    [key, super::settings::key(id)],
                )
                .map_err(sql_error)?;
                tx.commit().map_err(sql_error)
            })
            .map_err(storage_error)
    }

    pub fn set_enabled(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        enabled: bool,
        last_error: Option<&str>,
    ) -> Result<(), AppError> {
        let handle = self.global(workspace)?;
        let now = format_timestamp(now_ms());
        handle
            .with(|conn| {
                let changed = conn
                    .execute(
                        "UPDATE plugins SET enabled = ?2, last_error = ?3, updated_at = ?4 WHERE id = ?1",
                        rusqlite::params![plugin_id, if enabled { 1i64 } else { 0i64 }, last_error, now],
                    )
                    .map_err(sql_error)?;
                if changed == 0 {
                    return Err(StorageError::new(
                        crate::storage::StorageCode::NotFound,
                        format!("plugin {plugin_id} is not installed"),
                    ));
                }
                Ok(())
            })
            .map_err(storage_error)
    }

    pub fn set_grants(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        granted: &[String],
        network_domains: &[String],
    ) -> Result<(), AppError> {
        let handle = self.global(workspace)?;
        let now = format_timestamp(now_ms());
        let granted_json = serde_json::to_string(granted).unwrap_or_else(|_| "[]".to_owned());
        let domains_json =
            serde_json::to_string(network_domains).unwrap_or_else(|_| "[]".to_owned());
        handle
            .with(|conn| {
                let changed = conn
                    .execute(
                        "UPDATE plugins SET granted_json = ?2, network_domains_json = ?3, updated_at = ?4 WHERE id = ?1",
                        rusqlite::params![plugin_id, granted_json, domains_json, now],
                    )
                    .map_err(sql_error)?;
                if changed == 0 {
                    return Err(StorageError::new(
                        crate::storage::StorageCode::NotFound,
                        format!("plugin {plugin_id} is not installed"),
                    ));
                }
                Ok(())
            })
            .map_err(storage_error)
    }

    pub fn set_renderer(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        renderer: Option<&str>,
    ) -> Result<(), AppError> {
        let handle = self.global(workspace)?;
        let now = format_timestamp(now_ms());
        handle
            .with(|conn| {
                conn.execute(
                    "UPDATE plugins SET renderer = ?2, updated_at = ?3 WHERE id = ?1",
                    rusqlite::params![plugin_id, renderer, now],
                )
                .map_err(sql_error)
                .map(|_| ())
            })
            .map_err(storage_error)
    }

    /// Writes the runtime state: `last_error`, `warnings` and the contributions
    /// refreshed from the manifest on enable.
    pub fn set_runtime_state(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        last_error: Option<&str>,
        contributions: Option<&Value>,
        warnings: Option<&[String]>,
    ) -> Result<(), AppError> {
        let handle = self.global(workspace)?;
        let now = format_timestamp(now_ms());
        let contributions_json = contributions
            .map(|value| serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned()));
        let warnings_json =
            warnings.map(|items| serde_json::to_string(items).unwrap_or_else(|_| "[]".to_owned()));
        handle
            .with(|conn| {
                let mut sql = String::from("UPDATE plugins SET last_error = ?2, updated_at = ?3");
                let mut params: Vec<&dyn rusqlite::ToSql> = vec![&plugin_id, &last_error, &now];
                if let Some(json) = &contributions_json {
                    sql.push_str(", contributions_json = ?4");
                    params.push(json);
                }
                if let Some(json) = &warnings_json {
                    sql.push_str(if contributions_json.is_some() {
                        ", warnings_json = ?5"
                    } else {
                        ", warnings_json = ?4"
                    });
                    params.push(json);
                }
                sql.push_str(" WHERE id = ?1");
                let changed = conn.execute(&sql, params.as_slice()).map_err(sql_error)?;
                if changed == 0 {
                    return Err(StorageError::new(
                        crate::storage::StorageCode::NotFound,
                        format!("plugin {plugin_id} is not installed"),
                    ));
                }
                Ok(())
            })
            .map_err(storage_error)
    }
}
impl PluginStore {
    pub(super) fn save(
        &self,
        workspace: &WorkspaceId,
        r: &PluginRecord,
        new: bool,
    ) -> Result<(), AppError> {
        let values = rusqlite::params![
            r.id,
            r.name,
            r.version,
            r.api_version,
            r.description,
            r.path,
            r.enabled,
            serde_json::json!(r.permissions).to_string(),
            serde_json::json!(r.granted).to_string(),
            serde_json::json!(r.network_domains).to_string(),
            r.contributions.to_string(),
            serde_json::json!(r.warnings).to_string(),
            r.last_error,
            r.installed_at,
            r.updated_at,
            r.source_type,
            r.source_url,
            r.registry_id,
            r.auto_update,
            r.available_version,
            r.update_requires_approval,
            r.last_checked_at,
            r.renderer
        ];
        let sql = if new {
            format!("INSERT INTO plugins({COLUMNS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)")
        } else {
            // Replacing the row with DELETE + INSERT would erase plugin_kv by cascade.
            String::from("UPDATE plugins SET name=?2,version=?3,api_version=?4,description=?5,path=?6,
             enabled=?7,permissions_json=?8,granted_json=?9,network_domains_json=?10,contributions_json=?11,
             warnings_json=?12,last_error=?13,installed_at=?14,updated_at=?15,source_type=?16,source_url=?17,
             registry_id=?18,auto_update=?19,available_version=?20,update_requires_approval=?21,
             last_checked_at=?22,renderer=?23 WHERE id=?1")
        };
        self.execute(workspace, &sql, values)
    }
    pub(super) fn execute(
        &self,
        workspace: &WorkspaceId,
        sql: &str,
        params: &[&dyn rusqlite::ToSql],
    ) -> Result<(), AppError> {
        let changed = self
            .global(workspace)?
            .with(|c| c.execute(sql, params).map_err(sql_error))
            .map_err(storage_error)?;
        if changed != 1 {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "plugin registration changed during operation",
            ));
        }
        Ok(())
    }
}
