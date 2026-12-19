//! Plugin permission vocabulary and grant rules.
//!
//! A faithful port of `packages/core/src/modules/plugins/permissions.ts`: the
//! same closed set, the same "declared by the manifest" ceiling, the same
//! write-scope confirmation rule and the same network allow-list grammar. The
//! Rust side never trusts a scope name coming from the renderer; grants are
//! re-read from the database on every RPC call.

use std::collections::BTreeSet;

use crate::contracts::{AppError, ErrorCode};

/// `PLUGIN_PERMISSIONS` in `packages/shared/src/plugin-api.ts`, in order.
pub const PERMISSIONS: &[&str] = &[
    "projects.read",
    "projects.write",
    "notes.read",
    "notes.write",
    "literature.read",
    "literature.write",
    "ideas.read",
    "ideas.write",
    "experiments.read",
    "experiments.write",
    "kanban.read",
    "kanban.write",
    "weekly.read",
    "weekly.write",
    "search.read",
    "files.read",
    "files.watch",
    "files.blobs",
    "network",
    "clipboard",
    "notifications",
    "ai.use",
    "ui.prompt",
    "relations.read",
    "relations.write",
];

/// Scopes whose grant needs an explicit extra acknowledgement.
pub const SENSITIVE: &[&str] = &[
    "files.read",
    "files.watch",
    "files.blobs",
    "ai.use",
    "network",
    "ui.prompt",
];

pub const MAX_NETWORK_DOMAINS: usize = 50;

pub fn is_permission(value: &str) -> bool {
    PERMISSIONS.contains(&value)
}

pub fn is_write_permission(value: &str) -> bool {
    value.ends_with(".write")
}

pub fn is_sensitive_permission(value: &str) -> bool {
    SENSITIVE.contains(&value)
}

/// Rejects scopes the manifest never declared; keeps the declared order.
pub fn normalize_granted(
    declared: &[String],
    requested: &[String],
) -> Result<Vec<String>, AppError> {
    let mut accepted: BTreeSet<&str> = BTreeSet::new();
    for permission in requested {
        if !is_permission(permission) {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                format!("unknown permission {permission}"),
            )
            .detail("field", "permissions"));
        }
        if !declared.iter().any(|scope| scope == permission) {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                format!("plugin does not declare permission {permission}"),
            )
            .detail("field", "permissions")
            .detail("permission", permission.clone()));
        }
        accepted.insert(permission.as_str());
    }
    Ok(declared
        .iter()
        .filter(|scope| accepted.contains(scope.as_str()))
        .cloned()
        .collect())
}

fn valid_domain(domain: &str) -> bool {
    let body = domain.strip_prefix("*.").unwrap_or(domain);
    if body.is_empty() || body.len() > 253 {
        return false;
    }
    for label in body.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return false;
        }
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return false;
        }
    }
    true
}

/// Normalizes and validates a network allow-list; `INVALID_ARGUMENT` on error.
pub fn normalize_network_domains(input: Option<&[String]>) -> Result<Vec<String>, AppError> {
    let Some(input) = input else {
        return Ok(Vec::new());
    };
    if input.len() > MAX_NETWORK_DOMAINS {
        return Err(AppError::new(
            ErrorCode::InvalidArgument,
            format!("at most {MAX_NETWORK_DOMAINS} network domains"),
        )
        .detail("field", "networkDomains"));
    }
    let mut out: Vec<String> = Vec::new();
    for raw in input {
        let domain = raw.trim().to_lowercase();
        if domain.is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "network domain must not be empty",
            )
            .detail("field", "networkDomains"));
        }
        if domain.contains('/') || domain.contains("://") || domain.contains(':') {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "network domain must be a bare host name, without scheme, port or path",
            )
            .detail("field", "networkDomains")
            .detail("domain", raw.clone()));
        }
        if !valid_domain(&domain) {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                format!("invalid network domain {raw:?}"),
            )
            .detail("field", "networkDomains")
            .detail("domain", raw.clone()));
        }
        if !out.contains(&domain) {
            out.push(domain);
        }
    }
    Ok(out)
}

/// Exact host, or `*.example.com` matching one-or-more subdomain labels.
pub fn is_host_allowed(host: &str, domains: &[String]) -> bool {
    let target = host.trim().to_lowercase();
    if target.is_empty() {
        return false;
    }
    for domain in domains {
        if *domain == target {
            return true;
        }
        if let Some(suffix) = domain.strip_prefix("*.") {
            if target.ends_with(&format!(".{suffix}")) && target.len() > suffix.len() + 1 {
                return true;
            }
        }
    }
    false
}

pub fn assert_permission(plugin_id: &str, granted: &[String], scope: &str) -> Result<(), AppError> {
    if granted.iter().any(|item| item == scope) {
        return Ok(());
    }
    Err(AppError::new(
        ErrorCode::Forbidden,
        format!("plugin {plugin_id} has not been granted {scope}"),
    )
    .detail("pluginId", plugin_id.to_owned())
    .detail("permission", scope.to_owned()))
}

/// Scopes granted now that were not granted before and need a human prompt.
pub fn newly_granted_write_scopes(previous: &[String], next: &[String]) -> Vec<String> {
    next.iter()
        .filter(|scope| is_write_permission(scope) && !previous.iter().any(|old| old == *scope))
        .cloned()
        .collect()
}

/// Contribution scopes: explicit list, else the manifest's whole set.
pub fn contribution_scopes(
    declared: &[String],
    explicit: Option<&[String]>,
) -> Result<Vec<String>, AppError> {
    let scopes = explicit.unwrap_or(declared);
    for scope in scopes {
        if !declared.iter().any(|item| item == scope) {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                format!("contribution requests undeclared permission {scope}"),
            )
            .detail("field", "contributes")
            .detail("permission", scope.clone()));
        }
    }
    Ok(scopes.to_vec())
}

pub fn scopes_satisfied(required: &[String], granted: &[String]) -> bool {
    required
        .iter()
        .all(|scope| granted.iter().any(|item| item == scope))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn grants_stay_inside_the_manifest() {
        let declared = scopes(&["literature.read", "notes.write"]);
        assert_eq!(
            normalize_granted(&declared, &scopes(&["notes.write", "literature.read"])).unwrap(),
            declared
        );
        let denied = normalize_granted(&declared, &scopes(&["clipboard"])).unwrap_err();
        assert_eq!(denied.code(), ErrorCode::InvalidArgument);
        let unknown = normalize_granted(&declared, &scopes(&["root.shell"])).unwrap_err();
        assert_eq!(unknown.code(), ErrorCode::InvalidArgument);
    }

    #[test]
    fn network_domains_are_bare_hosts() {
        assert_eq!(
            normalize_network_domains(Some(&scopes(&["Example.COM", "*.arxiv.org"]))).unwrap(),
            scopes(&["example.com", "*.arxiv.org"])
        );
        for bad in [
            "https://example.com",
            "example.com:443",
            "a/b",
            "-bad.com",
            "",
        ] {
            assert!(
                normalize_network_domains(Some(&scopes(&[bad]))).is_err(),
                "{bad}"
            );
        }
        assert!(is_host_allowed("cdn.arxiv.org", &scopes(&["*.arxiv.org"])));
        assert!(!is_host_allowed("arxiv.org", &scopes(&["*.arxiv.org"])));
    }

    #[test]
    fn write_scopes_need_a_fresh_confirmation() {
        assert_eq!(
            newly_granted_write_scopes(
                &scopes(&["notes.write"]),
                &scopes(&["notes.write", "ideas.write"])
            ),
            scopes(&["ideas.write"])
        );
    }
}
