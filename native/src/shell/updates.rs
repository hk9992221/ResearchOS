//! Only an exact Setup asset from a freshly checked stable release can be installed.
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

use semver::Version;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::Url;

use super::host::{platform_label, ShellHost};
use crate::contracts::{AppError, ErrorCode, Payload};
use crate::services::credentials::{secrets, KeyringEntry};

const LATEST: &str = "https://api.github.com/repos/hk9992221/ResearchOS/releases/latest";
const DOWNLOADS: &str = "https://github.com/hk9992221/ResearchOS/releases/download";
const FORMATS: &str = include_str!("../../../scripts/release-assets.json");
const MAX_PACKAGE: u64 = 1024 * 1024 * 1024;

fn empty(status: &str) -> Value {
    json!({"status":status,"assets":[]})
}

pub fn select_release(data: &Value, current: &str, target: &str) -> Value {
    let (Some(tag), Some(draft), Some(prerelease), Some(files)) = (
        data["tag_name"].as_str(),
        data["draft"].as_bool(),
        data["prerelease"].as_bool(),
        data["assets"].as_array(),
    ) else {
        return empty("failed");
    };
    if draft || prerelease || tag.contains('-') {
        return empty("unpublished");
    }
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let (Ok(latest), Ok(installed)) = (Version::parse(version), Version::parse(current)) else {
        return empty("failed");
    };
    if !latest.build.is_empty()
        || [latest.major, latest.minor, latest.patch]
            .iter()
            .any(|part| *part > 999_999_999)
    {
        return empty("failed");
    }
    if latest <= installed {
        return json!({"status":"current","version":version,"assets":[]});
    }
    let formats: Value = serde_json::from_str(FORMATS).expect("valid release formats");
    let mut assets = Vec::new();
    for suffix in formats[target]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if target.starts_with("win32-") && !suffix.ends_with("-setup.exe") {
            continue;
        }
        let name = format!("ResearchOS-{version}-{suffix}");
        let Some(file) = files.iter().find(|file| file["name"] == name) else {
            continue;
        };
        let Some(size) = file["size"].as_u64() else {
            continue;
        };
        let Some(digest) = file["digest"]
            .as_str()
            .and_then(|s| s.strip_prefix("sha256:"))
        else {
            continue;
        };
        if file["state"] == "uploaded"
            && (1..=MAX_PACKAGE).contains(&size)
            && digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            assets.push(json!({"name":name,"size":size,"digest":file["digest"]}));
        }
    }
    let status = if assets.is_empty() {
        "unsupported"
    } else {
        "available"
    };
    json!({"status":status,"version":version,"tag":tag,"assets":assets})
}

fn client(seconds: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("ResearchOS/", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(Duration::from_secs(seconds)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .into()
}

fn token_entry() -> KeyringEntry {
    KeyringEntry::new("ResearchOS.Update", "github.com")
}

pub(super) fn token_status() -> Result<Value, AppError> {
    let configured = secrets().get(&token_entry())?.is_some();
    Ok(json!({"configured":configured}))
}

pub(super) fn set_token(payload: Payload) -> Result<Value, AppError> {
    let configured = match payload.object()?.get("token") {
        Some(Value::Null) => {
            secrets().delete(&token_entry())?;
            false
        }
        Some(Value::String(raw)) if valid_token(raw.trim()) => {
            secrets().set(&token_entry(), raw.trim())?;
            true
        }
        _ => {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "Invalid GitHub token",
            ))
        }
    };
    Ok(json!({"configured":configured}))
}

fn valid_token(token: &str) -> bool {
    (1..=1024).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
}

pub fn check() -> Value {
    let latest = LATEST.to_string();
    #[cfg(feature = "qa-fixtures")]
    let latest = super::fixtures::port()
        .map(|port| format!("http://127.0.0.1:{port}/releases/latest"))
        .unwrap_or(latest);
    if std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() && latest == LATEST {
        return empty("failed");
    }
    // Only the fixed release endpoint gets credentials. Redirects are disabled.
    // The isolated fixture uses an in-memory keyring. A locked vault still allows public checks.
    let mut request = client(15)
        .get(&latest)
        .header("Accept", "application/vnd.github+json");
    if let Ok(Some(token)) = secrets().get(&token_entry()) {
        if !valid_token(&token) {
            return empty("unauthorized");
        }
        let Ok(mut auth) = format!("Bearer {token}").parse::<ureq::http::HeaderValue>() else {
            return empty("unauthorized");
        };
        auth.set_sensitive(true);
        request = request.header("Authorization", auth);
    }
    let Ok(mut response) = request.call() else {
        return empty("failed");
    };
    match response.status().as_u16() {
        401 => return empty("unauthorized"),
        403 => {
            let limited = response.headers().contains_key("retry-after")
                || response
                    .headers()
                    .get("x-ratelimit-remaining")
                    .is_some_and(|v| v == "0")
                || response
                    .body_mut()
                    .with_config()
                    .limit(8192)
                    .read_to_string()
                    .is_ok_and(|body| body.to_ascii_lowercase().contains("rate limit"));
            return empty(if limited { "limited" } else { "forbidden" });
        }
        404 => return empty("unpublished"),
        429 => return empty("limited"),
        200 => (),
        _ => return empty("failed"),
    }
    let reader = response
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .reader();
    let Ok(data) = serde_json::from_reader(reader) else {
        return empty("failed");
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    select_release(
        &data,
        env!("CARGO_PKG_VERSION"),
        &format!("{}-{arch}", platform_label()),
    )
}

pub fn allowed_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|parsed| {
        parsed.scheme() == "https"
            && parsed.port().is_none()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && matches!(
                parsed.host_str(),
                Some(
                    "github.com"
                        | "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                )
            )
    })
}

fn package(mut url: String) -> Option<impl Read> {
    let agent = client(15 * 60);
    #[cfg(feature = "qa-fixtures")]
    if let Some(port) = super::fixtures::port() {
        let response = agent
            .get(format!("http://127.0.0.1:{port}/installer"))
            .call()
            .ok()?;
        return (response.status().as_u16() == 200).then(|| response.into_body().into_reader());
    }
    for _ in 0..=4 {
        if !allowed_url(&url) {
            return None;
        }
        let response = agent.get(&url).call().ok()?;
        if response.status().as_u16() == 200 {
            return Some(response.into_body().into_reader());
        }
        if !response.status().is_redirection() {
            return None;
        }
        let redirect = response.headers().get("location")?.to_str().ok()?;
        url = Url::parse(&url).ok()?.join(redirect).ok()?.into();
    }
    None
}

pub fn save_verified(reader: impl Read, path: &Path, size: u64, digest: &str) -> io::Result<Value> {
    save_with_progress(reader, path, size, digest, |_| {})
}

fn verify_stream(
    mut reader: impl Read,
    mut output: impl Write,
    size: u64,
    digest: &str,
    mut progress: impl FnMut(u64),
) -> io::Result<bool> {
    let mut last = 0;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > size {
            return Ok(false);
        }
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
        let percent = (total * 100 / size).min(99);
        if percent > last {
            last = percent;
            progress(percent);
        }
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(total == size && digest.strip_prefix("sha256:") == Some(hex.as_str()))
}

fn save_with_progress(
    reader: impl Read,
    path: &Path,
    size: u64,
    digest: &str,
    progress: impl FnMut(u64),
) -> io::Result<Value> {
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    if !verify_stream(reader, &mut temp, size, digest, progress)? {
        return Ok(json!({"status":"invalid"}));
    }
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(json!({"status":"saved","path":path})),
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
            Ok(json!({"status":"exists"}))
        }
        Err(err) => Err(err.error),
    }
}

#[cfg(windows)]
fn cache_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|base| base.is_absolute())
        .map(|base| base.join("ResearchOS").join("updates"))
}

// Windows may still have the Setup image open when the new app starts.
#[cfg(windows)]
pub(crate) fn clean_installers() {
    let Some(files) = cache_dir().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return;
    };
    for file in files.flatten() {
        let name = file.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("setup-"))
            .and_then(|s| s.strip_suffix(".exe"))
        else {
            continue;
        };
        if uuid::Uuid::parse_str(id).is_ok() && file.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

// Hold a read-only Windows handle through CreateProcess. Reject any replacement
// between the atomic download and opening the installer for execution.
#[cfg(windows)]
fn lock_verified(path: &Path, file: &Value) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(path)
        .ok()?;
    verify_stream(
        &mut handle,
        io::sink(),
        file["size"].as_u64()?,
        file["digest"].as_str()?,
        |_| {},
    )
    .ok()?
    .then_some(handle)
}

fn progress(host: &dyn ShellHost, percent: u64) {
    let payload = serde_json::Map::from_iter([("percent".into(), json!(percent))]);
    if let Ok(event) = crate::contracts::AppEvent::new("app.update.progress", payload) {
        host.emit(&event);
    }
}

pub(super) fn download(
    host: &dyn ShellHost,
    payload: Payload,
    #[cfg(windows)] install: impl FnOnce(&Path) -> Value,
) -> Result<Value, AppError> {
    static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Ok(_guard) = BUSY.try_lock() else {
        return Ok(json!({"status":"busy"}));
    };

    let name = payload
        .as_value()
        .and_then(|p| p["name"].as_str())
        .filter(|n| n.len() <= 128)
        .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "Invalid package name"))?;
    let release = check();
    if matches!(
        release["status"].as_str(),
        Some("failed" | "limited" | "unauthorized" | "forbidden")
    ) {
        return Ok(json!({"status":release["status"]}));
    }
    let Some(file) = release["assets"]
        .as_array()
        .and_then(|files| files.iter().find(|f| f["name"] == name))
    else {
        return Ok(json!({"status":"changed"}));
    };
    #[cfg(windows)]
    let path = {
        let Some(dir) = cache_dir() else {
            return Ok(json!({"status":"failed"}));
        };
        if std::fs::create_dir_all(&dir).is_err() {
            return Ok(json!({"status":"failed"}));
        }
        dir.join(format!("setup-{}.exe", uuid::Uuid::now_v7()))
    };
    #[cfg(not(windows))]
    let path = {
        let picked = host.pick_folder(&super::host::PickFolderRequest::default())?;
        let Some(folder) = picked.paths.first().filter(|_| !picked.canceled) else {
            return Ok(json!({"status":"canceled"}));
        };
        Path::new(folder).join(name)
    };
    if path.exists() {
        return Ok(json!({"status":"exists"}));
    }
    let tag = release["tag"].as_str().unwrap_or_default();
    let Some(reader) = package(format!("{DOWNLOADS}/{tag}/{name}")) else {
        return Ok(json!({"status":"failed"}));
    };
    let result = save_with_progress(
        reader,
        &path,
        file["size"].as_u64().unwrap_or_default(),
        file["digest"].as_str().unwrap_or_default(),
        |percent| progress(host, percent),
    )
    .unwrap_or_else(|_| json!({"status":"failed"}));
    #[cfg(windows)]
    if result["status"] == "saved" {
        let status = if let Some(_lock) = lock_verified(&path, file) {
            progress(host, 100);
            install(&path)
        } else {
            json!({"status":"invalid"})
        };
        if status["status"] != "installing" {
            let _ = std::fs::remove_file(path);
        }
        return Ok(status);
    }
    Ok(result)
}
