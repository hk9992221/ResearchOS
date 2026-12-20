//! `ros-asset:` custom-protocol handler (A0 wiring for A4's resource port).
//!
//! The renderer fetches PDFs and note images from `ros-asset://workspace/…`.
//! WebView2 cannot serve unknown schemes directly, so wry rewrites the URL to
//! `http://ros-asset.localhost/workspace/…`; the Tauri Vite build rewrites the
//! renderer's prefix to that form and this handler accepts both spellings for
//! tests and non-Windows builds.
//!
//! Containment and range semantics live in [`crate::library::resource`]; this
//! module only maps HTTP to that port. No file is ever turned into JSON/Base64.

use tauri::http::header::{
    ACCEPT_RANGES, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, ACCESS_CONTROL_MAX_AGE,
    CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, LAST_MODIFIED, RANGE, VARY,
};
use tauri::http::{Method, Request, Response, StatusCode, Uri};
use tauri::{AppHandle, Manager};

use crate::contracts::context::{
    CancellationToken, RequestContext, RequestId, VerifiedWindow, WindowPolicy, MAIN_WINDOW_LABEL,
};
use crate::contracts::error::{AppError, ErrorCode};
use crate::library::resource::{parse_range_header, ByteRange, ResourcePort, WorkspaceFiles};
use crate::AppState;

pub const SCHEME: &str = "ros-asset";
/// Origin of the packaged window. CORS is limited to it so plugin iframes on
/// another origin cannot read workspace files.
const APP_ORIGIN: &str = "http://tauri.localhost";

/// Registers the asynchronous handler on the builder.
pub fn register(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder
        .register_asynchronous_uri_scheme_protocol(SCHEME, |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let label = ctx.webview_label().to_owned();
            // File reads and scans are blocking; never occupy the webview thread.
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(handle(&app, &label, request));
            });
        })
        .register_asynchronous_uri_scheme_protocol("ros-plugin", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let label = ctx.webview_label().to_owned();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(serve_panel(&app, &label, request));
            });
        })
}

fn serve_panel(app: &AppHandle, label: &str, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    use crate::plugins::{panel::resolve_web_asset, store::PluginStore};
    use std::sync::Arc;
    let denied = || problem(StatusCode::FORBIDDEN, "panel not available");
    if label != MAIN_WINDOW_LABEL || request.method() != Method::GET {
        return denied();
    }
    let Some((id, path)) = request
        .uri()
        .path_and_query()
        .and_then(|p| p.as_str().strip_prefix('/'))
        .and_then(|p| p.split_once('/'))
    else {
        return denied();
    };
    let state = app.state::<AppState>();
    let session = state.session();
    let Some(workspace) = session.current() else {
        return denied();
    };
    let store = PluginStore::new(Arc::clone(session));
    let Ok(record) = store.get(&workspace, id) else {
        return denied();
    };
    let Some(entry) = record.renderer.as_deref().filter(|s| !s.is_empty()) else {
        return denied();
    };
    let Ok(dir) = store.plugin_dir(id, &record) else {
        return denied();
    };
    let Some(root) = dir.parent() else {
        return denied();
    };
    if !record.enabled || session.current().as_ref() != Some(&workspace) {
        return denied();
    }
    let asset = match resolve_web_asset(root, id, path, entry) {
        Ok(asset) => asset,
        Err(err) => {
            return problem(
                StatusCode::from_u16(err.status).unwrap_or(StatusCode::FORBIDDEN),
                "panel request rejected",
            )
        }
    };
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, asset.mime);
    for (key, value) in asset.headers {
        response = response.header(key, value);
    }
    response.body(asset.body).unwrap_or_else(|_| denied())
}

/// Synchronous core, split out so it can be unit-tested without Tauri.
pub fn handle(
    app: &AppHandle,
    webview_label: &str,
    request: Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    if webview_label != MAIN_WINDOW_LABEL {
        return problem(
            StatusCode::FORBIDDEN,
            "forbidden: asset protocol is main-window only",
        );
    }
    match *request.method() {
        Method::OPTIONS => preflight(),
        Method::GET | Method::HEAD => serve(app, request),
        _ => problem(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
    }
}

fn serve(app: &AppHandle, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let Some(relative) = relative_path(request.uri()) else {
        return problem(StatusCode::FORBIDDEN, "path escape rejected");
    };
    let state = app.state::<AppState>();
    let session = state.session();
    let (Some(root), Some(workspace)) = (session.root(), session.current()) else {
        return problem(StatusCode::NOT_FOUND, "no workspace is open");
    };
    let relative = if let Some(key) = relative.strip_prefix("reader/") {
        let Some((project, tail)) = key.split_once('/') else {
            return problem(StatusCode::FORBIDDEN, "invalid reader path");
        };
        let Some((paper, revision)) = tail.strip_suffix(".pdf").and_then(|s| s.split_once('/'))
        else {
            return problem(StatusCode::FORBIDDEN, "invalid reader path");
        };
        let library = crate::library::literature::Literature {
            session,
            workspace: &workspace,
        };
        match library.revision_path(project, paper, revision) {
            Ok(relative) => relative,
            Err(_) => {
                return problem(
                    StatusCode::FORBIDDEN,
                    "PDF is not available in this project",
                )
            }
        }
    } else {
        relative
    };
    if session.current().as_ref() != Some(&workspace) || session.root().as_ref() != Some(&root) {
        return problem(StatusCode::FORBIDDEN, "workspace changed");
    }
    let Ok(window) = VerifiedWindow::verify(MAIN_WINDOW_LABEL, &WindowPolicy::default()) else {
        return problem(StatusCode::FORBIDDEN, "window identity rejected");
    };
    let ctx = RequestContext::new(
        window,
        Some(workspace),
        RequestId::next(),
        CancellationToken::new(),
    );

    let files = WorkspaceFiles;
    let meta = match files.meta(&root, &relative) {
        Ok(meta) => meta,
        Err(error) => return port_error(error),
    };
    let range = match request.headers().get(RANGE) {
        None => None,
        Some(value) => match value
            .to_str()
            .ok()
            .and_then(|raw| parse_range_header(raw).ok())
        {
            Some(range) => Some(range),
            None => return unsatisfiable(meta.size, meta.content_type),
        },
    };

    let head = request.method() == Method::HEAD;
    let mut body = Vec::new();
    let (status, offset, length) = if head {
        match range {
            None => (StatusCode::OK, 0u64, meta.size),
            Some(ByteRange { start, length }) if start < meta.size => {
                let length = length.unwrap_or(meta.size - start).min(meta.size - start);
                (StatusCode::PARTIAL_CONTENT, start, length)
            }
            Some(_) => return unsatisfiable(meta.size, meta.content_type),
        }
    } else {
        let mut sink = |chunk: &[u8]| {
            body.extend_from_slice(chunk);
            Ok(())
        };
        let response = match files.read(&ctx, &root, &relative, range, &mut sink) {
            Ok(response) => response,
            Err(error) => return port_error(error),
        };
        let status = if response.status == 416 {
            return unsatisfiable(response.total, response.content_type);
        } else if response.status == 206 {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };
        (status, response.offset, response.length)
    };

    let mut builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, meta.content_type)
        .header(CONTENT_LENGTH, length.to_string())
        .header(ACCEPT_RANGES, "bytes")
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, APP_ORIGIN)
        .header(
            ACCESS_CONTROL_EXPOSE_HEADERS,
            "content-range, accept-ranges, content-length, etag, last-modified",
        )
        .header(VARY, "Origin");
    if !meta.etag.is_empty() {
        builder = builder.header(ETAG, meta.etag.clone());
    }
    if let Some(modified) = meta.last_modified.clone() {
        builder = builder.header(LAST_MODIFIED, modified);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            CONTENT_RANGE,
            format!(
                "bytes {}-{}/{}",
                offset,
                offset + length.saturating_sub(1),
                meta.size
            ),
        );
    }
    builder
        .body(if head { Vec::new() } else { body })
        .unwrap_or_else(|_| problem(StatusCode::INTERNAL_SERVER_ERROR, "response build failed"))
}

/// `workspace` is the only virtual host. On Windows the path already contains
/// `/workspace/…`; on other platforms it is the URI authority.
fn relative_path(uri: &Uri) -> Option<String> {
    let path = uri.path();
    let raw = if uri.host() == Some("workspace") {
        path.trim_start_matches('/')
    } else {
        path.strip_prefix("/workspace/")?
    };
    if raw.is_empty() {
        return None;
    }
    let mut segments = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() {
            return None;
        }
        let decoded = percent_decode(segment)?;
        if decoded == "." || decoded == ".." || decoded.contains('/') || decoded.contains('\\') {
            return None;
        }
        if decoded.contains(':') {
            return None;
        }
        segments.push(decoded);
    }
    if segments.windows(2).any(|parts| {
        let parent = parts[0].trim_end_matches(['.', ' ']);
        (parent.eq_ignore_ascii_case("attachments") || parent.eq_ignore_ascii_case("library"))
            && parts[1]
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case("papers")
    }) {
        return None;
    }
    Some(segments.join("/"))
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1)?;
            let low = *bytes.get(index + 2)?;
            out.push(hex(high)? * 16 + hex(low)?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn preflight() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, APP_ORIGIN)
        .header(ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS")
        .header(ACCESS_CONTROL_ALLOW_HEADERS, "range, if-range")
        .header(
            ACCESS_CONTROL_EXPOSE_HEADERS,
            "content-range, accept-ranges, content-length, etag, last-modified",
        )
        .header(ACCESS_CONTROL_MAX_AGE, "600")
        .header(VARY, "Origin")
        .body(Vec::new())
        .expect("static preflight response")
}

fn unsatisfiable(total: u64, content_type: &'static str) -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::RANGE_NOT_SATISFIABLE)
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_RANGE, format!("bytes */{total}"))
        .header(ACCEPT_RANGES, "bytes")
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, APP_ORIGIN)
        .header(
            ACCESS_CONTROL_EXPOSE_HEADERS,
            "content-range, accept-ranges, content-length, etag, last-modified",
        )
        .header(VARY, "Origin")
        .body(Vec::new())
        .expect("static 416 response")
}

fn port_error(error: AppError) -> Response<Vec<u8>> {
    let status = match error.code() {
        ErrorCode::PathEscape => StatusCode::FORBIDDEN,
        ErrorCode::InvalidArgument => StatusCode::BAD_REQUEST,
        ErrorCode::NotFound | ErrorCode::NoteFileMissing => StatusCode::NOT_FOUND,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    problem(status, error.message())
}

fn problem(status: StatusCode, message: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, APP_ORIGIN)
        .header(VARY, "Origin")
        .body(message.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(raw: &str) -> Uri {
        raw.parse().expect("test uri")
    }

    #[test]
    fn accepts_both_windows_and_native_spellings() {
        assert_eq!(
            relative_path(&uri(
                "http://ros-asset.localhost/workspace/reader/project/a/a.pdf"
            )),
            Some("reader/project/a/a.pdf".to_owned())
        );
        assert_eq!(
            relative_path(&uri("ros-asset://workspace/reader/project/a/a.pdf")),
            Some("reader/project/a/a.pdf".to_owned())
        );
    }

    #[test]
    fn refuses_traversal_absolute_and_encoded_separators() {
        assert_eq!(
            relative_path(&uri("http://ros-asset.localhost/workspace/../secret")),
            None
        );
        assert_eq!(
            relative_path(&uri("http://ros-asset.localhost/workspace/a/%2e%2e/b")),
            None
        );
        assert_eq!(
            relative_path(&uri("http://ros-asset.localhost/workspace/a%2fb")),
            None
        );
        assert_eq!(
            relative_path(&uri("http://ros-asset.localhost/workspace/C%3a/Windows")),
            None
        );
        assert_eq!(
            relative_path(&uri("http://ros-asset.localhost/other/file.pdf")),
            None
        );
        assert_eq!(
            relative_path(&uri("http://ros-asset.localhost/workspace/")),
            None
        );
    }

    #[test]
    fn denies_direct_managed_paths() {
        for path in [
            "ros-asset://workspace/projects/a/attachments/papers/abc.pdf",
            "ros-asset://workspace/library/papers/a/source.pdf",
            "http://ros-asset.localhost/workspace/projects/a/Attachments/%70apers/abc.pdf",
        ] {
            assert_eq!(relative_path(&uri(path)), None);
        }
    }

    #[test]
    fn decodes_percent_escapes_per_segment() {
        assert_eq!(
            relative_path(&uri(
                "http://ros-asset.localhost/workspace/a/%E4%B8%AD%20b.pdf"
            )),
            Some("a/中 b.pdf".to_owned())
        );
    }
}
