//! Folder authority is recorded by the native picker. Only opaque IDs and
//! relative names cross the plugin bridge.
use super::*;
use crate::contracts::AppEvent;
use crate::plugins::{
    host::PluginHost,
    manifest::validate_relative_path,
    store::{sql_error, storage_error},
};
use crate::storage::workspace::ensure_inside;
use rusqlite::{params, OptionalExtension};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{mpsc, Mutex, Weak},
    thread,
    time::{Duration, UNIX_EPOCH},
};

type Output<T = Value> = Result<T, AppError>;
fn io(err: impl ToString) -> AppError {
    AppError::new(ErrorCode::Internal, err.to_string())
}
fn denied() -> AppError {
    AppError::new(
        ErrorCode::Forbidden,
        "plugin lacks permission to access this folder",
    )
}
fn missing() -> AppError {
    AppError::new(ErrorCode::NotFound, "plugin file does not exist")
}
fn resolve(root: &Path, relative: &str, allow_empty: bool) -> Output<PathBuf> {
    let relative = relative.replace('\\', "/");
    if !allow_empty || !relative.is_empty() {
        validate_relative_path(&relative)?;
    }
    let out = root.join(relative);
    ensure_inside(root, &out).map_err(|_| {
        AppError::new(
            ErrorCode::PathEscape,
            "file path leaves authorized directory",
        )
    })?;
    Ok(out)
}
// Managed paper objects require a project, paper and revision lookup through
// the literature service. A workspace file grant cannot stand in for that.
fn check_workspace_path(root: &Path, path: &Path, project: Option<&str>) -> Output<()> {
    let Ok(relative) = path.strip_prefix(root) else {
        // Directories granted through the picker may be outside the workspace.
        return Ok(());
    };
    let relative = relative
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let mut parts = relative.split('/');
    let db_file = |name: &str, db: &str| {
        name == db
            || name
                .strip_prefix(db)
                .is_some_and(|rest| rest.starts_with('-'))
    };
    match parts.next() {
        Some("projects") => {
            let owner = parts.next().ok_or_else(denied)?;
            if Some(owner) != project {
                return Err(denied());
            }
            let category = parts.next().unwrap_or_default();
            if db_file(category, "project.db")
                || (category == "attachments" && parts.next() == Some("papers"))
            {
                return Err(denied());
            }
        }
        Some("library") if parts.next() == Some("papers") => return Err(denied()),
        Some(name) if db_file(name, "global.db") => return Err(denied()),
        _ => {}
    }
    Ok(())
}

fn source(path: &Path) -> Output<File> {
    let meta = fs::symlink_metadata(path).map_err(|_| missing())?;
    if !meta.is_file() {
        return Err(missing());
    }
    File::open(path).map_err(io)
}
fn read_text(path: &Path, limit: u64, truncate: bool) -> Output {
    let file = source(path)?;
    let bytes = file.metadata().map_err(io)?.len();
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data).map_err(io)?;
    let exceeded = data.len() as u64 > limit;
    if exceeded && !truncate {
        return Err(AppError::new(
            ErrorCode::LimitExceeded,
            "file exceeds read limit",
        ));
    }
    data.truncate(limit as usize);
    if truncate && data.iter().take(8192).any(|b| *b == 0) {
        return Err(invalid("expected a text file", "relativePath"));
    }
    let mut out = json!({"text":String::from_utf8_lossy(&data),"bytes":bytes});
    if truncate {
        out["truncated"] = json!(exceeded);
    }
    Ok(out)
}
fn hash_copy(mut file: File, mut out: impl Write) -> Output<(String, u64)> {
    let mut block = [0u8; 64 * 1024];
    let mut hash = Sha256::new();
    let mut size = 0;
    loop {
        let n = file.read(&mut block).map_err(io)?;
        if n == 0 {
            break;
        }
        out.write_all(&block[..n]).map_err(io)?;
        hash.update(&block[..n]);
        size += n as u64;
    }
    Ok((
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect(),
        size,
    ))
}
fn mtime(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}
fn stat(path: &Path, hash: bool) -> Output {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({"exists":false})),
        Err(e) => return Err(io(e)),
    };
    if meta.is_dir() {
        return Ok(json!({"exists":true,"kind":"dir","size":0,"mtimeMs":mtime(&meta)}));
    }
    let mut head = [0; 8192];
    let len = source(path)?.read(&mut head).map_err(io)?;
    let mut result = json!({"exists":true,"kind":"file","size":meta.len(),"mtimeMs":mtime(&meta),"isText":!head[..len].contains(&0)});
    if hash {
        result["sha256"] = json!(hash_copy(source(path)?, std::io::sink())?.0);
    }
    Ok(result)
}
fn ignores(map: &Map<String, Value>) -> Output<regex::RegexSet> {
    let mut rules = vec![".git".to_string(), "node_modules".into(), "*.tmp".into()];
    if let Some(items) = map.get("ignore") {
        for raw in items
            .as_array()
            .filter(|v| v.len() <= 128)
            .ok_or_else(|| invalid("invalid ignore rules", "ignore"))?
        {
            rules.push(
                raw.as_str()
                    .filter(|s| s.len() <= 256)
                    .ok_or_else(|| invalid("invalid file glob", "ignore"))?
                    .to_owned(),
            );
        }
    }
    regex::RegexSet::new(rules.iter().map(|g| {
        format!(
            "^{}$",
            regex::escape(g).replace("\\*", ".*").replace("\\?", ".")
        )
    }))
    .map_err(|_| invalid("invalid ignore rules", "ignore"))
}
type Snapshot = BTreeMap<String, (bool, u64, u64)>;
fn contents(root: &Path, depth: u64, ignore: &regex::RegexSet) -> Output<(Snapshot, bool)> {
    ensure_inside(root, root).map_err(storage_error)?;
    let mut queue = vec![(root.to_path_buf(), 1u64)];
    let mut list = BTreeMap::new();
    while let Some((parent, level)) = queue.pop() {
        ensure_inside(root, &parent).map_err(storage_error)?;
        for entry in fs::read_dir(&parent).map_err(io)? {
            let entry = entry.map_err(io)?;
            let path = entry.path();
            let name = path
                .strip_prefix(root)
                .map_err(io)?
                .to_string_lossy()
                .replace('\\', "/");
            if ignore.is_match(&entry.file_name().to_string_lossy())
                || ignore.is_match(&name)
                || ensure_inside(root, &path).is_err()
            {
                continue;
            }
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if !meta.is_dir() && !meta.is_file() {
                continue;
            }
            if list.len() >= 5000 {
                return Ok((list, true));
            }
            if meta.is_dir() && level < depth {
                queue.push((path, level + 1))
            }
            list.insert(
                name,
                (
                    meta.is_dir(),
                    if meta.is_dir() { 0 } else { meta.len() },
                    mtime(&meta),
                ),
            );
        }
    }
    Ok((list, false))
}
struct Watch {
    plugin: String,
    dir: String,
    project: Option<String>,
    signal: mpsc::Sender<()>,
    task: Option<thread::JoinHandle<()>>,
}
impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.signal.send(());
        if let Some(task) = self.task.take() {
            if task.thread().id() != thread::current().id() {
                let _ = task.join();
            }
        }
    }
}
#[derive(Default)]
pub(crate) struct Watches {
    active: Mutex<BTreeMap<String, Watch>>,
    host: Mutex<Weak<PluginHost>>,
}
impl Watches {
    pub(crate) fn bind(&self, host: &Arc<PluginHost>) {
        if let Ok(mut slot) = self.host.lock() {
            *slot = Arc::downgrade(host)
        }
    }
    pub(crate) fn release(
        &self,
        plugin: Option<&str>,
        dir: Option<&str>,
        watch: Option<&str>,
    ) -> bool {
        self.release_matching(|key, w| {
            plugin.is_none_or(|s| s == w.plugin)
                && dir.is_none_or(|s| s == w.dir)
                && watch.is_none_or(|s| s == key)
        })
    }
    pub(super) fn release_project(&self, project: &str) {
        self.release_matching(|_, w| w.project.as_deref() == Some(project));
    }
    fn release_matching(&self, predicate: impl Fn(&str, &Watch) -> bool) -> bool {
        let Ok(mut active) = self.active.lock() else {
            return false;
        };
        let keys = active
            .iter()
            .filter(|(key, w)| predicate(key, w))
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>();
        let removed = keys
            .into_iter()
            .filter_map(|k| active.remove(&k))
            .collect::<Vec<_>>();
        drop(active);
        !removed.is_empty()
    }
    fn start(
        &self,
        plugin: &str,
        dir: &str,
        project: Option<String>,
        root: PathBuf,
        map: &Map<String, Value>,
        events: Arc<dyn EventPort>,
    ) -> Output {
        let debounce = integer(map, "debounceMs", 800)?.clamp(200, 10000);
        let ignore = ignores(map)?;
        let (mut previous, _) = contents(&root, 32, &ignore)?;
        let host = self.host.lock().map_err(io)?.clone();
        let id = uuid::Uuid::new_v4().to_string();
        let token = id.clone();
        let owner = plugin.to_owned();
        let key = dir.to_owned();
        let (signal, rx) = mpsc::channel();
        let mut slots = self.active.lock().map_err(io)?;
        if slots.len() >= 128 {
            return Err(AppError::new(
                ErrorCode::LimitExceeded,
                "too many folder watches",
            ));
        }
        let binding = project.clone();
        let task=thread::Builder::new().name("plugin-files".into()).spawn(move||{
            while let Err(mpsc::RecvTimeoutError::Timeout)=rx.recv_timeout(Duration::from_millis(debounce)){
                let Ok((current,_))=contents(&root,32,&ignore) else{break};
                let mut changes=Vec::new();
                for (path,info) in &current{
                    if previous.get(path)!=Some(info){
                        changes.push(json!({"relativePath":path,"event":if previous.contains_key(path){"change"}else{"add"},"size":info.1,"mtimeMs":info.2}));
                    }
                }
                for key in previous.keys().filter(|p|!current.contains_key(*p)){
                    changes.push(json!({"relativePath":key,"event":"unlink"}))
                }
                previous=current;
                if changes.is_empty(){continue}
                if !matches!(rx.try_recv(),Err(mpsc::TryRecvError::Empty)){break}
                let event=json!({"type":"files.changed","payload":{"watchId":token,"dirId":key,"projectId":project,"changes":changes}});
                if let Some(host)=host.upgrade(){host.emit_event(&owner,&event);}
                if let Ok(message)=AppEvent::new("plugins.event",Map::from_iter([("pluginId".into(),json!(owner)),("event".into(),event)])){
                    events.emit(&message)
                }
            }
        }).map_err(io)?;
        slots.insert(
            id.clone(),
            Watch {
                plugin: plugin.to_owned(),
                dir: dir.to_owned(),
                project: binding,
                signal,
                task: Some(task),
            },
        );
        Ok(json!({"watchId":id}))
    }
}
fn integer(map: &Map<String, Value>, key: &str, fallback: u64) -> Output<u64> {
    map.get(key).map_or(Ok(fallback), |v| {
        v.as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid("expected a positive integer", key))
    })
}
fn flag(map: &Map<String, Value>, key: &str) -> Output<bool> {
    map.get(key).map_or(Ok(false), |v| {
        v.as_bool()
            .ok_or_else(|| invalid("expected a boolean", key))
    })
}
fn require_hash(params: &Map<String, Value>) -> Output<&str> {
    string_param(params, "sha256").and_then(|s| {
        if s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            Ok(s)
        } else {
            Err(invalid("invalid blob digest", "sha256"))
        }
    })
}
fn blobs(
    root: &Path,
    plugin: &str,
    method: &str,
    map: &Map<String, Value>,
    target: Option<&Path>,
) -> Output {
    let pool = resolve(root, &format!("plugins/{plugin}/blobs"), false)?;
    match method {
        "blobs.stats" => {
            let mut count = 0u64;
            let mut bytes = 0u64;
            if pool.try_exists().map_err(io)? {
                for entry in fs::read_dir(&pool).map_err(io)? {
                    let entry = entry.map_err(io)?;
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.len() != 64
                        || !name
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                    {
                        continue;
                    }
                    let meta = resolve(&pool, &name, false)?
                        .symlink_metadata()
                        .map_err(io)?;
                    if meta.is_file() {
                        count += 1;
                        bytes = bytes.saturating_add(meta.len())
                    }
                }
            }
            Ok(json!({"objectCount":count,"totalBytes":bytes}))
        }
        "blobs.delete" => {
            let path = resolve(&pool, require_hash(map)?, false)?;
            let deleted = match fs::remove_file(path) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => return Err(io(e)),
            };
            Ok(json!({"deleted":deleted}))
        }
        "blobs.capture" => {
            let file = source(target.ok_or_else(missing)?)?;
            fs::create_dir_all(&pool).map_err(io)?;
            let mut temp = tempfile::NamedTempFile::new_in(&pool).map_err(io)?;
            let (digest, size) = hash_copy(file, &mut temp)?;
            let path = resolve(&pool, &digest, false)?;
            let deduplicated = match temp.persist_noclobber(&path) {
                Ok(_) => false,
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if hash_copy(source(&path)?, std::io::sink())?.0 != digest {
                        return Err(AppError::new(ErrorCode::Integrity, "damaged plugin blob"));
                    }
                    true
                }
                Err(e) => return Err(io(e)),
            };
            Ok(json!({"sha256":digest,"size":size,"deduplicated":deduplicated}))
        }
        "blobs.restore" => {
            let hash = require_hash(map)?;
            let file = source(&resolve(&pool, hash, false)?)?;
            let path = target.ok_or_else(missing)?;
            let parent = path.parent().ok_or_else(denied)?;
            fs::create_dir_all(parent).map_err(io)?;
            let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
            let (digest, size) = hash_copy(file, &mut temp)?;
            if hash != digest {
                return Err(AppError::new(ErrorCode::Integrity, "damaged plugin blob"));
            }
            if flag(map, "overwrite")? {
                temp.persist(path)
            } else {
                temp.persist_noclobber(path)
            }
            .map_err(|e| {
                if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                    AppError::new(ErrorCode::Conflict, "restore target already exists")
                } else {
                    io(e)
                }
            })?;
            Ok(json!({"restored":true,"size":size}))
        }
        _ => Err(invalid("invalid blob method", "method")),
    }
}
fn open_file(path: &Path) -> Output {
    if !path.is_file() {
        return Err(missing());
    }
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "" | "exe"
            | "bat"
            | "cmd"
            | "com"
            | "msi"
            | "sh"
            | "ps1"
            | "psm1"
            | "vbs"
            | "js"
            | "jse"
            | "wsf"
            | "scr"
            | "pif"
            | "jar"
            | "lnk"
            | "url"
            | "hta"
            | "reg"
            | "app"
            | "desktop"
    ) {
        return Err(denied());
    }
    if std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
        return Err(denied());
    }
    #[cfg(windows)]
    let tool = "explorer.exe";
    #[cfg(target_os = "macos")]
    let tool = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let tool = "xdg-open";
    let mut child = std::process::Command::new(tool)
        .arg(path)
        .spawn()
        .map_err(io)?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(json!({"ok":true}))
}
impl RpcRouter {
    pub(super) fn files(
        &self,
        w: &WorkspaceId,
        plugin: &str,
        method: &str,
        map: &Map<String, Value>,
    ) -> Output {
        let global = self.store.global(w)?;
        let root = self.store.session.root().ok_or_else(denied)?;
        let project = map
            .get("projectId")
            .map(|_| string_param(map, "projectId"))
            .transpose()?;
        let shell = || {
            self.shell
                .get()
                .ok_or_else(|| unavailable("desktop", method))
        };
        match method {
            "files.read" => {
                let path = resolve(&root, string_param(map, "relativePath")?, false)?;
                check_workspace_path(
                    &root,
                    &path,
                    self.context.snapshot().active_project_id.as_deref(),
                )?;
                return read_text(&path, 1024 * 1024, false);
            }
            "blobs.delete" | "blobs.stats" => return blobs(&root, plugin, method, map, None),
            "files.pickDirectory" => {
                if let Some(pid) = project {
                    if !self
                        .store
                        .session
                        .projects(w, true)
                        .map_err(storage_error)?
                        .iter()
                        .any(|p| p.project_id == pid)
                    {
                        return Err(invalid("unknown project", "projectId"));
                    }
                }
                let name = self.store.get(w, plugin)?.name;
                let title = map
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("授权插件访问目录");
                let picked = shell()?.pick_folder(&crate::shell::host::PickFolderRequest {
                    title: Some(format!("{name} · {title}")),
                    default_path: None,
                    multi: false,
                })?;
                let Some(path) = picked.paths.first().filter(|_| !picked.canceled) else {
                    return Ok(json!({"cancelled":true}));
                };
                let _active = self.active_calls.read().map_err(io)?;
                self.check_workspace(w)?;
                if project.is_some()
                    && project != self.context.snapshot().active_project_id.as_deref()
                {
                    return Err(denied());
                }
                let live = self.store.get(w, plugin)?;
                if !live.enabled || !live.granted.iter().any(|s| s == "files.watch") {
                    return Err(denied());
                }
                let selected = Path::new(path);
                ensure_inside(selected, selected).map_err(storage_error)?;
                if !selected.is_absolute() || !selected.is_dir() {
                    return Err(denied());
                }
                let canonical = selected.canonicalize().map_err(io)?;
                if let Some(scope) = std::env::var_os("RESEARCHOS_ISOLATED_ROOT") {
                    if !canonical.starts_with(PathBuf::from(scope).canonicalize().map_err(io)?) {
                        return Err(denied());
                    }
                }
                let display = selected
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let id = uuid::Uuid::new_v4().to_string();
                self.store.execute(w,"INSERT INTO plugin_watched_dirs(id,plugin_id,project_id,dir_path,display_name,created_at) VALUES(?,?,?,?,?,?)",
                  params![id,plugin,project,path,display,crate::storage::clock::format_timestamp(crate::storage::clock::now_ms())])?;
                return Ok(json!({"cancelled":false,"dirId":id,"displayName":display}));
            }
            "files.listAuthorizedDirs" => {
                let active = self.context.snapshot().active_project_id;
                let list=global.with(|c|{
                    let mut stmt=c.prepare("SELECT id,display_name,project_id FROM plugin_watched_dirs WHERE plugin_id=? AND (project_id IS NULL OR project_id=?) ORDER BY created_at,id").map_err(sql_error)?;
                    let rows=stmt.query_map(params![plugin,active],|r|Ok(json!({"dirId":r.get::<_,String>(0)?,"displayName":r.get::<_,String>(1)?,"projectId":r.get::<_,Option<String>>(2)?}))).map_err(sql_error)?
                        .collect::<Result<Vec<_>,_>>().map_err(sql_error)?;
                    Ok(rows)
                }).map_err(storage_error)?;
                return Ok(json!({"dirs":list}));
            }
            "files.watch.stop" => {
                let stopped =
                    self.watches
                        .release(Some(plugin), None, Some(string_param(map, "watchId")?));
                return Ok(json!({"stopped":stopped}));
            }
            _ => {}
        }
        let dir = string_param(map, "dirId")?;
        if method == "files.revokeDirectory" {
            let removed = global
                .with(|c| {
                    c.execute(
                        "DELETE FROM plugin_watched_dirs WHERE id=? AND plugin_id=? AND (project_id IS NULL OR project_id=?)",
                        params![dir, plugin, self.context.snapshot().active_project_id],
                    )
                    .map_err(sql_error)
                })
                .map_err(storage_error)?;
            self.watches.release(Some(plugin), Some(dir), None);
            return Ok(json!({"removed":removed>0}));
        }
        let (base,pid)=global.with(|c|c.query_row("SELECT dir_path,project_id FROM plugin_watched_dirs WHERE id=? AND plugin_id=?",
            params![dir,plugin],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional().map_err(sql_error)).map_err(storage_error)?.ok_or_else(denied)?;
        let base = PathBuf::from(base);
        if !base.is_absolute() || !base.is_dir() {
            return Err(denied());
        }
        if let Some(scope) = std::env::var_os("RESEARCHOS_ISOLATED_ROOT") {
            if !base
                .canonicalize()
                .map_err(io)?
                .starts_with(PathBuf::from(scope).canonicalize().map_err(io)?)
            {
                return Err(denied());
            }
        }
        if pid.is_some() && pid != self.context.snapshot().active_project_id {
            return Err(denied());
        }
        let optional = matches!(
            method,
            "files.list" | "files.revealInFolder" | "files.watch.start"
        );
        let relative = map
            .get("relativePath")
            .map(|_| string_param(map, "relativePath"))
            .transpose()?
            .unwrap_or("");
        let path = resolve(&base, relative, optional)?;
        check_workspace_path(
            &root,
            &path,
            self.context.snapshot().active_project_id.as_deref(),
        )?;
        match method {
            "files.list" => {
                let (items, truncated) =
                    contents(&path, integer(map, "maxDepth", 8)?.min(32), &ignores(map)?)?;
                let entries=items.into_iter().map(|(path,(dir,size,mtime))|json!({"relativePath":path,"kind":if dir{"dir"}else{"file"},"size":size,"mtimeMs":mtime})).collect::<Vec<_>>();
                Ok(json!({"entries":entries,"truncated":truncated}))
            }
            "files.stat" => stat(&path, flag(map, "includeHash")?),
            "files.readText" => read_text(
                &path,
                integer(map, "maxBytes", 256 * 1024)?.min(1024 * 1024),
                true,
            ),
            "files.watch.start" => {
                self.watches
                    .start(plugin, dir, pid, base, map, self.deps.events.clone())
            }
            "files.revealInFolder" => {
                shell()?.reveal(&path)?;
                Ok(json!({"ok":true}))
            }
            "files.open" => open_file(&path),
            "blobs.capture" | "blobs.restore" => blobs(&root, plugin, method, map, Some(&path)),
            _ => Err(invalid("invalid file method", "method")),
        }
    }
}
