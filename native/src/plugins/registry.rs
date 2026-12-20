//! The SQLite cache is scoped to the current workspace, and only receives validated indexes.
use super::lifecycle::stamp;
use super::*;
use crate::plugins::{
    http::{fetch, remote, OFFICIAL_URL},
    store::{sql_error, storage_error},
};
use rusqlite::params;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};

const OFFICIAL: &str = "official";
const INDEX_CAP: u64 = 4 * 1024 * 1024;
const SETTINGS: [(&str, &str); 3] = [
    ("registryUrl", "plugins.market.registry_url"),
    ("mirrorPrefix", "plugins.market.github_mirror_prefix"),
    ("interval", "plugins.market.auto_update_interval"),
];

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    tags: Vec<String>,
    pub repo: String,
    pub latest_version: String,
    pub min_api_version: u32,
    pub download_url: String,
    pub sha256: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub network_domains: Vec<String>,
    #[serde(default)]
    pub readme_url: String,
    #[serde(default)]
    verified: bool,
    updated_at: Option<String>,
}
pub(super) struct Registry {
    pub id: String,
    pub name: String,
    url: String,
    enabled: bool,
    etag: Option<String>,
    fetched: Option<String>,
    pub entries: Vec<Entry>,
}
impl Registry {
    pub fn info(&self) -> Value {
        json!({"id":self.id,"name":self.name,"url":self.url,"official":self.id==OFFICIAL,"enabled":self.enabled,
        "fetchedAt":self.fetched,"pluginCount":self.entries.len()})
    }
}
pub(super) fn repo_name(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim().trim_matches('/');
    let full = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .map(|s| s.strip_suffix(".git").unwrap_or(s))
        .unwrap_or(trimmed);
    let parts = full.split('/').collect::<Vec<_>>();
    if parts.len() != 2
        || parts.iter().any(|s| {
            matches!(*s, "" | "." | "..")
                || s.len() > 100
                || !s
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
    {
        return Err(invalid("expected owner/repository", "repo"));
    }
    Ok(full.to_string())
}
pub(super) fn newer(a: &str, b: &str) -> bool {
    Version::parse(a)
        .ok()
        .zip(Version::parse(b).ok())
        .is_some_and(|(x, y)| x.cmp_precedence(&y).is_gt())
}
fn parse(bytes: &[u8]) -> Result<Vec<Entry>, AppError> {
    let bad = || invalid("invalid plugin registry document", "registry");
    if bytes.len() > INDEX_CAP as usize {
        return Err(bad());
    }
    let doc: Value = serde_json::from_slice(bytes).map_err(|_| bad())?;
    let plugins = doc["plugins"]
        .as_array()
        .filter(|rows| doc["schemaVersion"] == 1 && rows.len() <= 2000)
        .ok_or_else(bad)?;
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for raw in plugins {
        let mut row: Entry = serde_json::from_value(raw.clone()).map_err(|_| bad())?;
        if row
            .permissions
            .iter()
            .any(|s| !crate::plugins::permissions::is_permission(s))
            || !seen.insert(row.id.clone())
        {
            continue;
        }
        row.permissions.retain({
            let mut unique = HashSet::new();
            move |p| unique.insert(p.clone())
        });
        if row.name.is_empty() {
            row.name = row.id.clone()
        }
        if !manifest::validate_plugin_id(&row.id)
            || row.name.chars().count() > 120
            || row.author.chars().count() > 120
            || row.description.chars().count() > 500
            || Version::parse(&row.latest_version).is_err()
            || row.min_api_version == 0
            || row.sha256.len() != 64
            || !row.sha256.bytes().all(|c| c.is_ascii_hexdigit())
            || row
                .updated_at
                .as_deref()
                .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_err())
        {
            return Err(bad());
        }
        row.sha256.make_ascii_lowercase();
        row.repo = repo_name(&row.repo)?;
        row.download_url = remote(&row.download_url)?;
        if !row.readme_url.is_empty() {
            row.readme_url = remote(&row.readme_url)?;
        }
        row.network_domains = normalize_network_domains(Some(&row.network_domains))?;
        let mut tags = HashSet::new();
        row.tags = row
            .tags
            .iter()
            .map(|v| v.trim().to_lowercase())
            .filter(|s| tags.insert(s.clone()))
            .collect();
        if row.tags.len() > 16 || row.tags.iter().any(String::is_empty) {
            return Err(bad());
        }
        list.push(row);
    }
    Ok(list)
}
impl Entry {
    pub fn summary(&self, source: &Registry, row: Option<&PluginRecord>) -> Value {
        json!({"pluginId":self.id,"registryId":source.id,"registryName":source.name,"name":self.name,
            "author":self.author,"description":self.description,"tags":self.tags,"repo":self.repo,
            "latestVersion":self.latest_version,"minApiVersion":self.min_api_version,"verified":self.verified,
            "permissions":self.permissions,"networkDomains":self.network_domains,"updatedAt":self.updated_at,
            "installedVersion":row.map(|r|&r.version),
            "updateAvailable":row.is_some_and(|r|newer(&self.latest_version,&r.version)||r.available_version.is_some()),
            "requiresApproval":row.is_some_and(|r|r.update_requires_approval)})
    }
}
fn fail_id(id: &str) -> AppError {
    AppError::new(ErrorCode::NotFound, "plugin or registry was not found")
        .detail("id", id.to_owned())
}
fn registry_id(name: &str, url: &str, rows: &[Registry]) -> Result<String, AppError> {
    let base = name
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && !"._-".contains(c))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let mut base = base
        .trim_matches(['.', '-', '_'])
        .chars()
        .take(48)
        .collect::<String>();
    if base.is_empty() {
        base = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str()?.split('.').next().map(String::from))
            .filter(|s| manifest::validate_plugin_id(s))
            .unwrap_or_else(|| "community".into())
    }
    (1..=100)
        .map(|n| {
            if n == 1 {
                base.clone()
            } else {
                format!("{base}-{n}")
            }
        })
        .find(|p| !rows.iter().any(|r| r.id == *p))
        .ok_or_else(|| AppError::new(ErrorCode::Conflict, "duplicate registry name"))
}
pub(super) fn interval_hours(interval: &str) -> Option<u64> {
    let digits = interval.strip_suffix('h')?;
    if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits
        .parse()
        .ok()
        .filter(|hours| (1..=8760).contains(hours))
}

pub(super) fn valid_interval(interval: &str) -> bool {
    interval == "off" || interval_hours(interval).is_some()
}

fn read_settings(c: &rusqlite::Connection) -> Result<Value, crate::storage::StorageError> {
    let mut stmt = c
        .prepare("SELECT key,value FROM settings WHERE key LIKE 'plugins.market.%'")
        .map_err(sql_error)?;
    let fields = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(sql_error)?
        .collect::<Result<HashMap<_, _>, _>>()
        .map_err(sql_error)?;
    let field = |idx: usize| fields.get(SETTINGS[idx].1).map(|s| s.trim()).unwrap_or("");
    let url = if field(0).is_empty() {
        c.query_row(
            "SELECT url FROM plugin_registries WHERE id='official'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_else(|_| OFFICIAL_URL.into())
    } else {
        field(0).to_owned()
    };
    // Older workspaces can store the shipped URL in either the registry or settings.
    let registry = match url.as_str() {
        "https://raw.githubusercontent.com/ResearchOS/plugin-registry/main/registry.json"
        | "https://raw.githubusercontent.com/ResearchOS/researchos-plugin-registry/main/registry.json" => OFFICIAL_URL,
        other => other,
    };
    let interval = if valid_interval(field(2)) {
        field(2)
    } else {
        "24h"
    };
    Ok(json!({"registryUrl":registry,"mirrorPrefix":field(1),"interval":interval}))
}

impl PluginHandler {
    pub(super) fn market_settings(&self, w: &WorkspaceId) -> Result<Value, AppError> {
        self.store
            .global(w)?
            .with(read_settings)
            .map_err(storage_error)
    }
    pub(super) fn update_settings(
        &self,
        w: &WorkspaceId,
        map: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let mut edits = Vec::new();
        for (field, key) in SETTINGS {
            if let Some(item) = map.get(field) {
                let text = item
                    .as_str()
                    .ok_or_else(|| invalid("expected string", field))?
                    .trim();
                let checked = if field == "interval" {
                    if !valid_interval(text) {
                        return Err(invalid("invalid update interval", field));
                    }
                    text.to_string()
                } else if text.is_empty() {
                    String::new()
                } else {
                    remote(text)?
                };
                edits.push((key, checked))
            }
        }
        self.store
            .global(w)?
            .with(|c| {
                let tx = c.unchecked_transaction().map_err(sql_error)?;
                let before = read_settings(&tx)?;
                for (key, value) in edits {
                    if value.is_empty() {
                        tx.execute("DELETE FROM settings WHERE key=?", [key])
                            .map_err(sql_error)?;
                    } else {
                        tx.execute(
                            "INSERT INTO settings(key,value,updated_at) VALUES(?,?,?)
                             ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
                            params![key, value, stamp()],
                        )
                        .map_err(sql_error)?;
                    }
                }
                let after = read_settings(&tx)?;
                if before["registryUrl"] != after["registryUrl"] {
                    tx.execute(
                        "UPDATE plugin_registries SET cached_json=NULL,etag=NULL,fetched_at=NULL WHERE id='official'",
                        [],
                    )
                    .map_err(sql_error)?;
                }
                tx.commit().map_err(sql_error)?;
                Ok(after)
            })
            .map_err(storage_error)
    }
    pub(super) fn registries(&self, w: &WorkspaceId) -> Result<Vec<Registry>, AppError> {
        let settings = self.market_settings(w)?;
        self.store.global(w)?.with(|c|{
       let mut stmt=c.prepare("SELECT id,name,url,enabled,etag,fetched_at,cached_json FROM plugin_registries ORDER BY id='official' DESC,name COLLATE NOCASE,id").map_err(sql_error)?;
       let rows=stmt.query_map([],|r|{
           let id:String=r.get(0)?;
           let url=if id==OFFICIAL{settings["registryUrl"].as_str().unwrap_or(OFFICIAL_URL).to_owned()}else{r.get(2)?};
           let cached:Option<String>=r.get(6)?;
           let entries=cached.as_ref().and_then(|s|parse(s.as_bytes()).ok());
           Ok(Registry{id,name:r.get(1)?,url,enabled:r.get(3)?,etag:if entries.is_some(){r.get(4)?}else{None},fetched:r.get(5)?,entries:entries.unwrap_or_default()})
       }).map_err(sql_error)?.collect::<Result<Vec<_>,_>>().map_err(sql_error)?;
       Ok(rows)
    }).map_err(storage_error)
    }
    pub(super) fn add_registry(
        &self,
        w: &WorkspaceId,
        map: &Map<String, Value>,
        mirror: &str,
    ) -> Result<Value, AppError> {
        let name = required_string(map, "name")?.trim().to_string();
        if name.is_empty() || name.chars().count() > 120 {
            return Err(invalid("invalid registry name", "name"));
        }
        let url = remote(&required_string(map, "url")?)?;
        let rows = self.registries(w)?;
        if rows.iter().any(|r| r.url == url) {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "registry URL already configured",
            ));
        }
        let id = registry_id(&name, &url, &rows)?;
        let response = fetch(self.market.as_ref(), &url, None, INDEX_CAP, mirror)?;
        let entries = parse(&response.bytes.unwrap_or_default())?;
        let doc = json!({"schemaVersion":1,"plugins":entries}).to_string();
        let at = stamp();
        self.store.execute(w,"INSERT INTO plugin_registries(id,name,url,enabled,etag,cached_json,fetched_at) VALUES(?,?,?,1,?,?,?)",
        params![id,name,url,response.etag,doc,at])?;
        Ok(Registry {
            id,
            name,
            url,
            enabled: true,
            etag: response.etag,
            fetched: Some(at),
            entries,
        }
        .info())
    }
    pub(super) fn remove_registry(&self, w: &WorkspaceId, id: &str) -> Result<Value, AppError> {
        if id == OFFICIAL {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "official registry cannot be removed",
            ));
        }
        if !self.registries(w)?.iter().any(|r| r.id == id) {
            return Err(fail_id(id));
        }
        self.store
            .execute(w, "DELETE FROM plugin_registries WHERE id=?", params![id])?;
        Ok(json!({"removed":true}))
    }
    pub(super) fn refresh(
        &self,
        ctx: &RequestContext,
        force: bool,
        mirror: &str,
    ) -> Result<Value, AppError> {
        let w = self.workspace(ctx)?;
        let mut updated = 0;
        let mut unchanged = 0;
        let mut failed = 0;
        let mut failure = None;
        let mut total = 0;
        for mut row in self.registries(w)?.into_iter().filter(|r| r.enabled) {
            ctx.check_cancelled()?;
            let etag = row.etag.as_deref().filter(|tag| !force && !tag.is_empty());
            let reply =
                fetch(self.market.as_ref(), &row.url, etag, INDEX_CAP, mirror).and_then(|reply| {
                    match reply.bytes {
                        Some(bytes) => parse(&bytes).map(|entries| Some((entries, reply.etag))),
                        None if etag.is_some() => Ok(None),
                        None => Err(invalid("missing registry document", "registry")),
                    }
                });
            ctx.check_cancelled()?;
            match reply {
                Ok(Some((entries, tag))) => {
                    let doc = json!({"schemaVersion":1,"plugins":entries}).to_string();
                    self.store.execute(
                        w,
                        "UPDATE plugin_registries SET cached_json=?,etag=?,fetched_at=? WHERE id=?",
                        params![doc, tag, stamp(), row.id],
                    )?;
                    row.entries = entries;
                    updated += 1;
                }
                Ok(None) => {
                    // A conditional 304 confirms the cache is still current.
                    self.store.execute(
                        w,
                        "UPDATE plugin_registries SET fetched_at=? WHERE id=?",
                        params![stamp(), row.id],
                    )?;
                    unchanged += 1;
                }
                // Failures leave the last validated document and its timestamp intact.
                Err(error) => {
                    failed += 1;
                    // Report actionable failures without exposing request URLs or headers.
                    if let Some(details) = error.details() {
                        if details.get("rateLimited") == Some(&Value::Bool(true)) {
                            failure = Some("rateLimited");
                        } else if failure.is_none()
                            && details.get("timedOut") == Some(&Value::Bool(true))
                        {
                            failure = Some("timeout");
                        }
                    }
                }
            }
            total += row.entries.len();
        }
        if !force && updated + unchanged > 0 {
            let mut payload = Map::new();
            payload.insert("marketRefreshed".into(), Value::Bool(failed == 0));
            self.events.emit(&AppEvent::new(CHANGED, payload)?);
        }
        let mut result = json!({
            "updatedRegistries": updated,
            "failedRegistries": failed,
            "totalPlugins": total,
        });
        if let Some(reason) = failure {
            result["failure"] = json!(reason);
        }
        Ok(result)
    }
    pub(super) fn locate(
        &self,
        ctx: &RequestContext,
        id: &str,
        reg: Option<&str>,
        mirror: &str,
    ) -> Result<(Registry, Entry), AppError> {
        let w = self.workspace(ctx)?;
        for attempt in 0..2 {
            if attempt == 1 {
                self.refresh(ctx, false, mirror)?;
            }
            for row in self
                .registries(w)?
                .into_iter()
                .filter(|r| r.enabled && reg.is_none_or(|s| s == r.id))
            {
                if let Some(entry) = row.entries.iter().find(|e| e.id == id).cloned() {
                    return Ok((row, entry));
                }
            }
        }
        Err(fail_id(id))
    }
    pub(super) fn search_market(
        &self,
        w: &WorkspaceId,
        map: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let tags: Vec<_> = optional_string_array(map, "tags")?
            .unwrap_or_default()
            .into_iter()
            .map(|v| v.trim().to_lowercase())
            .collect();
        let verified = optional_bool(map, "verifiedOnly")?.unwrap_or(false);
        let query = map
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let registry = map.get("registryId").and_then(Value::as_str);
        let rows = self.store.list(w)?;
        let mut result = vec![];
        for source in self
            .registries(w)?
            .into_iter()
            .filter(|r| r.enabled && registry.is_none_or(|s| s == r.id))
        {
            for e in &source.entries {
                if verified && !e.verified || tags.iter().any(|s| !e.tags.contains(s)) {
                    continue;
                }
                let haystack = format!(
                    "{} {} {} {} {}",
                    e.id,
                    e.name,
                    e.author,
                    e.description,
                    e.tags.join(" ")
                )
                .to_lowercase();
                if query.split_whitespace().all(|t| haystack.contains(t)) {
                    result.push(e.summary(&source, rows.iter().find(|r| r.id == e.id)))
                }
            }
        }
        result.sort_by(|a, b| {
            a["name"]
                .as_str()
                .cmp(&b["name"].as_str())
                .then_with(|| a["pluginId"].as_str().cmp(&b["pluginId"].as_str()))
        });
        Ok(Value::Array(result))
    }
}
