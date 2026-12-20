//! Plugin changes are serialized by the handler. Stage on the same volume so
//! a failed update can restore the complete old package with one rename.
use super::*;
use crate::plugins::source::{io_error, stage, Stage};
use crate::storage::clock::{format_timestamp, now_ms};
use serde_json::json;
use std::{fs, path::Path};

pub(super) fn stamp() -> String {
    format_timestamp(now_ms())
}
#[derive(Default)]
pub(super) enum Origin {
    #[default]
    Local,
    Registry {
        registry: String,
        url: String,
    },
    Github {
        url: String,
    },
}
fn record(m: &manifest::Manifest, source: Origin) -> PluginRecord {
    let (kind, registry, url) = match source {
        Origin::Local => ("local", String::new(), String::new()),
        Origin::Registry { registry, url } => ("registry", registry, url),
        Origin::Github { url } => ("github", String::new(), url),
    };
    let at = stamp();
    PluginRecord {
        id: m.id.clone(),
        name: m.name.clone(),
        version: m.version.clone(),
        api_version: m.api_version,
        description: m.description.clone(),
        path: format!("plugins/{}", m.id),
        enabled: false,
        permissions: m.permissions.clone(),
        granted: vec![],
        network_domains: vec![],
        contributions: m.snapshot(),
        renderer: m.renderer.clone(),
        warnings: vec![],
        last_error: None,
        installed_at: at.clone(),
        updated_at: at,
        source_type: kind.into(),
        source_url: url,
        registry_id: registry,
        auto_update: kind != "local",
        available_version: None,
        update_requires_approval: false,
        last_checked_at: None,
    }
}
pub(super) fn grants(
    record: &PluginRecord,
    declared: &[String],
    map: &Map<String, Value>,
    full: bool,
) -> Result<(Vec<String>, Vec<String>), AppError> {
    let granted = if let Some(scopes) = optional_string_array(map, "permissions")? {
        normalize_granted(declared, &scopes)?
    } else {
        let missing = declared
            .iter()
            .filter(|s| !record.granted.contains(s))
            .collect::<Vec<_>>();
        if full && !missing.is_empty() {
            return Err(AppError::new(
                ErrorCode::UserConfirmationRequired,
                "plugin needs permission approval",
            )
            .detail("pluginId", record.id.clone())
            .detail("missing", json!(missing))
            .detail("permissions", json!(declared)));
        }
        declared
            .iter()
            .filter(|s| record.granted.contains(s))
            .cloned()
            .collect()
    };
    let domains = normalize_network_domains(Some(
        &optional_string_array(map, "networkDomains")?
            .unwrap_or_else(|| record.network_domains.clone()),
    ))?;
    if granted.iter().any(|s| s == "network") && domains.is_empty() {
        return Err(invalid(
            "network permission needs at least one allowed domain",
            "networkDomains",
        ));
    }
    let added = newly_granted_write_scopes(&record.granted, &granted);
    if !added.is_empty() {
        if map
            .get("confirmationToken")
            .is_some_and(|v| v.as_str() != Some(""))
        {
            return Err(AppError::new(
                ErrorCode::ConfirmationScopeMismatch,
                "unrecognized write confirmation",
            )
            .detail("field", "confirmationToken"));
        }
        if optional_bool(map, "confirmWriteScopes")? != Some(true) {
            return Err(AppError::new(
                ErrorCode::UserConfirmationRequired,
                "new write scopes require explicit confirmation",
            )
            .detail("pluginId", record.id.clone())
            .detail("writeScopes", json!(added))
            .detail("field", "confirmWriteScopes"));
        }
    }
    Ok((granted, domains))
}
fn plugin_id(map: &Map<String, Value>) -> Result<String, AppError> {
    let id = required_string(map, "pluginId")?;
    if !manifest::validate_plugin_id(&id) {
        return Err(invalid("unsafe plugin ID", "pluginId"));
    }
    Ok(id)
}
impl PluginHandler {
    pub(super) fn changed(&self, id: &str, enabled: Option<bool>) {
        if let Some(change) = event(CHANGED, id, enabled) {
            self.events.emit(&change)
        }
    }
    pub(super) fn local(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: &Payload,
    ) -> Result<CommandOutcome, AppError> {
        let w = self.workspace(ctx)?;
        let map = payload.object()?;
        let value = match channel {
            "plugins.install" | "plugins.update" => {
                let src = required_string(map, "sourcePath")?;
                let stage = Stage::from_path(&self.store.plugins_root()?, Path::new(&src))?;
                ctx.check_cancelled()?;
                if channel == "plugins.install" {
                    let enable = optional_bool(map, "enable")?.unwrap_or(false);
                    self.install(ctx, stage, Origin::Local, enable, &Map::new())?
                } else {
                    let id = plugin_id(map)?;
                    self.replace(ctx, &id, stage, &Map::new(), None)?
                }
            }
            "plugins.uninstall" => self.uninstall(ctx, &plugin_id(map)?)?,
            "plugins.grants.set" => {
                let id = plugin_id(map)?;
                if !matches!(map.get("permissions"), Some(Value::Array(_))) {
                    return Err(invalid("permissions must be an array", "permissions"));
                }
                let mut row = self.store.get(w, &id)?;
                let (scopes, domains) = grants(&row, &row.permissions, map, false)?;
                let cancelled = row.granted.iter().any(|s| !scopes.contains(s));
                row.granted = scopes;
                row.network_domains = domains;
                if row.enabled {
                    let missing: Vec<_> = row
                        .permissions
                        .iter()
                        .filter(|p| !row.granted.contains(p))
                        .cloned()
                        .collect();
                    row.warnings = if missing.is_empty() {
                        vec![]
                    } else {
                        vec![format!("missing granted scopes: {}", missing.join(", "))]
                    };
                }
                row.updated_at = stamp();
                self.store.save(w, &row, false)?;
                if cancelled {
                    self.prompts.cancel_all(&id)?;
                    self.router.watches.release(Some(&id), None, None);
                }
                self.changed(&id, Some(row.enabled));
                self.project(w, &row)?
            }
            "plugins.setAutoUpdate" => {
                let id = plugin_id(map)?;
                let enabled = optional_bool(map, "enabled")?
                    .ok_or_else(|| invalid("enabled must be boolean", "enabled"))?;
                if self.store.get(w, &id)?.source_type == "local" {
                    return Err(invalid(
                        "local plugins have no remote update source",
                        "pluginId",
                    ));
                }
                self.store.execute(
                    w,
                    "UPDATE plugins SET auto_update=?,updated_at=? WHERE id=?",
                    rusqlite::params![enabled, stamp(), id],
                )?;
                self.changed(&id, None);
                self.info(w, &id)?
            }
            _ => return Err(AppError::new(ErrorCode::NotFound, "unknown plugin command")),
        };
        Ok(CommandOutcome::data(value))
    }
    pub(super) fn install(
        &self,
        ctx: &RequestContext,
        stage: Stage,
        origin: Origin,
        enable: bool,
        map: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let w = self.workspace(ctx)?;
        let mut row = record(&stage.loaded.manifest, origin);
        let id = row.id.clone();
        let dest = self.store.plugin_dir(&id, &row)?;
        if dest.try_exists().map_err(io_error)? || self.store.list(w)?.iter().any(|r| r.id == id) {
            return Err(
                AppError::new(ErrorCode::Conflict, "plugin already installed")
                    .detail("pluginId", id),
            );
        }
        let activate = if map.contains_key("permissions") || map.contains_key("networkDomains") {
            grants(&row, &row.permissions, map, true)?;
            true
        } else if enable && !row.permissions.is_empty() {
            row.warnings
                .push("permission approval is required before enabling".into());
            false
        } else {
            enable
        };
        ctx.check_cancelled()?;
        fs::rename(&stage.path, &dest).map_err(io_error)?;
        if let Err(error) = self.store.save(w, &row, true) {
            fs::rename(&dest, &stage.path).map_err(io_error)?;
            return Err(error);
        }
        if activate {
            let mut params = map.clone();
            params.insert("pluginId".into(), json!(id));
            self.enable(w, &Payload::Value(Value::Object(params)))?;
        } else {
            self.changed(&id, Some(false))
        }
        self.info(w, &id)
    }
    pub(super) fn stop_runtime(&self, id: &str, reason: &str) -> Result<(), AppError> {
        self.unwatch(id);
        self.router.drain()?;
        self.router.watches.release(Some(id), None, None);
        self.prompts.cancel_all(id)?;
        if let Some(host) = self.host_instance() {
            host.stop(id, reason)?;
        }
        Ok(())
    }
    fn resume_row(&self, ctx: &RequestContext, row: &PluginRecord) -> Result<(), AppError> {
        if row.enabled {
            self.enable(
                self.workspace(ctx)?,
                &Payload::Value(json!({
                    "pluginId": row.id,
                    "permissions": row.granted,
                    "networkDomains": row.network_domains
                })),
            )?;
        }
        Ok(())
    }
    pub(super) fn replace(
        &self,
        ctx: &RequestContext,
        id: &str,
        stage: Stage,
        map: &Map<String, Value>,
        source_url: Option<&str>,
    ) -> Result<Value, AppError> {
        let w = self.workspace(ctx)?;
        let old = self.store.get(w, id)?;
        let m = &stage.loaded.manifest;
        if m.id != id {
            return Err(invalid(
                "update source does not match the installed ID",
                "pluginId",
            ));
        }
        if old.version == m.version {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "plugin version already installed",
            ));
        }
        let mut next = record(m, Origin::Local);
        next.installed_at = old.installed_at.clone();
        next.registry_id = old.registry_id.clone();
        next.source_type = old.source_type.clone();
        next.source_url = source_url.unwrap_or(&old.source_url).to_owned();
        next.auto_update = old.auto_update;
        next.last_checked_at = old.last_checked_at.clone();
        (next.granted, next.network_domains) = grants(&old, &m.permissions, map, false)?;
        let dest = self.store.plugin_dir(id, &old)?;
        let backup = stage.folder.path().join("previous");
        ctx.check_cancelled()?;
        self.stop_runtime(id, "update")?;
        let mut moved_old = false;
        let mut moved_new = false;
        let mut moved_objects = false;
        let mut preserved = false;
        let attempt = (|| -> Result<Value, AppError> {
            fs::rename(&dest, &backup).map_err(io_error)?;
            moved_old = true;
            fs::rename(&stage.path, &dest).map_err(io_error)?;
            moved_new = true;
            if backup.join("blobs").try_exists().map_err(io_error)? {
                crate::storage::workspace::ensure_inside(&backup, &backup.join("blobs"))
                    .map_err(crate::plugins::store::storage_error)?;
                fs::rename(backup.join("blobs"), dest.join("blobs")).map_err(io_error)?;
                moved_objects = true;
            }
            preserved = self.store.preserve_activation(w, &old, m)?;
            self.store.save(w, &next, false)?;
            if old.enabled {
                next.enabled = true;
                self.resume_row(ctx, &next)?;
            } else {
                self.changed(id, Some(false))
            }
            self.info(w, id)
        })();
        let Err(error) = attempt else { return attempt };
        let rollback = (|| -> Result<(), AppError> {
            self.stop_runtime(id, "update rollback")?;
            if moved_objects {
                fs::rename(dest.join("blobs"), backup.join("blobs")).map_err(io_error)?;
            }
            if moved_new {
                fs::rename(&dest, &stage.path).map_err(io_error)?
            }
            if moved_old {
                fs::rename(&backup, &dest).map_err(io_error)?
            }
            if preserved {
                self.store.set_activation(w, id, "developer")?;
            }
            self.store.save(w, &old, false)?;
            self.resume_row(ctx, &old)
        })();
        if let Err(restore) = rollback {
            let _ = self
                .store
                .set_enabled(w, id, false, Some(restore.message()));
            let recovery = stage.folder.keep();
            return Err(error
                .detail("rollbackError", restore.message().to_owned())
                .detail("recoveryFolder", recovery.display().to_string()));
        }
        Err(error)
    }
    fn uninstall(&self, ctx: &RequestContext, id: &str) -> Result<Value, AppError> {
        let w = self.workspace(ctx)?;
        let row = self.store.get(w, id)?;
        let dir = self.store.plugin_dir(id, &row)?;
        let backup = stage(&self.store.plugins_root()?)?;
        let old = backup.path().join("removed");
        let exists = dir.try_exists().map_err(io_error)?;
        let preferences = crate::plugins::settings::Preferences::load(&self.store, w, &row)?;
        self.stop_runtime(id, "uninstall")?;
        if exists {
            if let Err(error) = fs::rename(&dir, &old) {
                self.resume_row(ctx, &row)?;
                return Err(io_error(error));
            }
        }
        if let Err(error) = self.store.remove(w, id) {
            if exists {
                if let Err(restore) = fs::rename(&old, &dir) {
                    let recovery = backup.keep();
                    return Err(error
                        .detail("rollbackError", restore.to_string())
                        .detail("recoveryFolder", recovery.display().to_string()));
                }
            }
            self.resume_row(ctx, &row)?;
            return Err(error);
        }
        preferences.forget();
        self.changed(id, Some(false));
        Ok(json!({"removed":true}))
    }
}
