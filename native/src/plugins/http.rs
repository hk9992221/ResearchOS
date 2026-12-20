//! Bounded, conditional HTTP for plugin registries and release assets.
use crate::contracts::{AppError, ErrorCode};
use std::time::{Duration, Instant};
use url::Url;

pub struct MarketReply {
    pub etag: Option<String>,
    /// A 304 keeps the previous parsed registry; it never replaces the cache with an empty body.
    pub bytes: Option<Vec<u8>>,
}
pub trait MarketTransport: Send + Sync {
    fn get(&self, url: &str, etag: Option<&str>, limit: u64) -> Result<MarketReply, AppError>;
}
pub(super) struct HttpMarket;
pub(super) fn unavailable(msg: impl ToString) -> AppError {
    AppError::new(ErrorCode::ExternalUnavailable, msg.to_string())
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
            let time = Duration::from_secs(15)
                .checked_sub(start.elapsed())
                .ok_or_else(|| unavailable("plugin HTTP timeout"))?;
            let mut config = ureq::Agent::config_builder()
                .timeout_global(Some(time))
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false);
            if local(&url) {
                config = config.proxy(None)
            }
            let agent = ureq::Agent::new_with_config(config.build());
            let mut request = agent
                .get(url.as_str())
                .header("User-Agent", "ResearchOS/2.0");
            if let Some(tag) = etag.filter(|s| !s.is_empty()) {
                request = request.header("If-None-Match", tag)
            }
            let mut response = request.call().map_err(unavailable)?;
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
                return Err(unavailable(format!("plugin request failed with {status}"))
                    .detail("status", u64::from(status.as_u16())));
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
                .map_err(unavailable)?;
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
    let result = client.get(&url, etag, limit).or_else(|err| {
        let status = err
            .details()
            .and_then(|d| d.get("status"))
            .and_then(serde_json::Value::as_u64);
        let github = Url::parse(&url).ok().is_some_and(|u| {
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
        if mirror.is_empty()
            || !github
            || !matches!(
                status,
                None | Some(403 | 408 | 425 | 429 | 500 | 502 | 503 | 504)
            )
        {
            return Err(err);
        }
        let fallback = remote(&format!("{}/{}", mirror.trim_end_matches('/'), url))?;
        client.get(&fallback, etag, limit)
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
