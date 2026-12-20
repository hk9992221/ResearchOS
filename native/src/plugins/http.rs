//! Bounded, conditional HTTP for plugin registries and release assets.
use crate::contracts::{AppError, ErrorCode};
use std::time::{Duration, Instant};
use url::Url;

pub(super) const OFFICIAL_URL: &str =
    "https://raw.githubusercontent.com/hk9992221/researchos-plugin-registrmain/main/registry.json";
pub(super) const OFFICIAL_CONTENTS: &str =
    "https://api.github.com/repos/hk9992221/researchos-plugin-registrmain/contents/registry.json?ref=main";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

pub struct MarketReply {
    pub etag: Option<String>,
    /// A 304 keeps the previous parsed registry; it never replaces the cache with an empty body.
    pub bytes: Option<Vec<u8>>,
}
pub trait MarketTransport: Send + Sync {
    fn get(&self, url: &str, etag: Option<&str>, limit: u64) -> Result<MarketReply, AppError>;

    fn get_with_timeout(
        &self,
        url: &str,
        etag: Option<&str>,
        limit: u64,
        _timeout: Duration,
    ) -> Result<MarketReply, AppError> {
        self.get(url, etag, limit)
    }
}
pub(super) struct HttpMarket;
pub(super) fn unavailable(msg: impl ToString) -> AppError {
    AppError::new(ErrorCode::ExternalUnavailable, msg.to_string())
}
pub(super) fn timeout_error() -> AppError {
    unavailable("plugin HTTP timeout").detail("timedOut", true)
}

fn transport_error(err: ureq::Error) -> AppError {
    match err {
        ureq::Error::Timeout(_) => timeout_error(),
        ureq::Error::Io(ref io) if io.kind() == std::io::ErrorKind::TimedOut => timeout_error(),
        other => unavailable(other),
    }
}

pub(super) fn status_error(
    status: ureq::http::StatusCode,
    headers: &ureq::http::HeaderMap,
) -> AppError {
    let err = unavailable(format!("plugin request failed with {status}"))
        .detail("status", u64::from(status.as_u16()));
    if status.as_u16() == 429
        || headers
            .get("x-ratelimit-remaining")
            .is_some_and(|v| v == "0")
    {
        err.detail("rateLimited", true)
    } else {
        err
    }
}

#[cfg(any(windows, test))]
pub(super) fn manual_proxy(server: &str, bypass: &str, no_proxy: &str) -> Option<ureq::Proxy> {
    // WinINET accepts one proxy for all protocols or protocol=host:port entries.
    let endpoint = if server.contains('=') {
        server.split(';').find_map(|pair| {
            let (scheme, host) = pair.split_once('=')?;
            scheme
                .trim()
                .eq_ignore_ascii_case("https")
                .then(|| host.trim())
        })?
    } else {
        server.trim()
    };
    if endpoint.is_empty() || endpoint.contains('@') {
        return None;
    }
    let parsed = ureq::Proxy::new(endpoint).ok()?;
    if !matches!(
        parsed.protocol(),
        ureq::ProxyProtocol::Http | ureq::ProxyProtocol::Https
    ) {
        return None;
    }
    let mut proxy = ureq::Proxy::builder(parsed.protocol())
        .host(parsed.host())
        .port(parsed.port());
    for rule in bypass.split(';').chain(no_proxy.split(',')).map(str::trim) {
        if !rule.is_empty() && !rule.eq_ignore_ascii_case("<local>") {
            proxy = proxy.no_proxy(rule.strip_suffix(":443").unwrap_or(rule));
        }
    }
    proxy.build().ok()
}

#[cfg(windows)]
fn windows_market_proxy() -> Option<ureq::Proxy> {
    use winreg::{
        enums::{HKEY_CURRENT_USER, KEY_READ},
        RegKey,
    };
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Internet Settings",
            KEY_READ,
        )
        .ok()?;
    if key.get_value::<u32, _>("ProxyEnable").ok()? != 1 {
        return None;
    }
    let server = key.get_value::<String, _>("ProxyServer").ok()?;
    let bypass = key
        .get_value::<String, _>("ProxyOverride")
        .unwrap_or_default();
    let no_proxy = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    manual_proxy(&server, &bypass, &no_proxy)
}

pub(super) fn local(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}
pub(super) fn remote(raw: &str) -> Result<String, AppError> {
    let invalid = || AppError::new(ErrorCode::InvalidArgument, "expected HTTPS service URL");
    if raw.len() > 2048 || raw.chars().any(char::is_control) {
        return Err(invalid());
    }
    let url = Url::parse(raw.trim()).map_err(|_| invalid())?;
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || !(url.scheme() == "https" || url.scheme() == "http" && local(&url))
    {
        return Err(invalid());
    }
    Ok(url.to_string())
}
impl MarketTransport for HttpMarket {
    fn get(&self, raw: &str, etag: Option<&str>, limit: u64) -> Result<MarketReply, AppError> {
        self.get_with_timeout(raw, etag, limit, REQUEST_TIMEOUT)
    }

    fn get_with_timeout(
        &self,
        raw: &str,
        etag: Option<&str>,
        limit: u64,
        timeout: Duration,
    ) -> Result<MarketReply, AppError> {
        let mut url = Url::parse(&remote(raw)?).map_err(unavailable)?;
        #[cfg(feature = "qa-fixtures")]
        if std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some()
            && std::env::var("RESEARCHOS_TEST_SECRETS").as_deref() == Ok("1")
            && matches!(url.host_str(), Some("api.github.com" | "github.com"))
        {
            if let Some(port) = std::env::var("RESEARCHOS_QA_PORT")
                .ok()
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|p| *p != 0)
            {
                url = Url::parse(&format!(
                    "http://127.0.0.1:{port}/plugin-github/{}{}",
                    url.host_str().unwrap_or_default(),
                    url.path()
                ))
                .map_err(unavailable)?;
            }
        }
        let start = Instant::now();
        for _ in 0..=5 {
            if !local(&url) && std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
                return Err(unavailable(
                    "external plugin services are disabled in isolated mode",
                ));
            }
            let time = timeout
                .checked_sub(start.elapsed())
                .ok_or_else(timeout_error)?;
            let mut config = ureq::Agent::config_builder()
                .timeout_global(Some(time))
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false);
            if local(&url) {
                config = config.proxy(None)
            }
            // Keep the app-wide HTTP policy unchanged. Never apply the Windows
            // fallback to other sources, a mirror or a redirected destination.
            #[cfg(windows)]
            if matches!(raw, OFFICIAL_URL | OFFICIAL_CONTENTS)
                && url.as_str() == raw
                && ureq::Proxy::try_from_env().is_none()
            {
                config = config.proxy(windows_market_proxy());
            }
            let agent = ureq::Agent::new_with_config(config.build());
            let mut request = agent
                .get(url.as_str())
                .header("User-Agent", "ResearchOS/2.0");
            if raw == OFFICIAL_CONTENTS {
                request = request.header("Accept", "application/vnd.github.raw+json");
            }
            if let Some(tag) = etag.filter(|s| !s.is_empty()) {
                request = request.header("If-None-Match", tag)
            } else if raw == OFFICIAL_URL || raw == OFFICIAL_CONTENTS {
                request = request.header("Cache-Control", "no-cache");
            }
            let mut response = request.call().map_err(transport_error)?;
            let status = response.status();
            if status.as_u16() == 304 && etag.is_some() {
                return Ok(MarketReply {
                    bytes: None,
                    etag: etag.map(String::from),
                });
            }
            if status.is_redirection() {
                let target = response
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| unavailable("missing redirect target"))?;
                let next = url.join(target).map_err(unavailable)?;
                remote(next.as_str())?;
                if !local(&url) && local(&next) {
                    return Err(unavailable("refused remote redirect to local service"));
                }
                url = next;
                continue;
            }
            if !status.is_success() {
                return Err(status_error(status, response.headers()));
            }
            let tag = response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            let bytes = response
                .body_mut()
                .with_config()
                .limit(limit)
                .read_to_vec()
                .map_err(transport_error)?;
            return Ok(MarketReply {
                etag: tag,
                bytes: Some(bytes),
            });
        }
        Err(unavailable("too many plugin download redirects"))
    }
}
pub(super) fn fetch(
    client: &dyn MarketTransport,
    raw: &str,
    etag: Option<&str>,
    limit: u64,
    mirror: &str,
) -> Result<MarketReply, AppError> {
    let url = remote(raw)?;
    let official = url == OFFICIAL_URL;
    let use_mirror = !mirror.is_empty()
        && Url::parse(&url).ok().is_some_and(|u| {
            matches!(
                u.host_str(),
                Some(
                    "github.com"
                        | "api.github.com"
                        | "raw.githubusercontent.com"
                        | "objects.githubusercontent.com"
                )
            )
        });
    // Share the existing deadline between the official index, the configured
    // mirror and the same public file on GitHub's Contents API.
    let start = Instant::now();
    let request = |target: &str, tag: Option<&str>, attempts: u32| {
        let timeout = if official {
            REQUEST_TIMEOUT
                .checked_sub(start.elapsed())
                .ok_or_else(timeout_error)?
                / attempts
        } else {
            REQUEST_TIMEOUT
        };
        client.get_with_timeout(target, tag, limit, timeout)
    };
    let attempts = 1 + u32::from(use_mirror) + u32::from(official);
    let result = request(&url, etag, attempts).or_else(|err| {
        let status = err
            .details()
            .and_then(|d| d.get("status"))
            .and_then(serde_json::Value::as_u64);
        if attempts == 1
            || err.code() != ErrorCode::ExternalUnavailable
            || !matches!(
                status,
                None | Some(403 | 408 | 425 | 429 | 500 | 502 | 503 | 504)
            )
        {
            return Err(err);
        }
        // Validators belong to one origin. Always request a complete fallback
        // document and never cache its ETag against the original URL.
        if use_mirror {
            let mirror = remote(&format!("{}/{}", mirror.trim_end_matches('/'), url))
                .and_then(|target| request(&target, None, attempts - 1));
            match mirror {
                Ok(reply) => return fallback_document(reply),
                Err(err) if !official => return Err(err),
                Err(_) => {}
            }
        }
        let primary = err;
        let response = request(OFFICIAL_CONTENTS, None, 1).map_err(|mut err| {
            for key in ["timedOut", "rateLimited"] {
                if primary
                    .details()
                    .and_then(|d| d.get(key))
                    .is_some_and(|v| v == true)
                {
                    err = err.detail(key, true);
                }
            }
            err
        })?;
        fallback_document(response)
    })?;
    if result
        .bytes
        .as_ref()
        .is_some_and(|v| v.len() as u64 > limit)
    {
        return Err(AppError::new(
            ErrorCode::LimitExceeded,
            "plugin response exceeds byte limit",
        ));
    }
    Ok(result)
}

fn fallback_document(mut reply: MarketReply) -> Result<MarketReply, AppError> {
    if reply.bytes.is_none() {
        return Err(unavailable("missing fallback response body"));
    }
    reply.etag = None;
    Ok(reply)
}
