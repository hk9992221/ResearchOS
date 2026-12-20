//! Host-owned plugin preferences. Workspace storage contains public values and
//! opaque references only. The keyring is never read while holding a DB lock.
use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::contracts::{AppError, ErrorCode, WorkspaceId};
use crate::services::credentials::{secrets, KeyringEntry, SecretStore};
use crate::storage::sha256::hex_digest;

use super::store::{storage_error, PluginRecord, PluginStore};

pub(super) fn key(id: &str) -> String {
    format!("plugins.preferences.p{}", hex_digest(id.as_bytes()))
}

#[derive(Default, Deserialize, Serialize)]
struct Saved {
    values: Map<String, Value>,
    bindings: BTreeMap<String, Binding>,
}

#[derive(Deserialize, Serialize)]
struct Binding {
    host: String,
    nonce: String,
}

impl Binding {
    fn entry(&self, root: &str, plugin: &str, id: &str) -> KeyringEntry {
        let scope = json!([root, plugin, id, self.host, self.nonce]).to_string();
        KeyringEntry::new("ResearchOS.Plugin", hex_digest(scope.as_bytes()))
    }
}

fn invalid() -> AppError {
    AppError::new(
        ErrorCode::InvalidArgument,
        "invalid or outdated plugin setting",
    )
}

fn fields(record: &PluginRecord) -> &[Value] {
    record
        .contributions
        .get("settings")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn field<'a>(record: &'a PluginRecord, id: &str) -> Result<&'a Value, AppError> {
    fields(record)
        .iter()
        .find(|v| v["id"] == id)
        .ok_or_else(invalid)
}

fn valid_value(kind: &str, value: &Value) -> bool {
    match kind {
        "text" => value.as_str().is_some_and(|s| s.chars().count() <= 4096),
        "boolean" => value.is_boolean(),
        _ => false,
    }
}

pub(super) struct Preferences<'a> {
    root: String,
    record: &'a PluginRecord,
    saved: Saved,
    vault: &'a dyn SecretStore,
}

impl<'a> Preferences<'a> {
    pub(super) fn load(
        store: &PluginStore,
        w: &WorkspaceId,
        record: &'a PluginRecord,
    ) -> Result<Self, AppError> {
        let root = store
            .session
            .root()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "workspace is closed"))?;
        let saved = store
            .session
            .workspace_setting(w, &key(&record.id))
            .map_err(storage_error)?
            .map(|s| serde_json::from_value(s.value).map_err(|_| invalid()))
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            root: root.to_string_lossy().into_owned(),
            record,
            saved,
            vault: secrets(),
        })
    }

    fn entry(&self, id: &str, binding: &Binding) -> KeyringEntry {
        binding.entry(&self.root, &self.record.id, id)
    }

    pub(super) fn view(&self) -> Result<Value, AppError> {
        let mut values = Map::new();
        let mut bound = Vec::new();
        for definition in fields(self.record) {
            let id = definition["id"].as_str().ok_or_else(invalid)?;
            let kind = definition["type"].as_str().ok_or_else(invalid)?;
            if kind == "secret" {
                if let Some(binding) = self.saved.bindings.get(id) {
                    if definition["host"] == binding.host
                        && self.vault.get(&self.entry(id, binding))?.is_some()
                    {
                        bound.push(id);
                    }
                }
            } else if let Some(v) = self.saved.values.get(id).filter(|v| valid_value(kind, v)) {
                values.insert(id.to_owned(), v.clone());
            }
        }
        Ok(json!({"values":values, "boundSecrets":bound}))
    }

    // A new declaration cannot redirect an old binding to a different destination.
    pub(super) fn bearer(&self, id: &str, url: &url::Url) -> Result<String, AppError> {
        let definition = field(self.record, id)?;
        let binding = self.saved.bindings.get(id).ok_or_else(unbound)?;
        if definition["type"] != "secret"
            || definition["host"] != binding.host
            || url.scheme() != "https"
            || url.port().is_some()
            || url.host_str() != Some(binding.host.as_str())
        {
            return Err(AppError::new(
                ErrorCode::Forbidden,
                "token destination is not authorized",
            ));
        }
        self.vault
            .get(&self.entry(id, binding))?
            .ok_or_else(unbound)
    }

    pub(super) fn update(
        mut self,
        changes: &[Value],
        persist: impl FnOnce(&str) -> Result<(), AppError>,
    ) -> Result<Value, AppError> {
        let mut seen = HashSet::new();
        let mut replaced = Vec::new();
        let mut staged = Vec::new();
        if !(1..=32).contains(&changes.len()) {
            return Err(invalid());
        }
        // Validate the entire patch, including the displayed type and hostname,
        // before writing anything. An unchanged password is absent from changes.
        for change in changes {
            let id = change["id"].as_str().ok_or_else(invalid)?;
            let definition = field(self.record, id)?;
            let kind = change["type"].as_str().ok_or_else(invalid)?;
            let value = change.get("value").ok_or_else(invalid)?;
            let count = change.as_object().ok_or_else(invalid)?.len();
            if !seen.insert(id) || definition["type"] != kind {
                return Err(invalid());
            }
            if let Some(old) = self.saved.bindings.remove(id) {
                replaced.push(self.entry(id, &old));
            }
            if kind == "secret" {
                let host = change["host"].as_str().ok_or_else(invalid)?;
                if count != 4 || definition["host"] != host {
                    return Err(invalid());
                }
                self.saved.values.remove(id);
                if value.is_null() {
                    continue;
                }
                let token = value
                    .as_str()
                    .filter(|v| {
                        !v.is_empty() && v.len() <= 2048 && v.bytes().all(|b| b.is_ascii_graphic())
                    })
                    .ok_or_else(invalid)?;
                let binding = Binding {
                    host: host.to_owned(),
                    nonce: uuid::Uuid::new_v4().to_string(),
                };
                staged.push((self.entry(id, &binding), token));
                self.saved.bindings.insert(id.to_owned(), binding);
            } else if count == 3 && valid_value(kind, value) {
                self.saved.values.insert(id.to_owned(), value.clone());
            } else {
                return Err(invalid());
            }
        }
        let encoded = serde_json::to_string(&self.saved).map_err(|_| invalid())?;
        let save = || {
            for (entry, token) in &staged {
                self.vault.set(entry, token)?;
            }
            let view = self.view()?;
            persist(&encoded)?;
            Ok(view)
        };
        match save() {
            Ok(view) => {
                for entry in replaced {
                    let _ = self.vault.delete(&entry);
                }
                Ok(view)
            }
            Err(error) => {
                for (entry, _) in staged {
                    let _ = self.vault.delete(&entry);
                }
                Err(error)
            }
        }
    }

    pub(super) fn forget(&self) {
        for (id, binding) in &self.saved.bindings {
            let _ = self.vault.delete(&self.entry(id, binding));
        }
    }
}

fn unbound() -> AppError {
    AppError::new(ErrorCode::SecretUnavailable, "plugin token is not bound")
}
