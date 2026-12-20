//! MinerU v4 and Agent v1. The API token never follows a signed upload or download URL.
//! The only alternative origin is a loopback fixture compiled into unit tests.
use super::common::*;
use std::{
    io::Read,
    sync::{
        atomic::{AtomicBool, Ordering},
        LazyLock,
    },
    time::Duration,
};
use url::Url;

mod decode;

const MIB: u64 = 1024 * 1024;
const MAX_RESULT: u64 = 100 * MIB;
pub(super) const MAX_PDF: u64 = 200 * MIB;

fn validate_url(input: &str, upload: bool) -> Result<()> {
    static STORAGE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^mineru(?:-[a-z0-9-]+)?\.oss[-.][a-z0-9-]+\.aliyuncs\.com$").unwrap()
    });
    let url = Url::parse(input).map_err(|_| bad("Invalid MinerU file URL"))?;
    let host = url.host_str().unwrap_or_default();
    let download =
        !upload && (host == "cdn-mineru.openxlab.org.cn" || host.ends_with(".mineru.net"));
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
        || input.contains('\\')
        || input.chars().any(char::is_control)
        || (!download && host != "oss-mineru.openxlab.org.cn" && !STORAGE.is_match(host))
    {
        return Err(bad("Unrecognized MinerU file host"));
    }
    Ok(())
}

fn valid_batch(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

// Never display provider messages, signed URLs, or arbitrary error codes.
fn response_data(bytes: &[u8]) -> Result {
    static CODE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^(?:A[0-9]{4}|-?[0-9]{1,8})$").unwrap());
    let mut v: Value =
        serde_json::from_slice(bytes).map_err(|_| external("Invalid MinerU response"))?;
    if v["code"] == 0 || v["code"] == "0" {
        return Ok(v["data"].take());
    }
    let code = v["code"]
        .as_i64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| text(&v, "code").to_string());
    Err(if CODE.is_match(&code) {
        external(format!("MinerU error {code}"))
    } else {
        external("Invalid MinerU response")
    })
}

fn network(_: ureq::Error) -> AppError {
    external("MinerU connection failed")
}
fn success(response: &ureq::http::Response<ureq::Body>) -> Result<()> {
    if response.status().is_success() {
        Ok(())
    } else {
        Err(external(format!(
            "MinerU HTTP {}",
            response.status().as_u16()
        )))
    }
}

struct Cancellable<'a, R> {
    inner: R,
    stop: &'a AtomicBool,
}

impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stop.load(Ordering::Acquire) {
            return Err(std::io::Error::other("Cancelled"));
        }
        self.inner.read(buf)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Lite,
    #[default]
    Precision,
}

impl Mode {
    pub fn precision(&self) -> bool {
        *self == Self::Precision
    }
    pub fn limit(self) -> (u64, u32) {
        match self {
            Self::Lite => (10 * MIB, 20),
            Self::Precision => (MAX_PDF, 200),
        }
    }
    pub fn accepts(self, size: u64, pages: u32) -> bool {
        let (bytes, limit) = self.limit();
        (1..=bytes).contains(&size) && (1..=limit).contains(&pages)
    }
}

pub(super) const BATCH_SIZE: usize = 50;
pub(super) struct Grant {
    pub id: String,
    pub urls: Vec<String>,
}
pub(super) struct MinerU {
    agent: ureq::Agent,
    token: Option<String>,
    mode: Mode,
    #[cfg(test)]
    local_port: Option<u16>,
}

pub(super) fn pause(duration: Duration, active: impl Fn() -> bool) -> Result<()> {
    let until = std::time::Instant::now()
        + if cfg!(test) {
            Duration::from_millis(25)
        } else {
            duration
        };
    loop {
        if !active() {
            return Err(conflict("Cancelled"));
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

impl MinerU {
    pub fn new(
        mode: Mode,
        token: Option<String>,
        #[cfg(test)] local_port: Option<u16>,
    ) -> Result<Self> {
        if mode.precision() && token.as_deref().is_none_or(str::is_empty) {
            return Err(external("MinerU token missing"));
        }
        Ok(Self {
            mode,
            token: token.filter(|_| mode.precision()),
            #[cfg(test)]
            local_port,
            agent: ureq::Agent::config_builder()
                .timeout_connect(Some(Duration::from_secs(10)))
                .timeout_global(Some(Duration::from_secs(120)))
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false)
                .build()
                .into(),
        })
    }

    fn api(&self) -> Result<String> {
        #[cfg(test)]
        if let Some(port) = self.local_port {
            return Ok(format!("http://127.0.0.1:{port}/api/"));
        }
        if cfg!(test) || std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
            return Err(external("MinerU unavailable in an isolated workspace"));
        }
        Ok("https://mineru.net/api/".into())
    }
    fn file_url(&self, input: &str, upload: bool) -> Result<String> {
        validate_url(input, upload)?;
        #[cfg(test)]
        if let Some(port) = self.local_port {
            let parsed = Url::parse(input).map_err(db)?;
            return Ok(format!("http://127.0.0.1:{port}{}", parsed.path()));
        }
        Ok(input.to_string())
    }
    fn read(
        &self,
        mut response: ureq::http::Response<ureq::Body>,
        limit: u64,
        stop: &AtomicBool,
    ) -> Result<Vec<u8>> {
        success(&response)?;
        let reader = response.body_mut().as_reader().take(limit + 1);
        let mut bytes = Vec::new();
        Cancellable {
            inner: reader,
            stop,
        }
        .read_to_end(&mut bytes)
        .map_err(|_| external("MinerU connection failed"))?;
        if bytes.len() as u64 > limit {
            return Err(external("MinerU result too large"));
        }
        Ok(bytes)
    }

    // Only retry explicit rate-limit refusals. A lost POST response may have
    // already created a task and must not cause a second submission.
    fn request(&self, path: &str, body: Option<Value>, active: impl Fn() -> bool) -> Result {
        let url = format!("{}{path}", self.api()?);
        for attempt in 0..=2 {
            if !active() {
                return Err(conflict("Cancelled"));
            }
            let response = if let Some(data) = &body {
                let mut req = self
                    .agent
                    .post(&url)
                    .header("Content-Type", "application/json");
                if let Some(token) = &self.token {
                    req = req.header("Authorization", format!("Bearer {token}"));
                }
                req.send(data.to_string().as_bytes())
            } else {
                let mut req = self.agent.get(&url);
                if let Some(token) = &self.token {
                    req = req.header("Authorization", format!("Bearer {token}"));
                }
                req.call()
            }
            .map_err(network)?;
            if response.status().as_u16() == 429 && attempt < 2 {
                let wait = response
                    .headers()
                    .get("Retry-After")
                    .and_then(|s| s.to_str().ok()?.parse::<u64>().ok())
                    .unwrap_or(30 << attempt);
                if wait <= 120 {
                    pause(Duration::from_secs(wait.max(1)), &active)?;
                    continue;
                }
            }
            return response_data(&self.read(response, MIB, &AtomicBool::new(false))?);
        }
        Err(external("MinerU HTTP 429"))
    }

    pub fn grant(&self, ids: &[&str], active: impl Fn() -> bool) -> Result<Grant> {
        if ids.is_empty() || ids.len() > BATCH_SIZE || (!self.mode.precision() && ids.len() != 1) {
            return Err(bad("Invalid MinerU batch size"));
        }
        let (id, urls) = match self.mode {
            Mode::Lite => {
                let data = self.request(
                    "v1/agent/parse/file",
                    Some(json!({"file_name":"paper.pdf"})),
                    active,
                )?;
                (
                    text(&data, "task_id").to_owned(),
                    vec![self.file_url(text(&data, "file_url"), true)?],
                )
            }
            Mode::Precision => {
                let files = ids
                    .iter()
                    .map(|id| json!({"name":format!("{id}.pdf"),"data_id":id}))
                    .collect::<Vec<_>>();
                let body = json!({"files":files,"model_version":"vlm","enable_formula":true,"enable_table":true});
                let data = self.request("v4/file-urls/batch", Some(body), active)?;
                let urls = array(&data, "file_urls")
                    .iter()
                    .map(|u| self.file_url(u.as_str().unwrap_or_default(), true))
                    .collect::<Result<Vec<_>>>()?;
                (text(&data, "batch_id").to_owned(), urls)
            }
        };
        if !valid_batch(&id)
            || urls.len() != ids.len()
            || urls.iter().collect::<std::collections::HashSet<_>>().len() != ids.len()
        {
            return Err(external("Invalid MinerU grant"));
        }
        Ok(Grant { id, urls })
    }
    pub fn upload(&self, url: &str, bytes: &[u8], stop: &AtomicBool) -> Result<()> {
        if bytes.is_empty() || bytes.len() as u64 > self.mode.limit().0 {
            return Err(bad("Invalid source PDF"));
        }
        let mut reader = Cancellable { inner: bytes, stop };
        let response = self
            .agent
            .put(url)
            .header("Content-Length", bytes.len().to_string())
            .send(ureq::SendBody::from_reader(&mut reader))
            .map_err(network)?;
        success(&response)
    }
    pub fn poll(&self, id: &str, active: impl Fn() -> bool) -> Result {
        if !valid_batch(id) {
            return Err(external("Invalid MinerU task"));
        }
        let (route, key) = match self.mode {
            Mode::Lite => ("v1/agent/parse", "task_id"),
            Mode::Precision => ("v4/extract-results/batch", "batch_id"),
        };
        let data = self.request(&format!("{route}/{id}"), None, active)?;
        if data.get(key).is_some_and(|v| v != id) {
            return Err(external("Invalid MinerU task"));
        }
        Ok(data)
    }
    pub fn item<'a>(&self, data: &'a Value, rev: &str, multi: bool) -> Result<Option<&'a Value>> {
        if !self.mode.precision() {
            return Ok(Some(data));
        }
        let rows = data["extract_result"]
            .as_array()
            .ok_or_else(|| external("Invalid MinerU result"))?;
        let name = format!("{rev}.pdf");
        let mut matches = rows.iter().filter(|row| {
            let id = text(row, "data_id");
            if !id.is_empty() {
                return id == rev;
            }
            let file = text(row, "file_name");
            file == name || (!multi && rows.len() == 1 && (file.is_empty() || file == "paper.pdf"))
        });
        let found = matches.next();
        if matches.next().is_some() || (!multi && found.is_none() && !rows.is_empty()) {
            return Err(external("Invalid MinerU result"));
        }
        Ok(found)
    }
    pub fn download(&self, item: &Value, revision: &str, stop: &AtomicBool) -> Result {
        let (field, limit) = match self.mode {
            Mode::Lite => ("markdown_url", 16 * MIB),
            Mode::Precision => ("full_zip_url", MAX_RESULT),
        };
        let url = self.file_url(text(item, field), false)?;
        let bytes = self.read(self.agent.get(url).call().map_err(network)?, limit, stop)?;
        if stop.load(Ordering::Acquire) {
            return Err(conflict("Cancelled"));
        }
        match self.mode {
            Mode::Lite => decode::markdown(bytes, revision),
            Mode::Precision => decode::document(bytes, revision),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricts_signed_urls_and_omits_server_messages() {
        assert!(validate_url("https://mineru.oss-cn-shanghai.aliyuncs.com/p?key=1", true).is_ok());
        assert!(validate_url("https://cdn-mineru.openxlab.org.cn/a.zip", false).is_ok());
        for value in [
            "https://untrusted.invalid/upload",
            "https://mineru.oss-cn-shanghai.aliyuncs.com.invalid/p",
            "http://mineru.oss-cn-shanghai.aliyuncs.com/p",
            "https://user@mineru.oss-cn-shanghai.aliyuncs.com/p",
            "https://mineru.oss-cn-shanghai.aliyuncs.com:8443/p",
            "https://cdn-mineru.openxlab.org.cn/upload",
            "https://www.mineru.net/upload",
        ] {
            assert!(validate_url(value, true).is_err());
        }
        for code in [json!(-60012), json!("A0211"), json!("key-private")] {
            let payload = json!({"code":code, "msg":"secret"});
            let e = response_data(payload.to_string().as_bytes()).unwrap_err();
            assert!(!e.message().contains("secret"));
            assert!(!e.message().contains("private"));
            if code != "key-private" {
                assert!(e.message().starts_with("MinerU error "));
            }
        }
    }
}
