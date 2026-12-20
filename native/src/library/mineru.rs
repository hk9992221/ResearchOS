//! MinerU v4. The API token never follows a signed upload or download URL.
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
const API: &str = "https://mineru.net/api/v4/";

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
        || (!download && !STORAGE.is_match(host))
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

pub(super) struct MinerU<'a> {
    pub token: &'a str,
    pub revision: &'a str,
    pub stop: &'a AtomicBool,
    #[cfg(test)]
    pub local_port: Option<u16>,
}

impl MinerU<'_> {
    fn api(&self) -> Result<String> {
        #[cfg(test)]
        if let Some(port) = self.local_port {
            return Ok(format!("http://127.0.0.1:{port}/api/v4/"));
        }
        if cfg!(test) || std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
            return Err(external("MinerU unavailable in an isolated workspace"));
        }
        Ok(API.into())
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
    fn read(&self, mut response: ureq::http::Response<ureq::Body>, limit: u64) -> Result<Vec<u8>> {
        success(&response)?;
        let reader = response.body_mut().as_reader().take(limit + 1);
        let mut bytes = Vec::new();
        Cancellable {
            inner: reader,
            stop: self.stop,
        }
        .read_to_end(&mut bytes)
        .map_err(|_| external("MinerU connection failed"))?;
        if bytes.len() as u64 > limit {
            return Err(external("MinerU result too large"));
        }
        Ok(bytes)
    }

    pub(super) fn parse(
        &self,
        file: Option<Vec<u8>>,
        prior: Option<&str>,
        check: impl Fn() -> Result<()>,
        mut update: impl FnMut(&str, u8) -> Result<()>,
    ) -> Result {
        let api = self.api()?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(120)))
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .build()
            .into();
        let auth = format!("Bearer {}", self.token);
        let batch = if let Some(id) = prior.filter(|id| valid_batch(id)) {
            id.to_owned()
        } else {
            let bytes = file
                .filter(|f| !f.is_empty() && f.len() as u64 <= MAX_PDF)
                .ok_or_else(|| bad("Invalid source PDF"))?;
            check()?;
            let body = json!({"files":[{"name":"paper.pdf","data_id":self.revision}],
                "model_version":"vlm","enable_formula":true,"enable_table":true});
            let grant = agent
                .post(format!("{api}file-urls/batch"))
                .header("Authorization", &auth)
                .header("Content-Type", "application/json")
                .send(body.to_string().as_bytes())
                .map_err(network)?;
            let data = response_data(&self.read(grant, MIB)?)?;
            let id = text(&data, "batch_id");
            let urls = array(&data, "file_urls");
            if !valid_batch(id) || urls.len() != 1 {
                return Err(external("Invalid MinerU grant"));
            }
            let upload = self.file_url(urls[0].as_str().unwrap_or_default(), true)?;
            check()?;
            let mut reader = Cancellable {
                inner: bytes.as_slice(),
                stop: self.stop,
            };
            let response = agent
                .put(upload)
                .header("Content-Length", bytes.len().to_string())
                .send(ureq::SendBody::from_reader(&mut reader))
                .map_err(network)?;
            success(&response)?;
            update(id, 10)?;
            id.to_owned()
        };
        for _ in 0..450 {
            check()?;
            let response = agent
                .get(format!("{api}extract-results/batch/{batch}"))
                .header("Authorization", &auth)
                .header("Content-Type", "application/json")
                .call()
                .map_err(network)?;
            let data = response_data(&self.read(response, MIB)?)?;
            let item = &data["extract_result"][0];
            if item
                .get("data_id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty() && id != self.revision)
            {
                return Err(external("Invalid MinerU result"));
            }
            match text(item, "state") {
                "failed" => return Err(external("MinerU parsing failed")),
                "done" => {
                    let download = self.file_url(text(item, "full_zip_url"), false)?;
                    check()?;
                    let bytes =
                        self.read(agent.get(download).call().map_err(network)?, MAX_RESULT)?;
                    check()?;
                    return decode::document(bytes, self.revision);
                }
                _ => {
                    let progress = &item["extract_progress"];
                    if let (Some(total), Some(pages)) = (
                        progress["total_pages"].as_f64(),
                        progress["extracted_pages"].as_f64(),
                    ) {
                        if total > 0.0 && pages >= 0.0 {
                            update(&batch, 10 + (85.0 * pages / total).round().min(85.0) as u8)?;
                        }
                    }
                }
            }
            // A cancellation should take effect even while the next poll is delayed.
            for _ in 0..40 {
                if self.stop.load(Ordering::Acquire) {
                    return Err(conflict("Cancelled"));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        Err(external("MinerU timed out"))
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
