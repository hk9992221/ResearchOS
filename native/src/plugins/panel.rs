//! The plugin panel surface: `plugin://<id>/...` assets, the sandboxed frame
//! document, the frame bridge and the panel-window identity rules.
//!
//! Ported from `packages/desktop/src/main/plugins/protocol.ts` so the Electron
//! build and the native build serve byte-identical panels. A panel is a
//! sandboxed frame: it sees `window.pluginBridge` only — never Node, the host
//! DOM, `window.researchos`, `invoke`, the filesystem or a shell. Its window
//! label is the only thing the native side trusts about it.

use std::path::{Component, Path, PathBuf};

use crate::contracts::{AppError, ErrorCode};

use super::manifest::{Manifest, PanelContribution, MAX_ASSET_BYTES};
use super::permissions::scopes_satisfied;

pub const PLUGIN_SCHEME: &str = "plugin";
pub const HOST_PREFIX: &str = "__host__";
pub const INTERACTIVE_TIMEOUT_MS: u64 = 5 * 60_000;
pub const AI_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_TIMEOUT_MS: u64 = 15_000;

pub const PLUGIN_CSP: &str =
    "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob:; font-src 'self' data:; connect-src 'none'; object-src 'none'; \
base-uri 'none'; form-action 'none'";

/// One resolved `plugin://` response.
#[derive(Clone, Debug)]
pub struct PluginAsset {
    pub plugin_id: String,
    pub mime: String,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct PanelError {
    pub status: u16,
    pub message: String,
}

impl PanelError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

fn mime_for(extension: &str) -> &'static str {
    match extension {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn percent_decode(value: &str) -> Result<String, PanelError> {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(PanelError::new(400, "invalid URL encoding"));
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                .map_err(|_| PanelError::new(400, "invalid URL encoding"))?;
            let byte = u8::from_str_radix(hex, 16)
                .map_err(|_| PanelError::new(400, "invalid URL encoding"))?;
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| PanelError::new(400, "invalid URL encoding"))
}

/// Decodes one `plugin://` path into a relative asset path. Empty segments,
/// `.`/`..`, backslashes and NUL are refused before any filesystem access.
pub fn decode_asset_path(pathname: &str) -> Result<String, PanelError> {
    if pathname.starts_with("//") || pathname.contains("//") {
        return Err(PanelError::new(
            403,
            "plugin asset path has an empty segment",
        ));
    }
    let decoded = percent_decode(pathname)?;
    if decoded.contains('\\') || decoded.contains('\0') {
        return Err(PanelError::new(400, "invalid plugin asset path"));
    }
    let relative = decoded.trim_start_matches('/');
    if relative.is_empty() {
        return Err(PanelError::new(404, "plugin asset path is empty"));
    }
    for segment in relative.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(PanelError::new(
                403,
                "plugin asset path escapes the plugin root",
            ));
        }
    }
    Ok(relative.to_owned())
}

fn inside(root: &Path, candidate: &Path) -> bool {
    let mut depth: i32 = 0;
    let root_components: Vec<Component<'_>> = root.components().collect();
    let candidate_components: Vec<Component<'_>> = candidate.components().collect();
    if candidate_components.len() < root_components.len() {
        return false;
    }
    for (index, component) in root_components.iter().enumerate() {
        if candidate_components[index] != *component {
            return false;
        }
    }
    for component in &candidate_components[root_components.len()..] {
        match component {
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => depth += 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

fn read_plugin_file(
    plugins_root: &Path,
    plugin_id: &str,
    relative: &str,
) -> Result<Vec<u8>, PanelError> {
    let root = plugins_root.join(plugin_id);
    if !std::fs::symlink_metadata(plugins_root).is_ok_and(|m| m.is_dir())
        || !std::fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir())
    {
        return Err(PanelError::new(
            403,
            "plugin folder must be a real directory",
        ));
    }
    let real_root = std::fs::canonicalize(&root)
        .map_err(|_| PanelError::new(404, format!("plugin {plugin_id} is not installed")))?;
    let target: PathBuf = relative
        .split('/')
        .fold(real_root.clone(), |path, segment| path.join(segment));
    if !inside(&real_root, &target) {
        return Err(PanelError::new(403, "plugin asset escapes the plugin root"));
    }
    let metadata = std::fs::symlink_metadata(&target)
        .map_err(|_| PanelError::new(404, format!("plugin asset not found: {relative}")))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(PanelError::new(403, "plugin assets must be regular files"));
    }
    let real_target = std::fs::canonicalize(&target)
        .map_err(|_| PanelError::new(404, format!("plugin asset not found: {relative}")))?;
    if !inside(&real_root, &real_target) {
        return Err(PanelError::new(403, "plugin asset escapes the plugin root"));
    }
    if metadata.len() > MAX_ASSET_BYTES {
        return Err(PanelError::new(413, "plugin asset is too large"));
    }
    std::fs::read(&real_target)
        .map_err(|_| PanelError::new(404, format!("plugin asset not found: {relative}")))
}

fn asset_headers() -> Vec<(String, String)> {
    vec![
        ("Content-Security-Policy".into(), PLUGIN_CSP.to_owned()),
        ("X-Content-Type-Options".into(), "nosniff".into()),
        ("Cache-Control".into(), "no-store".into()),
        // The panel frame is sandboxed (opaque origin), so `type="module"`
        // scripts are fetched cross-origin and need this to load at all.
        ("Access-Control-Allow-Origin".into(), "*".into()),
    ]
}

/// Resolves `plugin://<id>/<path>` (with an optional query string) to a real
/// asset or one of the two generated host documents.
pub fn resolve_asset(plugins_root: &Path, url: &str) -> Result<PluginAsset, PanelError> {
    let Some(rest) = url.strip_prefix("plugin://") else {
        return Err(PanelError::new(400, "not a plugin URL"));
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(PanelError::new(400, "plugin URL has no plugin id"));
    }
    if authority.contains('@') || authority.contains(':') {
        return Err(PanelError::new(
            400,
            "plugin URLs carry no credentials or port",
        ));
    }
    let plugin_id = authority.to_owned();
    if !super::manifest::validate_plugin_id(&plugin_id) {
        return Err(PanelError::new(400, "invalid plugin id in plugin URL"));
    }
    let (pathname, query) = match path_and_query.find('?') {
        Some(index) => (&path_and_query[..index], Some(&path_and_query[index + 1..])),
        None => (path_and_query, None),
    };
    if pathname.is_empty() {
        return Err(PanelError::new(404, "plugin asset path is empty"));
    }
    let relative = decode_asset_path(pathname)?;
    let headers = asset_headers();
    if relative == format!("{HOST_PREFIX}/iframe.html") {
        let entry = query
            .and_then(|query| {
                query.split('&').find_map(|pair| {
                    let (key, value) = pair.split_once('=')?;
                    (key == "entry").then(|| percent_decode(value).ok())
                })
            })
            .flatten()
            .filter(|entry| !entry.is_empty())
            .ok_or_else(|| PanelError::new(400, "iframe entry is required"))?;
        let entry_path = decode_asset_path(&format!("/{entry}"))?;
        read_plugin_file(plugins_root, &plugin_id, &entry_path)?;
        return Ok(PluginAsset {
            plugin_id,
            mime: mime_for("html").to_owned(),
            body: build_frame_html(&entry_path).into_bytes(),
            headers,
        });
    }
    if relative == format!("{HOST_PREFIX}/bridge.js") {
        return Ok(PluginAsset {
            plugin_id,
            mime: mime_for("js").to_owned(),
            body: PANEL_BRIDGE_SCRIPT.as_bytes().to_vec(),
            headers,
        });
    }
    if relative.starts_with(&format!("{HOST_PREFIX}/")) {
        return Err(PanelError::new(404, "unknown host asset"));
    }
    let body = read_plugin_file(plugins_root, &plugin_id, &relative)?;
    let extension = Path::new(&relative)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_lowercase();
    Ok(PluginAsset {
        plugin_id,
        mime: mime_for(&extension).to_owned(),
        body,
        headers,
    })
}

/// The webview uses a shared protocol host, with a per-plugin URL prefix.
/// Only the registered panel entry may be used as a top-level frame document.
pub fn resolve_web_asset(
    plugins_root: &Path,
    id: &str,
    path: &str,
    entry: &str,
) -> Result<PluginAsset, PanelError> {
    if !super::manifest::validate_plugin_id(id) {
        return Err(PanelError::new(403, "invalid plugin id"));
    }
    let (raw, query) = path.split_once('?').unwrap_or((path, ""));
    let relative = decode_asset_path(raw)?;
    let frame = relative == "__host__/iframe.html";
    if frame {
        let requested = query
            .strip_prefix("entry=")
            .filter(|v| !v.contains('&'))
            .ok_or_else(|| PanelError::new(403, "invalid panel entry"))?;
        if percent_decode(requested)? != entry || entry.contains('%') {
            return Err(PanelError::new(403, "unregistered panel entry"));
        }
    } else if !matches!(
        relative
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "js" | "mjs" | "css" | "svg" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "woff" | "woff2"
    ) {
        return Err(PanelError::new(403, "invalid panel asset type"));
    }
    let mut asset = resolve_asset(plugins_root, &format!("plugin://{id}/{path}"))?;
    if frame {
        let mut html = build_frame_html(entry).replace("src=\"/", &format!("src=\"/{id}/"));
        if plugins_root.join(id).join("style.css").is_file() {
            html = html.replace(
                "</head>",
                &format!("<link rel=\"stylesheet\" href=\"/{id}/style.css\"></head>"),
            );
        }
        asset.body = html.into_bytes();
    }
    Ok(asset)
}

/// The sandboxed document that hosts `renderer.js`.
pub fn build_frame_html(entry: &str) -> String {
    let safe_entry = entry
        .split('/')
        .map(|segment| {
            segment
                .bytes()
                .map(|byte| {
                    if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                        (byte as char).to_string()
                    } else {
                        format!("%{byte:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/");
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\n<style>\n\
  :root {{ color-scheme: light dark; font-family: system-ui, sans-serif; }}\n\
  html, body {{ margin: 0; padding: 0; background: transparent; color: inherit; }}\n\
  #plugin-root {{ padding: 8px; overflow: auto; }}\n</style>\n</head>\n<body>\n\
<div id=\"plugin-root\"></div>\n<script src=\"/__host__/bridge.js\"></script>\n\
<script type=\"module\" src=\"/{entry}\"></script>\n</body>\n</html>",
        csp = PLUGIN_CSP.replace('"', "&quot;"),
        entry = safe_entry
    )
}

/// The frame-side bridge: request/onEvent/resize and nothing else. Timeouts
/// match the host budgets so a slow dialog is not cut off at 15 s.
pub const PANEL_BRIDGE_SCRIPT: &str = r#"(() => {
  const pending = new Map();
  const listeners = new Set();
  let port = null;
  let sequence = 0;
  function sendRequest(method, params) {
    if (!port) return Promise.reject(new Error('plugin bridge is not connected'));
    if (typeof method !== 'string' || method === '') return Promise.reject(new TypeError('method must be a string'));
    sequence += 1;
    const requestId = 'frame-' + sequence;
    const timeout = method === 'ui.confirm' || method === 'ui.prompt'
      ? 301000
      : (method === 'ai.complete' || method === 'ai.summarize' ? 61000 : 15000);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(requestId);
        reject(new Error('plugin RPC timed out'));
      }, timeout);
      pending.set(requestId, { resolve, reject, timer });
      port.postMessage({ type: 'request', requestId, method, params });
    });
  }
  window.pluginBridge = Object.freeze({
    request: sendRequest,
    onEvent(handler) {
      if (typeof handler !== 'function') throw new TypeError('onEvent requires a function');
      listeners.add(handler);
      return () => listeners.delete(handler);
    },
    resize(width, height) {
      if (!Number.isFinite(width) || !Number.isFinite(height)) throw new TypeError('resize requires finite numbers');
      if (port) port.postMessage({ type: 'resize', width, height });
    }
  });
  window.addEventListener('message', (event) => {
    if (event.source !== window.parent) return;
    if (!event.data || event.data.type !== 'plugin:init') return;
    const next = event.ports && event.ports[0];
    if (!next) return;
    port = next;
    port.start();
    port.onmessage = (messageEvent) => {
      const message = messageEvent.data;
      if (!message) return;
      if (message.type === 'response') {
        const entry = pending.get(message.requestId);
        if (!entry) return;
        pending.delete(message.requestId);
        clearTimeout(entry.timer);
        if (message.ok) entry.resolve(message.result);
        else entry.reject(new Error(message.error && message.error.message ? message.error.message : 'plugin RPC failed'));
        return;
      }
      if (message.type === 'event' && message.event && typeof message.event.type === 'string') {
        for (const listener of listeners) {
          try { listener(message.event); } catch (error) { console.error(error); }
        }
      }
    };
    if (event.data.locale) document.documentElement.lang = String(event.data.locale);
    const theme = event.data.theme;
    if (theme && typeof theme === 'object') {
      if (theme.mode === 'dark' || theme.mode === 'light') document.documentElement.dataset.theme = theme.mode;
      if (theme.tokens && typeof theme.tokens === 'object') {
        for (const [key, value] of Object.entries(theme.tokens)) {
          if (key.startsWith('--') && typeof value === 'string') document.documentElement.style.setProperty(key, value);
        }
      }
    }
    window.parent.postMessage({ type: 'plugin:ready', pluginId: event.data.pluginId }, '*');
  });
})();
"#;

/// `plugin://<id>/__host__/iframe.html?entry=<renderer>`.
pub fn frame_url(plugin_id: &str, renderer_entry: &str) -> String {
    let encoded: String = renderer_entry
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    format!("{PLUGIN_SCHEME}://{plugin_id}/{HOST_PREFIX}/iframe.html?entry={encoded}")
}

/// Identity of a plugin panel window. The label is assigned by the native side
/// when the window is created, so it is the one trustworthy statement about
/// which plugin is talking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelWindow {
    pub plugin_id: String,
    pub panel_id: Option<String>,
}

/// `plugin:<pluginId>` or `plugin:<pluginId>:<panelId>`.
pub fn parse_panel_label(label: &str) -> Option<PanelWindow> {
    let rest = label.strip_prefix("plugin:")?;
    let mut parts = rest.splitn(2, ':');
    let plugin_id = parts.next()?.trim();
    if !super::manifest::validate_plugin_id(plugin_id) {
        return None;
    }
    let panel_id = parts
        .next()
        .map(str::trim)
        .filter(|panel| !panel.is_empty() && panel.len() <= 128)
        .map(str::to_owned);
    Some(PanelWindow {
        plugin_id: plugin_id.to_owned(),
        panel_id,
    })
}

/// Scopes one panel may use: the contribution's own list when it declares one,
/// otherwise the plugin's whole manifest set. The caller intersects this with
/// the live grants, so revoking a scope also narrows the open panel.
pub fn panel_scopes(manifest: &Manifest, panel: &PanelWindow) -> Result<Vec<String>, AppError> {
    let mut contributions: Vec<PanelContribution> = manifest.sidebar()?;
    contributions.extend(manifest.inspector()?);
    let selected = match &panel.panel_id {
        Some(panel_id) => contributions
            .into_iter()
            .find(|item| &item.id == panel_id)
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::Forbidden,
                    format!("panel {panel_id} is not declared by plugin {}", manifest.id),
                )
                .detail("pluginId", manifest.id.clone())
                .detail("panelId", panel_id.clone())
            })?,
        None => {
            // A bare plugin window serves the plugin's first declared panel.
            contributions.into_iter().next().ok_or_else(|| {
                AppError::new(
                    ErrorCode::Forbidden,
                    format!("plugin {} declares no panel", manifest.id),
                )
                .detail("pluginId", manifest.id.clone())
            })?
        }
    };
    match selected.permissions {
        Some(scopes) => {
            for scope in &scopes {
                if !manifest.permissions.iter().any(|item| item == scope) {
                    return Err(AppError::new(
                        ErrorCode::InvalidArgument,
                        format!(
                            "panel {} requests undeclared permission {scope}",
                            selected.id
                        ),
                    ));
                }
            }
            Ok(scopes)
        }
        None => Ok(manifest.permissions.clone()),
    }
}

/// Whether a panel may use one RPC method: the method's scope must be inside the
/// panel's own scopes *and* still granted.
pub fn panel_allows(
    panel_scopes: &[String],
    granted: &[String],
    required_scope: Option<&str>,
) -> bool {
    match required_scope {
        None => true,
        Some(scope) => {
            let scoped = panel_scopes.iter().any(|item| item == scope);
            scoped && scopes_satisfied(&[scope.to_owned()], granted)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_paths_cannot_escape() {
        assert_eq!(decode_asset_path("/renderer.js").unwrap(), "renderer.js");
        for bad in ["/../secret", "/a//b", "/a/./b", "/a%5cb", "/%00"] {
            assert!(decode_asset_path(bad).is_err(), "{bad}");
        }
        assert!(resolve_asset(Path::new("/nowhere"), "file:///etc/passwd").is_err());
        assert!(resolve_asset(Path::new("/nowhere"), "plugin://../x/y").is_err());
    }

    #[test]
    fn panel_labels_are_plugin_scoped() {
        assert_eq!(
            parse_panel_label("plugin:org.researchos.reader-plus"),
            Some(PanelWindow {
                plugin_id: "org.researchos.reader-plus".into(),
                panel_id: None
            })
        );
        assert_eq!(
            parse_panel_label("plugin:org.researchos.reader-plus:reader-plus.panel")
                .unwrap()
                .panel_id
                .as_deref(),
            Some("reader-plus.panel")
        );
        assert!(parse_panel_label("main").is_none());
        assert!(parse_panel_label("plugin:Bad.Id").is_none());
    }

    #[test]
    fn frame_url_is_encoded() {
        assert_eq!(
            frame_url("org.example.demo", "renderer.js"),
            "plugin://org.example.demo/__host__/iframe.html?entry=renderer.js"
        );
    }
}
