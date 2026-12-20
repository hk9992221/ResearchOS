//! Image attachments and explicit per-action recovery of external Markdown edits.
use super::{
    domain::{sql_error, Args, Domain},
    ids::new_id,
    markdown, metadata, notes,
    support::*,
    write,
};
use crate::{
    contracts::{AppError, ErrorCode},
    storage::workspace::{ensure_inside, is_valid_id},
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(super) fn handle(d: &Domain, a: &Args, ch: &str) -> Result<Value> {
    let pid = a.required_str("projectId")?;
    match ch {
        "notes.reconcile.scan" => read(d, &pid, |c| scan(c, d.root(), &pid)),
        "notes.reconcile.apply" => {
            d.require_writable(&pid)?;
            let mut items = vec![];
            for action in a.array("actions")? {
                let result = edit(d, &pid, |e| apply(e, &Args::object(action, "action")?));
                items.push(match result{
                    Ok(id)=>json!({"action":action,"noteId":id}),
                    Err(err)=>json!({"action":action,"error":{"code":err.code().as_str(),"message":err.message()}})
                });
            }
            Ok(json!({"items":items}))
        }
        _ => {
            let id = a.required_str("noteId")?;
            if !is_valid_id(&id) {
                return Err(invalid("noteId"));
            }
            if ch != "notes.attachments.list" {
                d.require_writable(&pid)?;
            }
            read(d, &pid, |c| {
                metadata::live(c, &id)?;
                let dir = format!("projects/{pid}/attachments/{id}");
                let full = write::abs_path(d.root(), &dir)?;
                if ch == "notes.attachments.remove" {
                    let file = a.required_str("attachmentId")?;
                    if file.starts_with('.') || file.contains(['/', '\\', ':']) {
                        return Err(invalid("attachmentId"));
                    }
                    let path = write::abs_path(d.root(), &format!("{dir}/{file}"))?;
                    if !path.is_file() {
                        return Err(missing(&file));
                    }
                    fs::remove_file(path).map_err(io)?;
                    return Ok(json!({"deleted":true}));
                }
                let mut items = vec![];
                if full.try_exists().map_err(io)? {
                    for entry in fs::read_dir(&full).map_err(io)? {
                        let entry = entry.map_err(io)?;
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if !entry.file_type().map_err(io)?.is_file() || name.starts_with('.') {
                            continue;
                        }
                        let path = write::abs_path(d.root(), &format!("{dir}/{name}"))?;
                        let data = fs::read(&path).map_err(io)?;
                        items.push(info(&dir, &id, &name, &data, &path)?)
                    }
                }
                if ch == "notes.attachments.list" {
                    items.sort_by(|a, b| text(a, "fileName").cmp(text(b, "fileName")));
                    return Ok(Value::Array(items));
                }
                let src = PathBuf::from(a.required_str("sourcePath")?);
                let limit = 20 * 1024 * 1024;
                if !src.is_file() {
                    return Err(invalid("sourcePath"));
                }
                let mut data = vec![];
                fs::File::open(&src)
                    .map_err(io)?
                    .take(limit + 1)
                    .read_to_end(&mut data)
                    .map_err(io)?;
                if data.len() as u64 > limit {
                    return Err(AppError::new(
                        ErrorCode::LimitExceeded,
                        "attachment exceeds 20 MiB",
                    )
                    .detail("limitBytes", limit));
                }
                let (ext, _) = image(&data).ok_or_else(|| invalid("sourcePath"))?;
                let sha = write::hash_of(&data);
                if let Some(item) = items.into_iter().find(|v| v["sha256"] == sha) {
                    return Ok(item);
                }
                let source = a
                    .opt_str("fileName")?
                    .unwrap_or_else(|| src.to_string_lossy().into_owned());
                let mut label = String::new();
                let stem = Path::new(source.rsplit(['/', '\\']).next().unwrap_or_default())
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy();
                for ch in stem.chars() {
                    if ch.is_alphanumeric() || matches!(ch, '_' | '.' | '-') {
                        label.push(ch)
                    } else if !label.ends_with('-') {
                        label.push('-')
                    }
                }
                let base = label
                    .trim_matches(['.', '-', '_'])
                    .chars()
                    .take(80)
                    .collect::<String>();
                let file = format!(
                    "{}-{}.{}",
                    &sha[..12],
                    if base.is_empty() { "image" } else { &base },
                    ext
                );
                let path = write::abs_path(d.root(), &format!("{dir}/{file}"))?;
                if path.exists() {
                    return Err(AppError::new(
                        ErrorCode::Conflict,
                        "attachment name collision",
                    ));
                }
                write::write_atomic(&path, &data)?;
                info(&dir, &id, &file, &data, &path)
            })
        }
    }
}
fn image(data: &[u8]) -> Option<(&'static str, &'static str)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(("png", "image/png"));
    }
    if data.starts_with(&[255, 216, 255]) {
        return Some(("jpg", "image/jpeg"));
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return Some(("gif", "image/gif"));
    }
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        return Some(("webp", "image/webp"));
    }
    let head = String::from_utf8_lossy(&data[..data.len().min(1024)])
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_lowercase();
    (head.starts_with("<svg") || head.starts_with("<?xml") && head.contains("<svg"))
        .then_some(("svg", "image/svg+xml"))
}
fn info(dir: &str, id: &str, file: &str, data: &[u8], path: &Path) -> Result<Value> {
    let stamp = write::mtime_text(&fs::metadata(path).map_err(io)?);
    Ok(
        json!({"id":file,"noteId":id,"fileName":file,"relativePath":format!("{dir}/{file}"),"bytes":data.len(),"sha256":write::hash_of(data),"contentType":image(data).map(|v|v.1),"createdAt":stamp}),
    )
}
fn scan(c: &Connection, root: &Path, pid: &str) -> Result<Value> {
    let mut disk = BTreeMap::new();
    let dir = write::abs_path(root, &format!("projects/{pid}/notes"))?;
    let mut pending = if dir.exists() { vec![dir] } else { vec![] };
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.')
                || name.contains(".tmp-")
                || ensure_inside(root, &path).is_err()
            {
                continue;
            }
            let kind = entry.file_type().map_err(io)?;
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            if !kind.is_file() || !name.ends_with(".md") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|_| invalid("filePath"))?
                .to_string_lossy()
                .replace('\\', "/");
            if let Some(stat) = write::current_stat(&path)? {
                disk.insert(rel, stat);
            }
        }
    }
    let scanned = disk.len();
    let mut missing = vec![];
    let mut modified = vec![];
    for row in query(c,"SELECT id,title,file_path path,file_hash hash,file_state state,deleted_at FROM notes ORDER BY id",[])?{
        let path=text(&row,"path");
        let stat=disk.remove(path);
        if !row["deleted_at"].is_null(){continue}
        match stat {
            None=>missing.push(json!({"noteId":row["id"],"title":row["title"],"filePath":path})),
            Some(s) if row["state"]=="missing"||s.hash!=text(&row,"hash")=>modified.push(json!({"noteId":row["id"],"filePath":path,"diskHash":s.hash,"dbHash":text(&row,"hash")})),
            _=>{}
        }
    }
    let orphans: Vec<_> = disk
        .into_iter()
        .map(|(path, s)| json!({"relPath":path,"size":s.size,"modTime":s.mtime}))
        .collect();
    Ok(
        json!({"projectId":pid,"scanned":scanned,"orphans":orphans,"missing":missing,"modified":modified,"generatedAt":now()}),
    )
}
fn apply(e: &mut Edit, a: &Args) -> Result<String> {
    let op = a.required_str("kind")?;
    let actor = a.required_str("actor")?;
    if !matches!(actor.as_str(), "user" | "mcp" | "ai") {
        return Err(invalid("actor"));
    }
    let id = if op == "adopt" {
        new_id()
    } else {
        a.required_str("noteId")?
    };
    if !is_valid_id(&id) {
        return Err(invalid("noteId"));
    }
    let mut title = String::new();
    let mut description = String::new();
    let mut at = now();
    let rel = if op == "adopt" {
        a.required_str("relPath")?
    } else {
        let row = metadata::live(e.c, &id)?;
        title = row.title;
        description = row.description;
        at = next_stamp(&row.updated_at);
        match op.as_str() {
            "mark_broken" => {
                e.c.execute("UPDATE notes SET file_state='missing' WHERE id=?", [&id])
                    .map_err(sql_error)?;
                return Ok(id);
            }
            "reattach" => a.required_str("newRelPath")?,
            "recreate" | "accept_external_edit" => row.file_path,
            _ => return Err(invalid("kind")),
        }
    }
    .replace('\\', "/");
    let path = write::note_path(e.root, e.pid, &rel)?;
    if e.c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM notes WHERE file_path=? COLLATE NOCASE AND id<>?)",
            params![rel, id],
            |r| r.get::<_, bool>(0),
        )
        .map_err(sql_error)?
    {
        return Err(AppError::new(
            ErrorCode::Conflict,
            "note path already registered",
        ));
    }
    let stat = if op == "recreate" {
        e.write(path.clone(), b"", None)?
    } else {
        write::current_stat(&path)?
            .ok_or_else(|| AppError::new(ErrorCode::NoteFileMissing, "missing note file"))?
    };
    if op == "adopt" || op == "accept_external_edit" {
        let body = fs::read_to_string(&path).map_err(io)?;
        if stat.hash != write::hash_of(body.as_bytes()) {
            return Err(AppError::new(
                ErrorCode::Conflict,
                "file changed during reconciliation",
            ));
        }
        let split = markdown::split(&body);
        if let Some(meta) = split.meta {
            description = meta.description.unwrap_or_default();
            if let Some(t) = meta.title.filter(|s| !s.trim().is_empty()) {
                title = t
            }
        }
        if op == "adopt" {
            if let Some(t) = a.opt_str("title")?.filter(|t| !t.trim().is_empty()) {
                title = t
            }
            if title.is_empty() {
                title = split
                    .body
                    .lines()
                    .filter_map(|l| l.strip_prefix("# "))
                    .map(str::trim)
                    .find(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        path.file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    })
            }
        }
    }
    let (event, label) = if op == "adopt" {
        let kind = a
            .opt_str("noteKind")?
            .unwrap_or_else(|| "scratchpad".into());
        if !notes::NOTE_KINDS.contains(&kind.as_str()) {
            return Err(invalid("noteKind"));
        }
        e.c.execute("INSERT INTO notes(id,title,description,file_path,kind,created_at,updated_at,file_hash,file_mtime) VALUES(?1,?2,?3,?4,?5,?6,?6,?7,?8)",
            params![id,title,description,rel,kind,at,stat.hash,stat.mtime]).map_err(sql_error)?;
        ("entity.created", format!("创建笔记：{title}"))
    } else {
        e.c.execute("UPDATE notes SET file_path=?,title=?,description=?,file_state='ok',file_hash=?,file_mtime=?,updated_at=? WHERE id=?",
            params![rel,title,description,stat.hash,stat.mtime,at,id]).map_err(sql_error)?;
        (
            "note.updated",
            match op.as_str() {
                "reattach" => "重新关联文件",
                "recreate" => "重建空正文",
                _ => "对账采纳磁盘内容",
            }
            .to_owned(),
        )
    };
    e.event(event, "note", &id, &label)?;
    Ok(id)
}
