//! Local directory grants live beside application preferences. They must never
//! travel with a workspace backup or an imported project.
use super::{
    catalog::{citation, clean, doi},
    chunk::hash_text,
    common::*,
    discovery,
};
use crate::storage::clock::now_ms;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use unicode_normalization::UnicodeNormalization;
#[derive(Default)]
pub(super) struct Automation {
    writing: Mutex<()>,
    workers: Mutex<HashSet<(WorkspaceId, String)>>,
    errors: Mutex<HashMap<String, String>>,
}
fn path(h: &LibraryHandlers, l: &Literature) -> Result<PathBuf> {
    let dir = h
        .preferences
        .as_ref()
        .and_then(|s| s.path().parent())
        .ok_or_else(|| AppError::new(ErrorCode::CapabilityInvalid, "未配置本机偏好目录"))?;
    let root = l
        .root()?
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_owned();
    let key = hash_text(&root);
    Ok(dir.join("libraries").join(format!("{}.json", &key[..24])))
}
fn read(file: &Path) -> Result {
    let corrupt = || AppError::new(ErrorCode::ConfigCorrupt, "文献订阅配置已损坏，已保留原文件");
    let mut v: Value = match fs::read(file) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|_| corrupt())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({"feeds":[],"sources":[]}),
        Err(e) => return Err(db(e)),
    };
    if !v["feeds"].is_array() || !v["sources"].is_array() {
        return Err(corrupt());
    }
    if v.get("seen").is_none() {
        v["seen"] = json!({})
    }
    if v.get("records").is_none() {
        v["records"] = json!([]);
        for feed in array(&v, "feeds").to_vec() {
            merge(&mut v, &feed)?;
            let p = text(&feed, "projectId");
            v["seen"][p] = json!(latest(&v, p));
        }
    }
    if !v["records"].is_array() || !v["seen"].is_object() {
        return Err(corrupt());
    }
    for key in ["feeds", "sources", "records"] {
        for entry in array(&v, key) {
            if text(entry, "projectId").is_empty() || text(entry, "id").is_empty() {
                return Err(corrupt());
            }
        }
    }
    Ok(v)
}
fn edit(
    h: &LibraryHandlers,
    l: &Literature,
    p: &str,
    f: impl FnOnce(&mut Value) -> Result,
) -> Result {
    let _lock = h.automation.writing.lock().map_err(db)?;
    l.require_active(p)?;
    let file = path(h, l)?;
    let mut data = read(&file)?;
    let value = f(&mut data)?;
    let dir = file.parent().ok_or_else(|| bad("本机偏好目录无效"))?;
    fs::create_dir_all(dir).map_err(db)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(db)?;
    temp.write_all(data.to_string().as_bytes()).map_err(db)?;
    temp.as_file().sync_all().map_err(db)?;
    l.session.ensure_generation(l.workspace).map_err(db)?;
    temp.persist(&file).map_err(db)?;
    Ok(value)
}
fn identity(entry: &Value) -> String {
    if let Some(id) = doi(text(entry, "doi")).or_else(|| doi(text(entry, "url"))) {
        return format!("doi:{id}");
    }
    if let Ok(url) = url::Url::parse(text(entry, "url")) {
        let host = url.host_str().unwrap_or("").trim_start_matches("www.");
        let path = url.path();
        if host == "arxiv.org" && (path.starts_with("/abs/") || path.starts_with("/pdf/")) {
            let raw = path[5..].trim_end_matches(".pdf");
            let id = raw
                .rsplit_once('v')
                .filter(|(_, v)| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
                .map(|(id, _)| id)
                .unwrap_or(raw);
            return format!("arxiv:{}", id.to_lowercase());
        }
        if host == "semanticscholar.org" && path.starts_with("/paper/") {
            let id = path.rsplit('/').next().unwrap_or("");
            if id.len() == 40 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
                return format!("s2:{}", id.to_lowercase());
            }
        }
    }
    let normal = |s: &str| clean(s).nfkc().collect::<String>().to_lowercase();
    let names = array(entry, "authors")
        .iter()
        .filter_map(Value::as_str)
        .map(normal)
        .collect::<Vec<_>>();
    let year = entry["year"]
        .as_i64()
        .map(|n| n.to_string())
        .unwrap_or_default();
    let data = json!([
        [
            normal(text(entry, "title")),
            year,
            names.first().cloned().unwrap_or_default()
        ],
        [
            names,
            normal(text(entry, "venue")),
            normal(text(entry, "url"))
        ]
    ]);
    format!("candidate:{}", hash_text(&data.to_string()))
}
fn latest(data: &Value, p: &str) -> u64 {
    array(data, "records")
        .iter()
        .filter(|v| v["projectId"] == p)
        .filter_map(|v| v["batch"].as_u64())
        .max()
        .unwrap_or(0)
}
fn find(data: &mut Value, key: &str, p: &str, id: &str) -> Result<usize> {
    array(data, key)
        .iter()
        .position(|v| v["projectId"] == p && v["id"] == id)
        .ok_or_else(|| absent("订阅或记录不存在"))
}
fn merge(data: &mut Value, feed: &Value) -> Result<()> {
    let p = text(feed, "projectId");
    let stamp = feed["updatedAt"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(now_iso);
    let batch = latest(data, p) + 1;
    let records = data["records"]
        .as_array_mut()
        .ok_or_else(|| bad("订阅记录无效"))?;
    for entry in array(feed, "entries") {
        let id = identity(entry);
        let index=records.iter().position(|v|v["projectId"]==p&&v["id"]==id).unwrap_or_else(||{
            records.push(json!({"id":id,"projectId":p,"entry":{},"weak":id.starts_with("candidate:"),"sources":[],"firstSeen":stamp,"batch":batch,"read":false,"disposition":"pending"}));records.len()-1
        });
        let row = &mut records[index];
        row["lastSeen"] = json!(stamp);
        row["entry"]
            .as_object_mut()
            .ok_or_else(|| bad("订阅条目无效"))?
            .extend(obj(entry, "entry")?.clone());
        let origins = row["sources"]
            .as_array_mut()
            .ok_or_else(|| bad("订阅来源无效"))?;
        if let Some(v) = origins.iter_mut().find(|v| v["id"] == feed["id"]) {
            v["lastSeen"] = json!(stamp)
        } else {
            origins.push(json!({"id":feed["id"],"kind":feed["kind"],"value":feed["value"],"firstSeen":stamp,"lastSeen":stamp}))
        }
    }
    Ok(())
}
fn public(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        for k in ["projectId", "path", "attemptedAt"] {
            o.remove(k);
        }
    }
    v
}
fn refresh(h: &LibraryHandlers, l: &Literature, p: &str, id: &str) -> Result {
    l.require_active(p)?;
    let mut data = read(&path(h, l)?)?;
    let i = find(&mut data, "feeds", p, id)?;
    let feed = &data["feeds"][i];
    let results = discovery::search(h, text(feed, "kind"), text(feed, "value"), 50, true);
    edit(h, l, p, |data| {
        let i = find(data, "feeds", p, id)?;
        let mut feed = data["feeds"][i].clone();
        feed["attemptedAt"] = json!(now_ms());
        match results {
            Ok(entries) => {
                feed["entries"] = json!(entries);
                feed["updatedAt"] = json!(now_iso());
                feed.as_object_mut().unwrap().remove("error");
                merge(data, &feed)?;
            }
            Err(e) => feed["error"] = json!(e.message()),
        }
        data["feeds"][i] = feed.clone();
        Ok(public(feed))
    })
}
fn scans(dir: &Path) -> Result<HashMap<PathBuf, (u64, SystemTime)>> {
    if dir.canonicalize().map_err(db)? != dir {
        return Err(bad("监控目录路径已改变"));
    }
    let mut result = HashMap::new();
    for file in fs::read_dir(dir).map_err(db)? {
        let file = file.map_err(db)?;
        if !file.file_type().map_err(db)?.is_file()
            || !file
                .path()
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        {
            continue;
        }
        let stat = file.metadata().map_err(db)?;
        result.insert(file.path(), (stat.len(), stat.modified().map_err(db)?));
    }
    Ok(result)
}
fn spawn(h: &LibraryHandlers, l: &Literature, source: Option<&Value>) -> Result<()> {
    let id = source
        .map(|s| text(s, "id"))
        .unwrap_or("feed-schedule")
        .to_owned();
    let generation = l.workspace.clone();
    let key = (generation.clone(), id.clone());
    let mut workers = h.automation.workers.lock().map_err(db)?;
    if workers.contains(&key) {
        return Ok(());
    }
    let source = source.cloned();
    let dir = PathBuf::from(source.as_ref().map(|s| text(s, "path")).unwrap_or(""));
    let mut seen = if source.is_some() {
        scans(&dir)?
    } else {
        HashMap::new()
    };
    let live = Arc::downgrade(&h.lifetime);
    let mut service = h.clone();
    service.lifetime = Arc::new(());
    let grant = key.clone();
    std::thread::Builder::new()
        .name(format!("library-{id}"))
        .spawn(move || {
            let current = || {
                live.strong_count() > 0
                    && service.session.ensure_generation(&generation).is_ok()
                    && service
                        .automation
                        .workers
                        .lock()
                        .is_ok_and(|workers| workers.contains(&grant))
            };
            let l = service.literature(&generation);
            let mut pending = HashMap::<PathBuf, Instant>::new();
            let mut next = Instant::now();
            while current() {
                if let Some(source) = &source {
                    std::thread::sleep(Duration::from_millis(450));
                    let now = match scans(&dir) {
                        Ok(files) => files,
                        Err(_) => {
                            if let Ok(mut errors) = service.automation.errors.lock() {
                                errors.insert(id.clone(), "监控目录不可用".into());
                            }
                            break;
                        }
                    };
                    pending.retain(|file, _| now.contains_key(file));
                    for (file, sig) in &now {
                        if !seen.contains_key(file)
                            || pending.contains_key(file) && seen.get(file) != Some(sig)
                        {
                            pending.insert(file.clone(), Instant::now());
                        }
                    }
                    seen = now;
                    let ready = pending
                        .iter()
                        .filter(|(_, start)| start.elapsed() >= Duration::from_millis(1200))
                        .map(|(file, _)| file.clone())
                        .collect::<Vec<_>>();
                    for file in ready {
                        pending.remove(&file);
                        let Ok(_guard) = service.transfer_lock.lock() else {
                            break;
                        };
                        if !current() {
                            break;
                        }
                        let p = text(source, "projectId");
                        let attempt = super::imports::watch_file(&l, p, &file);
                        if let Ok(mut errors) = service.automation.errors.lock() {
                            if let Err(e) = attempt {
                                errors.insert(id.clone(), e.message().into());
                            } else {
                                errors.remove(&id);
                            }
                        }
                    }
                } else {
                    if Instant::now() >= next {
                        if let Ok(data) = path(&service, &l).and_then(|f| read(&f)) {
                            for feed in array(&data, "feeds") {
                                if !current() {
                                    break;
                                }
                                if now_ms()
                                    .saturating_sub(feed["attemptedAt"].as_i64().unwrap_or(0))
                                    >= 86_400_000
                                {
                                    let _ = refresh(
                                        &service,
                                        &l,
                                        text(feed, "projectId"),
                                        text(feed, "id"),
                                    );
                                }
                            }
                        }
                        next = Instant::now() + Duration::from_secs(1800);
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
            if let Ok(mut workers) = service.automation.workers.lock() {
                workers.remove(&grant);
            }
        })
        .map_err(db)?;
    workers.insert(key);
    Ok(())
}
pub(super) fn resume(h: &LibraryHandlers, l: &Literature) {
    let Ok(data) = path(h, l).and_then(|f| read(&f)) else {
        return;
    };
    for source in array(&data, "sources") {
        if let Err(e) = spawn(h, l, Some(source)) {
            if let Ok(mut errors) = h.automation.errors.lock() {
                errors.insert(text(source, "id").into(), e.message().into());
            }
        }
    }
    if !array(&data, "feeds").is_empty() {
        let _ = spawn(h, l, None);
    }
}
fn watch_info(h: &LibraryHandlers, source: &Value) -> Result {
    let id = text(source, "id");
    let mut info = json!({"id":id,"name":Path::new(text(source,"path")).file_name().unwrap_or_default().to_string_lossy()});
    if let Some(e) = h.automation.errors.lock().map_err(db)?.get(id) {
        info["error"] = json!(e)
    }
    Ok(info)
}
pub(super) fn dispatch(h: &LibraryHandlers, l: &Literature, ch: &str, m: &Args) -> Result {
    if ch == "literature.library.discover" {
        reject_unknown(m, &["kind", "value"], ch)?;
        return Ok(json!(discovery::search(
            h,
            &required_string(m, "kind")?,
            &required_string(m, "value")?,
            50,
            false
        )?));
    }
    if ch == "literature.library.metadata" {
        return discovery::metadata(h, l, m);
    }
    let p = &required_id(m, "projectId")?;
    l.project_info(p)?;
    let file = path(h, l)?;
    match ch {
        "literature.library.subscriptions"
        | "literature.library.watches"
        | "literature.library.subscriptionResults" => {
            reject_unknown(m, &["projectId"], ch)?;
            let data = read(&file)?;
            let key = match ch {
                "literature.library.watches" => "sources",
                "literature.library.subscriptions" => "feeds",
                _ => "records",
            };
            let imported = if key == "records" {
                l.pages(p, &json!({}))?
                    .iter()
                    .map(|v| identity(&citation(&v["metadata"])))
                    .collect::<HashSet<_>>()
            } else {
                HashSet::new()
            };
            let seen = data["seen"][p].as_u64().unwrap_or(0);
            let mut list = Vec::new();
            for v in array(&data, key).iter().filter(|v| v["projectId"] == *p) {
                if key == "sources" {
                    list.push(watch_info(h, v)?);
                    continue;
                }
                let mut info = public(v.clone());
                if key == "records" {
                    info["imported"] = json!(imported.contains(text(v, "id")));
                    info["isNew"] = json!(v["batch"].as_u64().unwrap_or(0) > seen)
                }
                list.push(info);
            }
            Ok(json!(list))
        }
        "literature.library.watch" => {
            reject_unknown(m, &["projectId"], ch)?;
            l.require_active(p)?;
            let Some(dir) = super::transfer::pick(h)? else {
                return Ok(Value::Null);
            };
            if dir.starts_with(l.root()?.canonicalize().map_err(db)?) {
                return Err(bad("请选择工作区外的文献目录"));
            }
            let source = edit(h, l, p, |data| {
                if let Some(v) = array(data, "sources")
                    .iter()
                    .find(|v| v["projectId"] == *p && Path::new(text(v, "path")) == dir)
                {
                    return Ok(v.clone());
                }
                let v = json!({"projectId":p,"id":new_id(),"path":dir});
                data["sources"].as_array_mut().unwrap().push(v.clone());
                Ok(v)
            })?;
            if let Err(e) = spawn(h, l, Some(&source)) {
                h.automation
                    .errors
                    .lock()
                    .map_err(db)?
                    .insert(text(&source, "id").into(), e.message().into());
            }
            watch_info(h, &source)
        }
        "literature.library.subscribe" => {
            reject_unknown(m, &["projectId", "kind", "value"], ch)?;
            let value = required_string(m, "value")?.trim().to_string();
            let kind = required_string(m, "kind")?;
            if !matches!(kind.as_str(), "keyword" | "author" | "journal")
                || value.is_empty()
                || value.chars().count() > 2048
            {
                return Err(bad("订阅条件无效"));
            }
            let id = new_id();
            let result = edit(h, l, p, |data| {
                if array(data, "feeds").iter().any(|v| {
                    v["projectId"] == *p
                        && v["kind"] == kind
                        && text(v, "value").to_lowercase() == value.to_lowercase()
                }) {
                    return Err(conflict("已订阅此条件"));
                }
                data["feeds"].as_array_mut().unwrap().push(json!({"projectId":p,"id":id,"kind":kind,"value":value,"updatedAt":null,"entries":[],"attemptedAt":now_ms()}));
                Ok(json!({"id":id}))
            })?;
            spawn(h, l, None)?;
            refresh(h, l, p, &id)?;
            Ok(result)
        }
        "literature.library.refreshFeed" => {
            reject_unknown(m, &["projectId", "id"], ch)?;
            refresh(h, l, p, &required_id(m, "id")?)
        }
        "literature.library.unsubscribe" | "literature.library.unwatch" => {
            reject_unknown(m, &["projectId", "id"], ch)?;
            let id = required_id(m, "id")?;
            let key = if ch.ends_with("unwatch") {
                "sources"
            } else {
                "feeds"
            };
            let _guard = h.transfer_lock.lock().map_err(db)?;
            let result = edit(h, l, p, |data| {
                let Ok(i) = find(data, key, p, &id) else {
                    return Ok(json!({"deleted":false}));
                };
                data[key].as_array_mut().unwrap().remove(i);
                Ok(json!({"deleted":true}))
            })?;
            if key == "sources" && result["deleted"] == true {
                h.automation
                    .workers
                    .lock()
                    .map_err(db)?
                    .remove(&(l.workspace.clone(), id));
            }
            Ok(result)
        }
        "literature.library.subscriptionState" => edit(h, l, p, |data| {
            reject_unknown(m, &["projectId", "resultId", "read", "disposition"], ch)?;
            let i = find(data, "records", p, &required_string(m, "resultId")?)?;
            if m.contains_key("read") {
                data["records"][i]["read"] = json!(flag(m, "read", false)?)
            }
            if let Some(disposition) = optional_string(m, "disposition")? {
                if !matches!(disposition.as_str(), "pending" | "later" | "ignored") {
                    return Err(invalid("处理状态无效", "disposition"));
                }
                data["records"][i]["disposition"] = json!(disposition)
            }
            Ok(json!({"updated":true}))
        }),
        "literature.library.subscriptionSeen" => edit(h, l, p, |data| {
            reject_unknown(m, &["projectId", "batch"], ch)?;
            let batch = arg(m, "batch")?
                .as_u64()
                .ok_or_else(|| invalid("批次无效", "batch"))?;
            let seen = data["seen"][p]
                .as_u64()
                .unwrap_or(0)
                .max(batch.min(latest(data, p)));
            data["seen"][p] = json!(seen);
            Ok(json!({"seen":seen}))
        }),
        _ => Err(bad("未知的文献订阅操作")),
    }
}
