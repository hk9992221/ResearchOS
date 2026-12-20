//! Desktop envelopes are strict, including optional grant fields.
use super::*;
pub(super) fn request(channel: &str, payload: &Payload) -> Result<(), AppError> {
    let fields: &[&str] = match channel {
        "plugins.list"
        | "plugins.commands.list"
        | "plugins.registries.list"
        | "plugins.market.settings.get" => return Ok(()),
        "plugins.market.checkUpdates" if payload.is_absent() || payload.is_null() => return Ok(()),
        "plugins.market.checkUpdates" | "plugins.readme" | "plugins.settings.get" => &["pluginId"],
        "plugins.settings.update" => &["pluginId", "changes"],
        "plugins.activate" => &["pluginId", "kind", "id"],
        "plugins.activation.set" => &["pluginId", "mode", "confirmBackground"],
        "plugins.install" => &["sourcePath", "enable"],
        "plugins.update" => &["pluginId", "sourcePath"],
        "plugins.disable" | "plugins.uninstall" => &["pluginId"],
        "plugins.enable" | "plugins.grants.set" | "plugins.market.update" => &[
            "pluginId",
            "permissions",
            "networkDomains",
            "confirmationToken",
            "confirmWriteScopes",
        ],
        "plugins.rpc.call" => &["pluginId", "method", "params", "confirmationToken"],
        "plugins.prompt.respond" => &["requestId", "submitted", "confirmed", "value"],
        "plugins.host.context.set" => &["projectId", "locale", "theme"],
        "plugins.registries.add" => &["name", "url"],
        "plugins.registries.remove" => &["id"],
        "plugins.market.settings.update" => &["registryUrl", "mirrorPrefix", "interval"],
        "plugins.market.refresh" => &["force"],
        "plugins.market.search" => &["query", "tags", "verifiedOnly", "registryId"],
        "plugins.market.detail" => &["pluginId", "registryId"],
        "plugins.market.install" => &[
            "pluginId",
            "registryId",
            "permissions",
            "networkDomains",
            "confirmationToken",
            "confirmWriteScopes",
        ],
        "plugins.market.previewGithub" => &["repo", "tag"],
        "plugins.market.installFromGithub" => &[
            "repo",
            "tag",
            "confirmUnverified",
            "permissions",
            "networkDomains",
            "confirmationToken",
            "confirmWriteScopes",
        ],
        "plugins.setAutoUpdate" => &["pluginId", "enabled"],
        _ => return Err(AppError::new(ErrorCode::NotFound, "unknown plugin command")),
    };
    let map = payload.object()?;
    for (key, item) in map {
        let field = key.as_str();
        if !fields.contains(&field) {
            return Err(invalid("unexpected plugin command field", field));
        }
        let text = |max: usize, empty: bool| {
            item.as_str()
                .is_some_and(|s| s.chars().count() <= max && (empty || !s.trim().is_empty()))
        };
        let valid = match field {
            "params" => true,
            "changes" => item.as_array().is_some_and(|a| (1..=32).contains(&a.len())),
            "id" if channel == "plugins.activate" => {
                item.as_str().is_some_and(manifest::valid_contribution_id)
            }
            "kind" => matches!(item.as_str(), Some("command" | "panel")),
            "mode" => matches!(item.as_str(), Some("developer" | "workspace" | "onDemand")),
            "confirmBackground" => item.is_boolean(),
            "pluginId" | "registryId" | "id" => {
                item.as_str().is_some_and(manifest::validate_plugin_id)
            }
            "permissions" => item.as_array().is_some_and(|a| {
                a.len() <= crate::plugins::permissions::PERMISSIONS.len()
                    && a.iter().all(|v| {
                        v.as_str()
                            .is_some_and(crate::plugins::permissions::is_permission)
                    })
            }),
            "networkDomains" | "tags" => item.as_array().is_some_and(|a| {
                let (count, len) = if field == "tags" { (20, 40) } else { (50, 253) };
                a.len() <= count
                    && a.iter().all(|v| {
                        v.as_str()
                            .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= len)
                    })
            }),
            "enable" | "enabled" | "submitted" | "confirmed" | "verifiedOnly" | "force"
            | "confirmWriteScopes" | "confirmUnverified" => item.is_boolean(),
            "projectId" => item.is_null() || text(128, false),
            "method" => text(128, false),
            "confirmationToken" => text(256, false),
            "locale" => text(32, false),
            "requestId" => text(64, false),
            "value" => text(10000, true),
            "theme" => item == "dark" || item == "light",
            "sourcePath" => text(4096, false),
            "name" | "tag" => text(120, false),
            "query" => text(200, true),
            "repo" => text(200, false),
            "interval" => matches!(item.as_str(), Some("off" | "6h" | "12h" | "24h")),
            "registryUrl" | "mirrorPrefix" => text(2048, true),
            "url" => text(2048, false),
            _ => false,
        };
        if !valid {
            return Err(invalid("invalid plugin command field", field));
        }
    }
    Ok(())
}
