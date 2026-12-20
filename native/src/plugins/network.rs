//! Network calls are restricted to the live grant. Redirects are declined.
use super::*;
use crate::plugins::{
    http::{local, unavailable as network_error},
    permissions::is_host_allowed,
};
use serde_json::json;
use std::time::Duration;
pub(super) fn fetch(
    params: &Map<String, Value>,
    domains: &[String],
    bearer: impl FnOnce(&str, &url::Url) -> Result<String, AppError>,
) -> Result<Value, AppError> {
    let url = url::Url::parse(string_param(params, "url")?)
        .map_err(|_| invalid("invalid plugin URL", "url"))?;
    let host = url
        .host_str()
        .ok_or_else(|| invalid("missing hostname", "url"))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || !is_host_allowed(host, domains)
        || !local(&url) && std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some()
    {
        return Err(
            AppError::new(ErrorCode::Forbidden, "plugin network host is not allowed")
                .detail("host", host.to_owned()),
        );
    }
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false);
    if local(&url) {
        config = config.proxy(None)
    }
    let client = ureq::Agent::new_with_config(config.build());
    let mut headers = ureq::http::HeaderMap::new();
    if let Some(value) = params.get("headers") {
        for (name, item) in value
            .as_object()
            .ok_or_else(|| invalid("invalid plugin headers", "headers"))?
        {
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "host"
                    | "connection"
                    | "proxy-authorization"
                    | "content-length"
                    | "transfer-encoding"
            ) || name.len() > 200
            {
                return Err(invalid("invalid request header", "headers"));
            }
            let key = ureq::http::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| invalid("invalid header name", "headers"))?;
            let value = item
                .as_str()
                .filter(|s| s.len() <= 2000)
                .ok_or_else(|| invalid("invalid header value", "headers"))?;
            headers.insert(
                key,
                ureq::http::HeaderValue::from_str(value)
                    .map_err(|_| invalid("invalid header value", "headers"))?,
            );
        }
    }
    let method = match params.get("method") {
        None => "GET",
        Some(v) => v.as_str().unwrap_or(""),
    };
    let mut request = ureq::http::Request::builder()
        .uri(url.as_str())
        .method(method)
        .body(())
        .map_err(network_error)?;
    if !matches!(method, "GET" | "HEAD" | "POST") {
        return Err(invalid("unsupported plugin request method", "method"));
    }
    let token = if let Some(key) = params.get("bearerTokenKey") {
        if headers.contains_key("authorization") {
            return Err(invalid("conflicting authorization headers", "headers"));
        }
        let token = bearer(
            key.as_str()
                .ok_or_else(|| invalid("invalid token key", "bearerTokenKey"))?,
            &url,
        )?;
        let mut value = ureq::http::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| invalid("invalid token", "bearerTokenKey"))?;
        value.set_sensitive(true);
        headers.insert("authorization", value);
        Some(token)
    } else {
        None
    };
    *request.headers_mut() = headers;
    let mut response = client.run(request).map_err(network_error)?;
    if response.status().is_redirection() {
        return Err(AppError::new(
            ErrorCode::Forbidden,
            "plugin redirects are blocked",
        ));
    }
    let redact = |s: &str| match &token {
        Some(secret) => s.replace(secret, "[redacted]"),
        None => s.to_owned(),
    };
    let received: Map<_, _> = response
        .headers()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_string(), json!(redact(v.to_str().ok()?)))))
        .collect();
    let bytes = response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_vec()
        .map_err(network_error)?;
    Ok(
        json!({"status":response.status().as_u16(),"headers":received,"body":redact(&String::from_utf8_lossy(&bytes))}),
    )
}
