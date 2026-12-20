//! S3 transport. The CLI receives ciphertext and opaque object names only.
use super::*;
use crate::contracts::CancellationToken;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};
pub trait ObjectStore: Send + Sync {
    fn keys(
        &self,
        r: &Remote,
        prefix: &str,
        token: &CancellationToken,
    ) -> Result<Vec<String>, AppError>;
    fn get(
        &self,
        r: &Remote,
        key: &str,
        limit: usize,
        token: &CancellationToken,
    ) -> Result<Vec<u8>, AppError>;
    /// Atomic create. False means the object already existed.
    fn put(
        &self,
        r: &Remote,
        key: &str,
        data: &[u8],
        token: &CancellationToken,
    ) -> Result<bool, AppError>;
}
pub(super) struct Aws;
fn error() -> AppError {
    AppError::new(ErrorCode::ExternalUnavailable, "S3 request failed")
}
impl Remote {
    pub(super) fn cloud(&self) -> bool {
        self.endpoint.is_empty() || self.endpoint.starts_with("https://")
    }
    pub(super) fn validate_s3(&self) -> Result<(), AppError> {
        for (v, re) in [
            (&self.bucket, r"^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$"),
            (&self.prefix, r"^[A-Za-z0-9_][A-Za-z0-9_/-]{0,179}$"),
            (&self.region, r"^[a-z0-9][a-z0-9-]{0,62}$"),
            (&self.profile, r"^[a-zA-Z0-9_][a-zA-Z0-9._-]{0,100}$"),
        ] {
            if !regex::Regex::new(re).unwrap().is_match(v) {
                return Err(backup_error("Invalid S3 configuration"));
            }
        }
        if !self.endpoint.is_empty() {
            let url =
                url::Url::parse(&self.endpoint).map_err(|_| backup_error("Invalid S3 endpoint"))?;
            if self.endpoint.len() > 512
                || url.scheme() != "https"
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(backup_error("Invalid S3 endpoint"));
            }
        }
        Ok(())
    }
    fn key(&self, key: &str) -> String {
        format!("{}/{}", self.prefix.trim_end_matches('/'), key)
    }
    fn call(
        &self,
        op: &str,
        args: &[&str],
        token: &CancellationToken,
    ) -> Result<Option<Value>, AppError> {
        token.check()?;
        // Isolated profiles cannot resolve the OS user's cloud configuration.
        if std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
            return Err(error());
        }
        let mut cmd = Command::new("aws");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.args([
            "--no-cli-pager",
            "--no-cli-auto-prompt",
            "--no-paginate",
            "--output",
            "json",
            "--profile",
            &self.profile,
            "--region",
            &self.region,
        ]);
        if !self.endpoint.is_empty() {
            cmd.args(["--endpoint-url", &self.endpoint]);
        }
        let mut child = cmd
            .args(["s3api", op, "--bucket", &self.bucket])
            .args(args)
            .env("AWS_RETRY_MODE", "standard")
            .env("AWS_MAX_ATTEMPTS", "3")
            .env("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    AppError::new(ErrorCode::ExternalUnavailable, "AWS CLI v2 unavailable")
                } else {
                    error()
                }
            })?;
        let out = stream(child.stdout.take().ok_or_else(error)?);
        let err = stream(child.stderr.take().ok_or_else(error)?);
        let started = Instant::now();
        let status = loop {
            if token.is_cancelled() || started.elapsed() > Duration::from_secs(120) {
                let _ = child.kill();
                let _ = child.wait();
                token.check()?;
                return Err(error());
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(Duration::from_millis(40)),
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error());
                }
            }
        };
        let stdout = out.join().map_err(|_| error())??;
        let stderr = err.join().map_err(|_| error())??;
        if !status.success() {
            if op == "put-object" && String::from_utf8_lossy(&stderr).contains("PreconditionFailed")
            {
                return Ok(None);
            }
            return Err(error());
        }
        if op == "get-object" {
            return Ok(Some(Value::Null));
        }
        serde_json::from_slice(&stdout)
            .map(Some)
            .map_err(|_| error())
    }
}
fn stream(
    reader: impl Read + Send + 'static,
) -> std::thread::JoinHandle<Result<Vec<u8>, AppError>> {
    std::thread::spawn(move || {
        let max = 4 * 1024 * 1024;
        let mut buffer = vec![];
        reader
            .take(max + 1)
            .read_to_end(&mut buffer)
            .map_err(|_| error())?;
        if buffer.len() > max as usize {
            return Err(error());
        }
        Ok(buffer)
    })
}
impl ObjectStore for Aws {
    fn keys(
        &self,
        r: &Remote,
        prefix: &str,
        token: &CancellationToken,
    ) -> Result<Vec<String>, AppError> {
        let start = r.key(prefix);
        let mut cursor = String::new();
        let mut keys = vec![];
        let mut seen = std::collections::HashSet::new();
        loop {
            let mut args = vec!["--prefix", &start, "--max-keys", "500"];
            if !cursor.is_empty() {
                args.extend(["--continuation-token", cursor.as_str()]);
            }
            let page = r.call("list-objects-v2", &args, token)?.ok_or_else(error)?;
            if let Some(list) = page.get("Contents") {
                for entry in list.as_array().ok_or_else(error)? {
                    let key = entry["Key"].as_str().ok_or_else(error)?;
                    if let Some(suffix) = key.strip_prefix(&start) {
                        keys.push(format!("{prefix}{suffix}"))
                    }
                }
            }
            if !page["IsTruncated"].as_bool().ok_or_else(error)? {
                return Ok(keys);
            }
            cursor = page["NextContinuationToken"]
                .as_str()
                .filter(|x| !x.is_empty() && !x.starts_with('-'))
                .ok_or_else(error)?
                .to_owned();
            if !seen.insert(cursor.clone()) {
                return Err(error());
            }
        }
    }
    fn put(
        &self,
        r: &Remote,
        key: &str,
        data: &[u8],
        token: &CancellationToken,
    ) -> Result<bool, AppError> {
        let tmp = tempfile::tempdir().map_err(|_| error())?;
        let file = tmp.path().join("encrypted");
        write_synced(&file, data)?;
        let hash = STANDARD.encode(ring::digest::digest(&ring::digest::SHA256, data).as_ref());
        let resp = r.call(
            "put-object",
            &[
                "--key",
                &r.key(key),
                "--body",
                file.to_str().ok_or_else(error)?,
                "--if-none-match",
                "*",
                "--checksum-sha256",
                &hash,
            ],
            token,
        )?;
        let Some(resp) = resp else { return Ok(false) };
        if resp["ChecksumSHA256"] != hash && self.get(r, key, data.len(), token)? != data {
            return Err(error());
        }
        Ok(true)
    }
    fn get(
        &self,
        r: &Remote,
        key: &str,
        limit: usize,
        token: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        let tmp = tempfile::tempdir().map_err(|_| error())?;
        let file = tmp.path().join("encrypted");
        r.call(
            "get-object",
            &[
                "--key",
                &r.key(key),
                "--range",
                &format!("bytes=0-{limit}"),
                file.to_str().ok_or_else(error)?,
            ],
            token,
        )?;
        if file.metadata().map_err(|_| error())?.len() > limit as u64 {
            return Err(error());
        }
        fs::read(file).map_err(|_| error())
    }
}
