//! Manual stable updates. Only exact package names from our release manifest
//! may be requested. A download never executes or replaces an existing file.
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

use semver::Version;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::Url;

use super::host::{platform_label, PickFolderRequest, ShellHost};
use crate::contracts::{AppError, ErrorCode, Payload};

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

pub fn check() -> Value {
    let latest = LATEST.to_string();
    #[cfg(feature = "qa-fixtures")]
    let latest = super::fixtures::port()
        .map(|port| format!("http://127.0.0.1:{port}/releases/latest"))
        .unwrap_or(latest);
    if std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() && latest == LATEST {
        return empty("failed");
    }
    let Ok(mut response) = client(15)
        .get(&latest)
        .header("Accept", "application/vnd.github+json")
        .call()
    else {
        return empty("failed");
    };
    match response.status().as_u16() {
        404 => return empty("unpublished"),
        403 | 429 => return empty("limited"),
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

pub fn save_verified(
    mut reader: impl Read,
    path: &Path,
    size: u64,
    digest: &str,
) -> io::Result<Value> {
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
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
            return Ok(json!({"status":"invalid"}));
        }
        hash.update(&buffer[..count]);
        temp.write_all(&buffer[..count])?;
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if total != size || digest.strip_prefix("sha256:") != Some(hex.as_str()) {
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

pub fn download(host: &dyn ShellHost, payload: Payload) -> Result<Value, AppError> {
    let name = payload
        .as_value()
        .and_then(|p| p["name"].as_str())
        .filter(|n| n.len() <= 128)
        .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "Invalid package name"))?;
    let release = check();
    if matches!(release["status"].as_str(), Some("failed" | "limited")) {
        return Ok(json!({"status":release["status"]}));
    }
    let Some(file) = release["assets"]
        .as_array()
        .and_then(|files| files.iter().find(|f| f["name"] == name))
    else {
        return Ok(json!({"status":"changed"}));
    };
    let picked = host.pick_folder(&PickFolderRequest::default())?;
    let Some(folder) = picked.paths.first().filter(|_| !picked.canceled) else {
        return Ok(json!({"status":"canceled"}));
    };
    let path = Path::new(folder).join(name);
    if path.exists() {
        return Ok(json!({"status":"exists"}));
    }
    let tag = release["tag"].as_str().unwrap_or_default();
    let Some(reader) = package(format!("{DOWNLOADS}/{tag}/{name}")) else {
        return Ok(json!({"status":"failed"}));
    };
    Ok(save_verified(
        reader,
        &path,
        file["size"].as_u64().unwrap_or_default(),
        file["digest"].as_str().unwrap_or_default(),
    )
    .unwrap_or_else(|_| json!({"status":"failed"})))
}
