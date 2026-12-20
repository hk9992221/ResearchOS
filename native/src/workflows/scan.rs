//! Read-only scanning of user-bound experiment directories.
use super::*;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::PathBuf, process::Command};

const DEFAULT_EXCLUDE: &[&str] = &[
    ".git/",
    ".hg/",
    ".svn/",
    "node_modules/",
    ".venv/",
    "venv/",
    "__pycache__/",
    ".mypy_cache/",
    ".pytest_cache/",
    ".ipynb_checkpoints/",
    "wandb/",
    "mlruns/",
    ".cache/",
    "checkpoints/",
];
struct Glob {
    pattern: Regex,
    dir: bool,
    cache: bool,
}
impl Glob {
    fn new(pattern: &str) -> Result<Self> {
        let raw = pattern.trim();
        let dir = raw.ends_with('/');
        let raw = raw.strip_suffix('/').unwrap_or(raw);
        let mut re = String::from("^");
        if !raw.contains('/') {
            re.push_str("(?:.*/)?")
        }
        if raw.starts_with('!') || raw.len() > 4096 {
            return Err(invalid("invalid glob"));
        }
        let mut segments = raw.strip_prefix('/').unwrap_or(raw).split('/').peekable();
        while let Some(part) = segments.next() {
            if part.is_empty() {
                return Err(invalid("empty glob segment"));
            }
            if part == "**" {
                re.push_str(if segments.peek().is_some() {
                    "(?:[^/]+/)*"
                } else {
                    ".*"
                });
                continue;
            }
            let mut chars = part.chars().peekable();
            while let Some(ch) = chars.next() {
                match ch {
                    '*' => re.push_str("[^/]*"),
                    '?' => re.push_str("[^/]"),
                    '[' => {
                        re.push('[');
                        if chars.peek() == Some(&'!') {
                            re.push('^');
                            chars.next();
                        }
                        let group: String = chars.by_ref().take_while(|x| *x != ']').collect();
                        if !part.contains(']') || group.is_empty() {
                            return Err(invalid("invalid character class"));
                        }
                        re.push_str(&group);
                        re.push(']');
                    }
                    _ => re.push_str(&regex::escape(&ch.to_string())),
                }
            }
            if segments.peek().is_some() {
                re.push('/')
            }
        }
        re.push('$');
        Ok(Self {
            pattern: Regex::new(&re).map_err(|_| invalid("invalid glob"))?,
            dir,
            cache: DEFAULT_EXCLUDE.contains(&pattern),
        })
    }
}
pub(super) fn rules(base: &Value, patch: &Value) -> Result {
    let mut result = json!({"include":["**/*"],"exclude":DEFAULT_EXCLUDE,"maxFileBytes":524288,"maxTotalBytes":4194304,"maxFiles":20000,"hashMaxBytes":67108864,"followSymlinks":false,"includeImagesInAi":false});
    for src in [base, patch] {
        if src.is_null() {
            continue;
        }
        if !src.is_object() {
            return Err(invalid("scan rules"));
        }
        for (k, val) in result.as_object_mut().unwrap().iter_mut() {
            if let Some(x) = src.get(k) {
                if val.is_boolean() && !x.is_boolean()
                    || val.is_number() && x.as_u64().unwrap_or(0) == 0
                {
                    return Err(invalid("invalid scan rule"));
                }
                *val = x.clone();
            }
        }
    }
    if result["maxTotalBytes"].as_u64() < result["maxFileBytes"].as_u64() {
        return Err(invalid("maxTotalBytes must cover maxFileBytes"));
    }
    for k in ["include", "exclude"] {
        for text in texts(&result, k)? {
            Glob::new(text)?;
        }
    }
    Ok(result)
}
fn classify(relative: &str) -> (&'static str, Option<&'static str>) {
    let lower = relative.to_lowercase();
    let name = lower.rsplit('/').next().unwrap_or_default();
    let ext = name.rsplit_once('.').map(|x| x.1).unwrap_or("");
    if name.starts_with(".env")
        || name.starts_with("credentials")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || matches!(ext, "pem" | "key" | "pfx" | "p12")
        || name == ".netrc"
    {
        return ("other", Some("secret"));
    }
    let kind = match ext {
        "pt" | "pth" | "ckpt" | "safetensors" | "onnx" | "h5" | "hdf5" | "pkl" | "joblib"
        | "bin" | "gguf" => return ("binary", Some("model_weight")),
        "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "mp4" | "mov" | "avi" => {
            return ("binary", Some("archive_or_media"))
        }
        "parquet" | "arrow" | "feather" | "npz" | "npy" | "sqlite" | "db" => {
            return ("binary", Some("binary"))
        }
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "tiff" | "svg" => {
            return ("image", Some("user_exclude"))
        }
        "ipynb" => "notebook",
        "csv" | "tsv" => "data",
        "json"
            if matches!(
                name,
                "metrics.json"
                    | "results.json"
                    | "result.json"
                    | "scores.json"
                    | "eval.json"
                    | "stats.json"
            ) || lower
                .rsplit_once('/')
                .is_some_and(|(d, _)| d.contains("metric") || d.contains("result")) =>
        {
            "metrics"
        }
        "json" | "toml" | "yaml" | "yml" | "ini" | "cfg" => "config",
        "md" => "readme",
        _ if name.starts_with("readme") => "readme",
        "log" => "log",
        _ if lower.split('/').any(|s| s == "logs") => "log",
        "py" | "go" | "r" | "jl" | "m" | "c" | "cc" | "cpp" | "h" | "hpp" | "java" | "js"
        | "ts" | "tsx" | "jsx" | "sh" | "ps1" | "rs" => "code",
        _ if name.contains("makefile") => "code",
        _ => "other",
    };
    (kind, None)
}
type Check<'a> = &'a dyn Fn() -> Result<()>;
fn hash(path: &Path, limit: u64, check: Check) -> Result<Option<String>> {
    let mut file = fs::File::open(path).map_err(|_| invalid("file unreadable"))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut size = 0;
    loop {
        check()?;
        let n = file.read(&mut buffer).map_err(|_| invalid("read failed"))?;
        if n == 0 {
            break;
        }
        if size == 0 && buffer[..n.min(8192)].contains(&0) {
            return Ok(None);
        }
        size += n as u64;
        if size > limit {
            return Err(invalid("file changed"));
        }
        digest.update(&buffer[..n]);
    }
    if size != limit {
        return Err(invalid("file changed"));
    }
    Ok(Some(
        digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    ))
}
fn listing(path: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(path)
        .map_err(|_| invalid("directory unavailable"))?
        .filter_map(|entry| entry.ok().map(|x| x.path()))
        .collect::<Vec<_>>();
    paths.sort_by(|a, b| b.cmp(a));
    Ok(paths)
}
pub(super) fn plan(
    root: &Path,
    workspace: &Path,
    target: &Value,
    rules: &Value,
    check: Check,
) -> Result {
    let real = root
        .canonicalize()
        .map_err(|_| invalid("directory unavailable"))?;
    if real.starts_with(workspace) {
        return Err(invalid("invalid directory"));
    }
    let filters = |k: &str| {
        texts(rules, k)?
            .into_iter()
            .map(Glob::new)
            .collect::<Result<Vec<_>>>()
    };
    let include = filters("include")?;
    let exclude = filters("exclude")?;
    let mut entries = vec![];
    let mut pruned = vec![];
    let mut warnings = vec![];
    let mut visited = HashSet::from([real.clone()]);
    let mut stack = listing(root)?;
    let mut truncated = false;
    let mut total = 0u64;
    let mut included = 0u64;
    let mut n = 0;
    while let Some(path) = stack.pop() {
        check()?;
        let relative = path
            .strip_prefix(root)
            .map_err(|_| invalid("file path"))?
            .to_string_lossy()
            .replace('\\', "/");
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(info) = fs::symlink_metadata(&path) else {
            pruned.push(json!({"path":relative,"reason":"unreadable"}));
            continue;
        };
        let Ok(resolved) = path.canonicalize() else {
            pruned.push(json!({"path":relative,"reason":"unreadable"}));
            continue;
        };
        if resolved.starts_with(workspace)
            || !resolved.starts_with(&real)
            || (info.is_symlink() && rules["followSymlinks"] != true)
        {
            if entries.len() as u64 >= rules["maxFiles"].as_u64().unwrap_or(20000) {
                truncated = true;
                break;
            }
            entries.push(json!({"path":relative,"kind":"binary","size":0,"mtime":now(),"sha256":null,"hashSkipped":null,"contentEligible":false,"exclusionReason":"symlink_outside","sampled":false}));
            continue;
        }
        let Ok(metadata) = fs::metadata(&resolved) else {
            pruned.push(json!({"path":relative,"reason":"unreadable"}));
            continue;
        };
        let dir = metadata.is_dir();
        let real_relative = resolved
            .strip_prefix(&real)
            .unwrap_or(&resolved)
            .to_string_lossy()
            .replace('\\', "/");
        if matches!(name, ".git" | ".hg" | ".svn")
            || real_relative
                .split('/')
                .any(|x| matches!(x, ".git" | ".hg" | ".svn"))
        {
            pruned.push(json!({"path":format!("{relative}/"),"reason":"cache"}));
            continue;
        }
        if let Some(pattern) = exclude.iter().find(|g| {
            (!g.dir || dir) && (g.pattern.is_match(&relative) || g.pattern.is_match(&real_relative))
        }) {
            pruned.push(json!({"path":if dir{format!("{relative}/")}else{relative},"reason":if pattern.cache{"cache"}else{"user_exclude"}}));
            continue;
        }
        if dir {
            if !visited.insert(resolved) {
                pruned.push(json!({"path":format!("{relative}/"),"reason":"symlink_outside"}));
                continue;
            }
            match listing(&path) {
                Ok(children) => stack.extend(children),
                Err(_) => pruned.push(json!({"path":relative,"reason":"unreadable"})),
            }
            continue;
        }
        if !metadata.is_file() {
            pruned.push(json!({"path":relative,"reason":"unreadable"}));
            continue;
        }
        if !include.is_empty()
            && !include
                .iter()
                .any(|g| !g.dir && g.pattern.is_match(&relative))
        {
            pruned.push(json!({"path":relative,"reason":"user_exclude"}));
            continue;
        }
        if entries.len() as u64 >= rules["maxFiles"].as_u64().unwrap_or(20000) {
            truncated = true;
            break;
        }
        let (mut kind, mut reason) = classify(&relative);
        if let (_, Some(r)) = classify(&real_relative) {
            reason = Some(r)
        }
        let size = metadata.len();
        let mut skipped = None;
        let mut sha = None;
        if size > rules["hashMaxBytes"].as_u64().unwrap_or_default() {
            skipped = Some("too_large")
        } else if kind == "binary" || reason == Some("secret") {
            skipped = Some("binary")
        } else {
            match hash(&resolved, size, check) {
                Ok(Some(digest)) => sha = Some(digest),
                Ok(None) => {
                    kind = "binary";
                    reason = Some("binary");
                    skipped = Some("binary");
                }
                Err(error) if error.code() == ErrorCode::InvalidArgument => {
                    reason = Some("unreadable");
                    if warnings.len() < 100 {
                        warnings.push(
                            json!({"code":"unreadable","path":relative,"message":error.message()}),
                        )
                    }
                }
                Err(error) => return Err(error),
            }
        }
        if reason.is_none() && size > rules["maxFileBytes"].as_u64().unwrap_or_default() {
            reason = Some("too_large")
        }
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| format_timestamp(d.as_millis() as i64))
            .unwrap_or_else(now);
        if reason.is_none() {
            included += size;
            n += 1
        }
        total += size;
        entries.push(json!({"path":relative,"kind":kind,"size":size,"mtime":mtime,"sha256":sha,"hashSkipped":skipped,"contentEligible":reason.is_none(),"exclusionReason":reason,"sampled":false}));
    }
    if truncated {
        warnings.push(json!({"code":"scan_truncated","message":"达到扫描文件数上限"}))
    }
    entries.sort_by(|a, b| s(a, "path").cmp(s(b, "path")));
    pruned.sort_by(|a, b| s(a, "path").cmp(s(b, "path")));
    Ok(
        json!({"target":target,"root":root,"entries":entries,"pruned":pruned,"totalFiles":entries.len(),"totalBytes":total,"includedFiles":n,"includedBytes":included,"contextBytes":included.min(rules["maxTotalBytes"].as_u64().unwrap_or_default()),"warnings":warnings,"truncated":truncated}),
    )
}

fn read(root: &Path, entry: &Value, check: Check) -> Result<Vec<u8>> {
    if entry["contentEligible"] != true || !entry["sha256"].is_string() {
        return Err(invalid("file unavailable"));
    }
    let real = root
        .canonicalize()
        .map_err(|_| invalid("invalid directory"))?;
    let path = root
        .join(req(entry, "path")?)
        .canonicalize()
        .map_err(|_| invalid("invalid path"))?;
    let size = entry["size"].as_u64().ok_or_else(|| invalid("file size"))?;
    if !path.starts_with(real) || size > 128 * 1024 * 1024 || !path.is_file() {
        return Err(invalid("file unavailable"));
    }
    let mut file = fs::File::open(&path).map_err(|_| invalid("file unreadable"))?;
    let before = file.metadata().map_err(|_| invalid("file unavailable"))?;
    if before.len() != size {
        return Err(invalid("file changed"));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    let mut buffer = [0u8; 65536];
    loop {
        check()?;
        let n = file.read(&mut buffer).map_err(|_| invalid("read failed"))?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..n]);
        if bytes.len() > size as usize {
            return Err(invalid("file changed"));
        }
    }
    let after = file.metadata().map_err(|_| invalid("file unavailable"))?;
    if before.modified().ok() != after.modified().ok()
        || bytes.len() != size as usize
        || entry["sha256"] != hex_digest(&bytes)
    {
        return Err(invalid("file changed"));
    }
    Ok(bytes)
}
fn csv_reader<'a>(path: &str, bytes: &'a [u8]) -> csv::Reader<&'a [u8]> {
    csv::ReaderBuilder::new()
        .flexible(true)
        .trim(csv::Trim::All)
        .delimiter(if path.to_lowercase().ends_with(".tsv") {
            b'\t'
        } else {
            b','
        })
        .from_reader(bytes)
}
pub(super) fn series(root: &Path, plan: &Value, v: &Value, check: Check) -> Result {
    let path = req(v, "file")?;
    let entry = plan["entries"]
        .as_array()
        .and_then(|items| {
            items.iter().find(|e| {
                e["path"] == path
                    && e["kind"] == "data"
                    && e["size"].as_u64().unwrap_or(u64::MAX) <= 32 * 1024 * 1024
            })
        })
        .ok_or_else(|| invalid("file unavailable"))?;
    if !s(v, "sha256").is_empty() && entry["sha256"] != v["sha256"] {
        return Err(invalid("file changed"));
    }
    let bytes = read(root, entry, check)?;
    let mut reader = csv_reader(path, &bytes);
    let columns = reader
        .headers()
        .map_err(|_| invalid("CSV header"))?
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if columns.is_empty()
        || columns.iter().any(|x| x.is_empty())
        || columns.iter().collect::<HashSet<_>>().len() != columns.len()
    {
        return Err(invalid("CSV header"));
    }
    let mut points = vec![];
    let mut gaps = 0;
    let mut part = 0;
    let mut last = f64::NEG_INFINITY;
    if v.get("x").is_some() && v.get("y").is_some() {
        let index = |k: &str| {
            columns
                .iter()
                .position(|x| x == s(v, k))
                .ok_or_else(|| invalid("unknown column"))
        };
        let x = index("x")?;
        let y = index("y")?;
        if x == y {
            return Err(invalid("identical columns"));
        }
        for (i, row) in reader.records().enumerate() {
            if i % 4096 == 0 {
                check()?
            }
            if i >= 1_000_000 {
                return Err(invalid("too many rows"));
            }
            let row = row.map_err(|_| invalid("invalid CSV"))?;
            let number = |i| {
                row.get(i)
                    .and_then(|n| n.parse::<f64>().ok())
                    .filter(|n| n.is_finite())
            };
            let (Some(a), Some(b)) = (number(x), number(y)) else {
                gaps += 1;
                part += 1;
                last = f64::NEG_INFINITY;
                continue;
            };
            if a <= last {
                part += 1
            }
            last = a;
            points.push(json!([a, b, part]))
        }
    }
    Ok(json!({"sha256":entry["sha256"],"columns":columns,"points":points,"gaps":gaps}))
}
fn leaves(v: &Value, ptr: &str, source: &Value, metrics: &mut Vec<Value>) {
    if let Some(items) = v.as_array() {
        for (i, x) in items.iter().enumerate() {
            leaves(x, &format!("{ptr}/{i}"), source, metrics)
        }
    } else if let Some(map) = v.as_object() {
        for (k, x) in map {
            let escaped = k.replace('~', "~0").replace('/', "~1");
            leaves(x, &format!("{ptr}/{escaped}"), source, metrics)
        }
    } else if v.is_number() {
        let key = ptr.strip_prefix('/').unwrap_or("(root)");
        let label = if source.is_null() {
            key.to_owned()
        } else {
            key.rsplit('/')
                .next()
                .unwrap_or(key)
                .replace("~1", "/")
                .replace("~0", "~")
        };
        metrics.push(json!({"key":key,"label":label,"value":v,"raw":v.to_string(),"unit":null,"source":{"path":s(source,"path"),"pointer":ptr,"line":null,"sha256":source["sha256"]},"extractor":if source.is_null(){"snapshot_input.v1"}else{"json_numeric_leaves.v1"}}))
    }
}
pub(super) fn manual(input: &Value) -> Value {
    let mut metrics = vec![];
    leaves(input, "", &Value::Null, &mut metrics);
    metrics.sort_by(|a, b| s(a, "key").cmp(s(b, "key")));
    json!({"v":1,"metrics":metrics,"unparsed":[]})
}
pub(super) fn metrics(root: &Path, plan: &Value, check: Check) -> Result {
    let mut metrics = vec![];
    let mut unparsed = vec![];
    for entry in plan["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["contentEligible"] == true && e["sha256"].is_string())
    {
        let path = s(entry, "path");
        if matches!(s(entry, "kind"), "config" | "metrics")
            && path.to_lowercase().ends_with(".json")
        {
            let bytes = read(root, entry, check)?;
            match serde_json::from_slice(&bytes) {
                Ok(parsed) => leaves(&parsed, "", entry, &mut metrics),
                Err(err) => unparsed.push(json!({"path":path,"reason":err.to_string()})),
            }
        } else if entry["kind"] == "data" {
            let bytes = read(root, entry, check)?;
            let mut reader = csv_reader(path, &bytes);
            let Ok(header) = reader.headers().cloned() else {
                unparsed.push(json!({"path":path,"reason":"invalid header"}));
                continue;
            };
            let mut last = None;
            for (i, row) in reader.records().enumerate() {
                if i % 4096 == 0 {
                    check()?
                }
                match row {
                    Ok(row) => last = Some((i + 2, row)),
                    Err(e) => {
                        last = None;
                        unparsed.push(json!({"path":path,"reason":e.to_string()}));
                        break;
                    }
                }
            }
            if let Some((line, row)) = last {
                for (i, label) in header.iter().enumerate() {
                    let Some(raw) = row.get(i) else { continue };
                    let Some(value) = raw.parse::<f64>().ok().filter(|v| v.is_finite()) else {
                        continue;
                    };
                    let key = if label.is_empty() {
                        format!("column_{}", i + 1)
                    } else {
                        label.to_string()
                    };
                    metrics.push(json!({"key":key,"label":key,"value":value,"raw":raw,"unit":null,"source":{"path":path,"line":line,"pointer":null,"sha256":entry["sha256"]},"extractor":"csv_scalar_columns.v1"}));
                }
            }
        }
    }
    metrics.sort_by(|a, b| {
        (s(&a["source"], "path"), s(a, "key")).cmp(&(s(&b["source"], "path"), s(b, "key")))
    });
    Ok(json!({"v":1,"metrics":metrics,"unparsed":unparsed}))
}
pub(super) fn context(
    root: &Path,
    plan: &Value,
    rules: &Value,
    check: Check,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut contents = vec![];
    let mut configs = vec![];
    let mut budget = rules["maxTotalBytes"]
        .as_u64()
        .unwrap_or_default()
        .min(32 * 1024 * 1024) as usize;
    for entry in plan["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["contentEligible"] == true && e["sha256"].is_string())
    {
        if budget == 0 {
            break;
        }
        let path = s(entry, "path");
        let bytes = read(root, entry, check)?;
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if entry["kind"] == "config" {
            let parsed = match path
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_lowercase()
                .as_str()
            {
                "json" => serde_json::from_str::<Value>(&text).ok(),
                "toml" => toml::from_str::<toml::Value>(&text)
                    .ok()
                    .and_then(|x| serde_json::to_value(x).ok()),
                "yaml" | "yml" => serde_yaml::from_str::<Value>(&text).ok(),
                _ => {
                    let mut values = json!({});
                    for line in text.lines() {
                        if let Some((name, val)) = line.split_once('=') {
                            values[name.trim()] = json!(val.trim())
                        }
                    }
                    Some(values)
                }
            };
            let mut config = json!({"path":path,"sha256":entry["sha256"],"values":{}});
            if let Some(value) = parsed.filter(Value::is_object) {
                config["values"] = value
            } else {
                config["parseError"] = json!({"message":"读取配置失败"})
            }
            configs.push(config);
        }
        let mut len = budget.min(text.len());
        while !text.is_char_boundary(len) {
            len -= 1
        }
        text.truncate(len);
        budget -= len;
        contents
            .push(json!({"path":path,"kind":entry["kind"],"sha256":entry["sha256"],"text":text}));
    }
    Ok((contents, configs))
}
pub(super) fn git(dir: &Path) -> Value {
    let mut result = json!({"detected":false,"available":false,"repoRoot":"","branch":null,"commit":null,"commitShort":null,"commitTime":null,"dirty":false,"changedFiles":0,"untrackedFiles":0,"capturedAt":now(),"source":"read_at_analysis","truncated":false,"error":null});
    let Some(root) = dir.ancestors().find(|d| d.join(".git").exists()) else {
        return result;
    };
    result["detected"] = json!(true);
    result["repoRoot"] = json!(root);
    let run = |args: &[&str]| {
        let mut command = Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let out = command
            .current_dir(root)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "--no-pager",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=",
            ])
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
    };
    if let Some(branch) = run(&["symbolic-ref", "--short", "-q", "HEAD"]) {
        result["branch"] = json!(branch)
    }
    if let Some(commit) = run(&["rev-parse", "--verify", "HEAD"]) {
        result["commitShort"] = json!(commit.chars().take(7).collect::<String>());
        result["commit"] = json!(commit);
        result["commitTime"] = json!(run(&["log", "-1", "--format=%ct"])
            .and_then(|x| x.parse::<i64>().ok())
            .and_then(|v| v.checked_mul(1000))
            .map(format_timestamp));
    }
    if let Some(status) = run(&[
        "status",
        "--porcelain=v1",
        "--untracked-files=normal",
        "--ignore-submodules=all",
    ]) {
        let untracked = status.lines().filter(|l| l.starts_with("??")).count();
        result["available"] = json!(true);
        result["untrackedFiles"] = json!(untracked);
        result["changedFiles"] = json!(status.lines().count() - untracked);
        result["dirty"] = json!(!status.is_empty());
    } else {
        result["error"] = json!("无法读取 Git 工作区状态")
    }
    result
}
