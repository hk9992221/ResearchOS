//! Marketplace download, verification and update policy.
use super::lifecycle::{stamp, Origin};
use super::registry::{newer, repo_name, Entry};
use super::*;
use crate::plugins::{
    http::{fetch, remote, unavailable},
    source::Stage,
};
use rusqlite::params;
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

const README_CAP: u64 = 512 * 1024;

fn local_readme(dir: &std::path::Path) -> Option<String> {
    use std::io::Read;
    // Only a package-root document is eligible. Never resolve a renderer path.
    for name in ["README.md", "README.markdown", "README.txt", "README", "readme.md", "Readme.md"] {
        let path = dir.join(name);
        if crate::storage::workspace::ensure_inside(dir, &path).is_err() {
            continue;
        }
        let Ok(meta) = path.metadata() else { continue };
        if !meta.is_file() || meta.len() > README_CAP {
            continue;
        }
        let mut text = String::new();
        if std::fs::File::open(path).ok()?.take(README_CAP + 1).read_to_string(&mut text).is_ok()
            && text.len() <= README_CAP as usize && !text.trim().is_empty()
        {
            return Some(text);
        }
    }
    None
}

fn readme_url(repo: &str, explicit: &str) -> String {
    if explicit.is_empty() {
        format!("https://raw.githubusercontent.com/{repo}/HEAD/README.md")
    } else {
        explicit.to_owned()
    }
}

const PACKAGE_CAP: u64 = 20 * 1024 * 1024;
struct Candidate {
    version: Option<String>,
    url: String,
    hash: Option<String>,
    domains: Vec<String>,
    permissions: Vec<String>,
}
impl Candidate {
    fn registry(row: Entry) -> Result<Self, AppError> {
        if row.min_api_version > manifest::API_VERSION {
            return Err(
                AppError::new(ErrorCode::Unsupported, "plugin needs a newer API")
                    .detail("minApiVersion", row.min_api_version),
            );
        }
        Ok(Self {
            version: Some(row.latest_version),
            url: row.download_url,
            hash: Some(row.sha256),
            domains: row.network_domains,
            permissions: row.permissions,
        })
    }
    fn github(preview: &Value) -> Result<Self, AppError> {
        let tag = preview["tag"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('v');
        let asset = &preview["assets"][0];
        Ok(Self {
            version: semver::Version::parse(tag).ok().map(|v| v.to_string()),
            url: asset["downloadUrl"]
                .as_str()
                .ok_or_else(|| unavailable("missing release package"))?
                .to_owned(),
            hash: asset["sha256"].as_str().map(String::from),
            domains: vec![],
            permissions: vec![],
        })
    }
    fn escalation(&self, row: &PluginRecord, permissions: &[String]) -> (Vec<String>, Vec<String>) {
        let scopes = permissions
            .iter()
            .filter(|v| !row.granted.contains(v))
            .cloned()
            .collect();
        let domains = self
            .domains
            .iter()
            .filter(|s| !row.network_domains.contains(s))
            .cloned()
            .collect();
        (scopes, domains)
    }
}
fn as_repo(url: &str) -> Result<String, AppError> {
    let parsed = Url::parse(url).map_err(unavailable)?;
    if parsed.host_str() != Some("github.com") {
        return Err(unavailable("missing GitHub release location"));
    }
    let path = parsed
        .path()
        .trim_matches('/')
        .split('/')
        .take(2)
        .collect::<Vec<_>>()
        .join("/");
    repo_name(&path)
}
impl PluginHandler {
    fn download(&self, url: &str, limit: u64, mirror: &str) -> Result<Vec<u8>, AppError> {
        fetch(self.market.as_ref(), url, None, limit, mirror)?
            .bytes
            .ok_or_else(|| unavailable("empty download"))
    }
    fn fetch_readme(&self, url: &str, mirror: &str) -> Option<String> {
        self.download(url, README_CAP, mirror)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .filter(|text| !text.trim().is_empty())
    }

    fn installed_readme(&self, ctx: &RequestContext, id: &str, mirror: &str) -> Result<Value, AppError> {
        let row = self.store.get(self.workspace(ctx)?, id)?;
        let dir = self.store.plugin_dir(id, &row)?;
        let local = local_readme(&dir);
        if local.is_some() || row.source_type == "local" {
            return Ok(json!({"readme":local, "repo":null, "remote":false}));
        }
        let (repo, url) = match row.source_type.as_str() {
            "registry" => {
                let (_, entry) = self.locate(ctx, id, Some(&row.registry_id), mirror)?;
                let url = readme_url(&entry.repo, &entry.readme_url);
                (entry.repo, url)
            }
            "github" => {
                let repo = as_repo(&row.source_url)?;
                let url = readme_url(&repo, "");
                (repo, url)
            }
            _ => return Err(invalid("unknown plugin source", "pluginId")),
        };
        Ok(json!({"readme":self.fetch_readme(&url, mirror), "repo":repo, "remote":true}))
    }

    fn github(&self, repo: &str, tag: Option<&str>, mirror: &str) -> Result<Value, AppError> {
        let repo = repo_name(repo)?;
        let mut api = Url::parse(&format!("https://api.github.com/repos/{repo}/releases"))
            .map_err(unavailable)?;
        if let Some(tag) = tag {
            if tag.len() > 120 || matches!(tag.trim(), "" | "." | "..") {
                return Err(invalid("invalid GitHub release tag", "tag"));
            }
            api.path_segments_mut()
                .map_err(|_| invalid("invalid release path", "repo"))?
                .push("tags")
                .push(tag.trim());
        } else {
            api.path_segments_mut()
                .map_err(|_| invalid("invalid release path", "repo"))?
                .push("latest");
        }
        let response = self.download(api.as_str(), 2 * 1024 * 1024, mirror)?;
        let raw: Value = serde_json::from_slice(&response).map_err(unavailable)?;
        let assets = raw["assets"]
            .as_array()
            .ok_or_else(|| unavailable("GitHub response has no release assets"))?;
        let mut choices: Vec<_> = assets
            .iter()
            .filter(|v| {
                v["name"]
                    .as_str()
                    .is_some_and(|n| n.to_lowercase().ends_with(".zip"))
                    && v["browser_download_url"]
                        .as_str()
                        .is_some_and(|url| url.starts_with("https://"))
            })
            .collect();
        let mut warnings = Vec::new();
        if choices.len() > 1 {
            warnings.push("release has several .zip artifacts");
            let slug = repo.rsplit('/').next().unwrap_or_default().to_lowercase();
            choices.sort_by_key(|v| {
                !v["name"]
                    .as_str()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&slug)
            })
        }
        let asset = choices.first().ok_or_else(|| {
            AppError::new(ErrorCode::NotFound, "GitHub release has no zip package")
        })?;
        let name = asset["name"].as_str().unwrap_or_default();
        let download_url = remote(asset["browser_download_url"].as_str().unwrap_or_default())?;
        let size = asset["size"].as_u64().unwrap_or_default();
        if size > PACKAGE_CAP {
            warnings.push("release package exceeds 20 MiB")
        }
        let sidecar = format!("{name}.sha256");
        let hash = assets
            .iter()
            .find(|v| v["name"] == sidecar)
            .and_then(|v| v["browser_download_url"].as_str())
            .filter(|url| url.starts_with("https://"))
            .and_then(|url| self.download(url, 512, mirror).ok())
            .and_then(|data| String::from_utf8(data).ok())
            .and_then(|text| {
                text.split(|c: char| !c.is_ascii_hexdigit())
                    .find(|s| s.len() == 64)
                    .map(str::to_ascii_lowercase)
            });
        if hash.is_none() {
            warnings.push("release has no usable SHA-256 sidecar")
        }
        let tag = raw["tag_name"].as_str().unwrap_or("");
        if semver::Version::parse(tag.trim_start_matches('v')).is_err() {
            warnings.push("release tag is not a semantic version")
        }
        Ok(
            json!({"repo":repo,"tag":tag,"name":raw["name"].as_str().unwrap_or(""),"body":raw["body"].as_str().unwrap_or(""),
            "publishedAt":raw["published_at"].as_str(),"assets":[{"name":name,"downloadUrl":download_url,"size":size,"sha256":hash}],
            "warnings":warnings}),
        )
    }
    fn package(
        &self,
        ctx: &RequestContext,
        id: Option<&str>,
        candidate: &Candidate,
        mirror: &str,
    ) -> Result<Stage, AppError> {
        ctx.check_cancelled()?;
        let bytes = self.download(&candidate.url, PACKAGE_CAP, mirror)?;
        ctx.check_cancelled()?;
        if let Some(expected) = candidate.hash.as_deref() {
            let digest = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            if digest != expected {
                return Err(AppError::new(
                    ErrorCode::Integrity,
                    "downloaded plugin checksum mismatch",
                )
                .detail("reason", "sha256_mismatch")
                .detail("expected", expected.to_string())
                .detail("actual", digest));
            }
        }
        let stage = Stage::from_bytes(&self.store.plugins_root()?, &bytes)?;
        let m = &stage.loaded.manifest;
        if id.is_some_and(|s| s != m.id)
            || candidate.version.as_deref().is_some_and(|s| s != m.version)
        {
            return Err(AppError::new(
                ErrorCode::Integrity,
                "release metadata and package manifest differ",
            )
            .detail("pluginId", m.id.clone())
            .detail("version", m.version.clone()));
        }
        Ok(stage)
    }
    fn candidate(
        &self,
        ctx: &RequestContext,
        row: &PluginRecord,
        mirror: &str,
    ) -> Result<Candidate, AppError> {
        match row.source_type.as_str() {
            "registry" => {
                let registry = (!row.registry_id.is_empty()).then_some(row.registry_id.as_str());
                let (_, entry) = self.locate(ctx, &row.id, registry, mirror)?;
                Candidate::registry(entry)
            }
            "github" => {
                Candidate::github(&self.github(&as_repo(&row.source_url)?, None, mirror)?)
            }
            _ => Err(invalid("plugin has no update source", "pluginId")),
        }
    }
    fn market_update(
        &self,
        ctx: &RequestContext,
        id: &str,
        map: &Map<String, Value>,
        mirror: &str,
    ) -> Result<Value, AppError> {
        let row = self.store.get(self.workspace(ctx)?, id)?;
        let candidate = self.candidate(ctx, &row, mirror)?;
        let stage = self.package(ctx, Some(id), &candidate, mirror)?;
        if !newer(&stage.loaded.manifest.version, &row.version) {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "plugin is already current",
            ));
        }
        let (scopes, domains) = candidate.escalation(&row, &stage.loaded.manifest.permissions);
        if !scopes.is_empty() && !map.contains_key("permissions")
            || !domains.is_empty() && !map.contains_key("networkDomains")
        {
            return Err(AppError::new(
                ErrorCode::UserConfirmationRequired,
                "update requires review of new permissions",
            )
            .detail("reason", "permission_escalation")
            .detail("pluginId", id.to_string())
            .detail("addedPermissions", json!(scopes))
            .detail("addedNetworkDomains", json!(domains)));
        }
        self.replace(ctx, id, stage, map, Some(&candidate.url))
    }
    fn check_one(
        &self,
        ctx: &RequestContext,
        row: &PluginRecord,
        mirror: &str,
        out: &mut Value,
    ) -> Result<(), AppError> {
        let candidate = self.candidate(ctx, row, mirror)?;
        if candidate
            .version
            .as_deref()
            .is_some_and(|s| !newer(s, &row.version))
        {
            return Ok(());
        }
        // A manual-update plugin may check release metadata without downloading code.
        if !row.auto_update {
            if let Some(version) = candidate
                .version
                .as_ref()
                .or(row.available_version.as_ref())
            {
                out["availableVersion"] = json!(version);
                let (scopes, domains) = candidate.escalation(row, &candidate.permissions);
                if !scopes.is_empty() || !domains.is_empty() {
                    out["state"] = json!("pending-approval");
                    out["addedPermissions"] = json!(scopes);
                    out["addedNetworkDomains"] = json!(domains);
                } else {
                    out["state"] = json!("available");
                }
            }
            return Ok(());
        }
        let stage = self.package(ctx, Some(&row.id), &candidate, mirror)?;
        let version = &stage.loaded.manifest.version;
        if !newer(version, &row.version) {
            return Ok(());
        }
        let (scopes, domains) = candidate.escalation(row, &stage.loaded.manifest.permissions);
        out["availableVersion"] = json!(version);
        if !scopes.is_empty() || !domains.is_empty() {
            out["state"] = json!("pending-approval");
            out["addedPermissions"] = json!(scopes);
            out["addedNetworkDomains"] = json!(domains);
        } else if candidate.hash.is_none() {
            out["state"] = json!("available");
        } else {
            self.replace(ctx, &row.id, stage, &Map::new(), Some(&candidate.url))?;
            out["silent"] = json!(true);
            out["state"] = json!("updated");
            let payload = Map::from_iter([
                ("pluginId".into(), json!(row.id)),
                ("name".into(), json!(row.name)),
                ("fromVersion".into(), json!(row.version)),
                ("version".into(), out["availableVersion"].clone()),
            ]);
            self.events
                .emit(&AppEvent::new("plugins.updated", payload)?);
        }
        Ok(())
    }
    fn check_updates(
        &self,
        ctx: &RequestContext,
        mirror: &str,
        target: Option<&str>,
    ) -> Result<Value, AppError> {
        let w = self.workspace(ctx)?;
        let rows = self
            .store
            .list(w)?
            .into_iter()
            .filter(|r| r.source_type != "local" && target.map_or(r.enabled, |id| id == r.id))
            .collect::<Vec<_>>();
        if target.is_none() || rows.iter().any(|r| r.source_type == "registry") {
            self.refresh(ctx, false, mirror)?;
        }
        let mut results = Vec::new();
        for row in rows {
            ctx.check_cancelled()?;
            let mut out = json!({"pluginId":row.id,"name":row.name,"currentVersion":row.version,"availableVersion":null,
                "state":"up-to-date","silent":false,"addedPermissions":[],"addedNetworkDomains":[],"error":null});
            if let Err(err) = self.check_one(ctx, &row, mirror, &mut out) {
                ctx.check_cancelled()?;
                out["state"] = json!("failed");
                out["error"] = json!(err.message());
            }
            let offer = match out["state"].as_str() {
                Some("updated") => None,
                Some("failed") => row.available_version.as_deref(),
                _ => out["availableVersion"].as_str(),
            };
            let pending = if out["state"] == "failed"
                || (!row.auto_update
                    && out["state"] == "available"
                    && offer.is_some()
                    && offer == row.available_version.as_deref())
            {
                row.update_requires_approval
            } else {
                out["state"] == "pending-approval"
            };
            let error = out["error"].as_str();
            self.store.execute(w,"UPDATE plugins SET last_checked_at=?,available_version=?,update_requires_approval=?,last_error=? WHERE id=?",
                params![stamp(),offer,pending,error,row.id])?;
            if row.available_version.as_deref() != offer
                || row.update_requires_approval != pending
                || row.last_error.as_deref() != error
            {
                self.changed(&row.id, None)
            }
            results.push(out);
        }
        Ok(Value::Array(results))
    }
    pub(super) fn remote_command(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: &Payload,
    ) -> Result<CommandOutcome, AppError> {
        let w = self.workspace(ctx)?;
        let settings = self.market_settings(w)?;
        let mirror = settings["mirrorPrefix"].as_str().unwrap_or("");
        if channel == "plugins.market.checkUpdates" {
            let target = payload
                .as_value()
                .and_then(|v| v.get("pluginId"))
                .and_then(Value::as_str);
            return self
                .check_updates(ctx, mirror, target)
                .map(CommandOutcome::data);
        }
        let map = payload.object()?;
        let result = match channel {
            "plugins.readme" => self.installed_readme(ctx, &required_string(map, "pluginId")?, mirror)?,
            "plugins.market.previewGithub" | "plugins.market.installFromGithub" => {
                let preview = self.github(
                    &required_string(map, "repo")?,
                    map.get("tag").and_then(Value::as_str),
                    mirror,
                )?;
                if channel == "plugins.market.previewGithub" {
                    preview
                } else {
                    let candidate = Candidate::github(&preview)?;
                    if candidate.hash.is_none()
                        && optional_bool(map, "confirmUnverified")? != Some(true)
                    {
                        return Err(AppError::new(
                            ErrorCode::UserConfirmationRequired,
                            "unsigned plugin release requires confirmation",
                        )
                        .detail("reason", "sha256_unverified")
                        .detail("repo", preview["repo"].clone())
                        .detail("tag", preview["tag"].clone())
                        .detail("asset", preview["assets"][0]["name"].clone())
                        .detail("size", preview["assets"][0]["size"].clone())
                        .detail("warnings", preview["warnings"].clone()));
                    }
                    let stage = self.package(ctx, None, &candidate, mirror)?;
                    self.install(
                        ctx,
                        stage,
                        Origin::Github { url: candidate.url },
                        false,
                        map,
                    )?
                }
            }
            "plugins.market.update" => {
                self.market_update(ctx, &required_string(map, "pluginId")?, map, mirror)?
            }
            "plugins.market.install" | "plugins.market.detail" => {
                let id = required_string(map, "pluginId")?;
                let (reg, entry) = self.locate(
                    ctx,
                    &id,
                    map.get("registryId").and_then(Value::as_str),
                    mirror,
                )?;
                let rows = self.store.list(w)?;
                let existing = rows.iter().find(|r| r.id == id);
                if channel == "plugins.market.detail" {
                    let mut info = entry.summary(&reg, existing);
                    let url = readme_url(&entry.repo, &entry.readme_url);
                    info["readme"] = json!(self.fetch_readme(&url, mirror));
                    info["readmeUrl"] = json!(url);
                    info["downloadUrl"] = json!(entry.download_url);
                    info["sha256"] = json!(entry.sha256);
                    info
                } else {
                    if existing.is_some() {
                        return Err(AppError::new(
                            ErrorCode::Conflict,
                            "plugin already installed",
                        ));
                    }
                    let candidate = Candidate::registry(entry)?;
                    let stage = self.package(ctx, Some(&id), &candidate, mirror)?;
                    self.install(
                        ctx,
                        stage,
                        Origin::Registry {
                            registry: reg.id,
                            url: candidate.url,
                        },
                        false,
                        map,
                    )?
                }
            }
            _ => return Err(AppError::new(ErrorCode::NotFound, "unknown market command")),
        };
        Ok(CommandOutcome::data(result))
    }
}
