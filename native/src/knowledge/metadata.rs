//! Markdown metadata, lecture notes, tag membership and outbound links.
use super::{
    domain::{sql_error, Args, Domain},
    ids::new_id,
    markdown,
    notes::{self, NoteRow},
    support::*,
    write,
};
use crate::contracts::{AppError, ErrorCode};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(super) fn live(c: &Connection, id: &str) -> Result<NoteRow> {
    let row = notes::load_note(c, id)?.ok_or_else(|| missing(id))?;
    if row.deleted_at.is_some() {
        return Err(deleted(id));
    }
    Ok(row)
}
fn tags(c: &Connection, id: &str) -> Result<Vec<String>> {
    let mut s=c.prepare_cached("SELECT t.name FROM entity_tags et JOIN tags t ON t.id=et.tag_id WHERE et.entity_type='note' AND et.entity_id=? AND t.deleted_at IS NULL ORDER BY t.name").map_err(sql_error)?;
    let rows = s
        .query_map([id], |r| r.get::<_, String>(0))
        .map_err(sql_error)?;
    rows.collect::<rusqlite::Result<_>>().map_err(sql_error)
}
fn change_tags(c: &Connection, id: &str, entries: &[String], remove: bool) -> Result<bool> {
    let mut changed = false;
    for entry in entries {
        let label = name("tag", entry, 64)?;
        let hit=c.query_row("SELECT id FROM tags WHERE deleted_at IS NULL AND (id=?1 OR name=?1 COLLATE NOCASE) ORDER BY id=?1 DESC LIMIT 1",[&label],|r|r.get::<_,String>(0)).optional().map_err(sql_error)?;
        let tag = match hit {
            Some(v) => v,
            None if remove => continue,
            None => {
                let tag = new_id();
                c.execute(
                    "INSERT INTO tags(id,name,created_at,updated_at) VALUES (?1,?2,?3,?3)",
                    params![tag, label, now()],
                )
                .map_err(sql_error)?;
                tag
            }
        };
        let count=if remove{c.execute("DELETE FROM entity_tags WHERE tag_id=? AND entity_type='note' AND entity_id=?",params![tag,id])}
            else{c.execute("INSERT OR IGNORE INTO entity_tags(tag_id,entity_type,entity_id,created_at) VALUES (?,'note',?,?)",params![tag,id,now()])}.map_err(sql_error)?;
        changed |= count > 0;
    }
    Ok(changed)
}

fn lecture(c: &Connection, kind: &str, obj: &Value) -> Result<Value> {
    if kind != "scratchpad" {
        return Err(invalid("lecture"));
    }
    let args = Args::object(obj, "lecture")?;
    let course = name("course", &args.required_str("course")?, 200)?;
    let session = name("session", &args.required_str("session")?, 80)?;
    let topic = limited(
        "topic",
        args.opt_str("topic")?
            .ok_or_else(|| invalid("topic"))?
            .trim(),
        200,
    )?;
    let date = args.required_str("date")?;
    if !valid_date(&date) {
        return Err(invalid("date"));
    }
    let reviewed = args
        .opt_bool("reviewed")?
        .ok_or_else(|| invalid("reviewed"))?;
    let mut out =
        json!({"course":course,"session":session,"topic":topic,"date":date,"reviewed":reviewed});
    if let Some(paper) = args.opt_str("handoutPaperId")? {
        if !c
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM project_papers WHERE paper_id=?)",
                [&paper],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql_error)?
        {
            return Err(invalid("handoutPaperId"));
        }
        out["handoutPaperId"] = json!(paper);
    }
    Ok(out)
}
fn store_file(
    e: &mut Edit,
    row: &NoteRow,
    body: &str,
    meta: Option<markdown::Meta>,
    prev: Option<Vec<u8>>,
) -> Result<()> {
    let path = write::note_path(e.root, e.pid, &row.file_path)?;
    let data = markdown::join(
        &markdown::merge_meta(
            markdown::meta_from_row(
                &row.id,
                &row.kind,
                &row.title,
                &row.description,
                &tags(e.c, &row.id)?,
                &row.created_at,
                &row.updated_at,
            ),
            meta,
        ),
        body,
    );
    let stat = e.write(path, data.as_bytes(), prev)?;
    e.c.execute(
        "UPDATE notes SET file_hash=?,file_mtime=?,file_state='ok' WHERE id=?",
        params![stat.hash, stat.mtime, row.id],
    )
    .map_err(sql_error)?;
    Ok(())
}
pub(super) fn rewrite(e: &mut Edit, id: &str) -> Result<()> {
    let row = live(e.c, id)?;
    let path = write::note_path(e.root, e.pid, &row.file_path)?;
    let prev = write::read_bytes(&path)?
        .ok_or_else(|| AppError::new(ErrorCode::NoteFileMissing, "missing note file"))?;
    let hash = write::hash_of(&prev);
    if row
        .file_hash
        .as_ref()
        .is_some_and(|h| !h.is_empty() && h != &hash)
    {
        return Err(
            AppError::new(ErrorCode::Conflict, "note file changed on disk")
                .detail("currentHash", hash),
        );
    }
    let text = std::str::from_utf8(&prev).map_err(|_| invalid("filePath"))?;
    let split = markdown::split(text);
    let body = split.body.to_owned();
    store_file(e, &row, &body, split.meta, Some(prev))
}
pub(super) fn create(
    e: &mut Edit,
    kind: &str,
    title: &str,
    body: &str,
    details: Option<&Args>,
) -> Result<String> {
    if !notes::NOTE_KINDS.contains(&kind) {
        return Err(invalid("kind"));
    }
    if body.len() > notes::MAX_BODY_BYTES {
        return Err(AppError::new(
            ErrorCode::LimitExceeded,
            "note exceeds 5 MiB",
        ));
    }
    let mut description = String::new();
    let mut paper = None;
    let mut meta = json!({});
    let mut tag_names = vec![];
    if let Some(a) = details {
        description = limited(
            "description",
            &a.opt_str("description")?.unwrap_or_default(),
            4000,
        )?;
        paper = a.opt_str("paperId")?;
        if let Some(id) = &paper {
            if !e
                .c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_papers WHERE paper_id=?)",
                    [id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(sql_error)?
            {
                return Err(invalid("paperId"));
            }
        }
        tag_names = a.opt_strings("tags")?;
        if let Some(lec) = a.get("lecture") {
            meta["lecture"] = lecture(e.c, kind, lec)?
        }
    }
    let id = new_id();
    let at = now();
    let path = format!("projects/{}/notes/{id}.md", e.pid);
    e.c.execute("INSERT INTO notes(id,title,file_path,kind,description,paper_id,meta_json,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8)",
        params![id,title,path,kind,description,paper,if meta==json!({}){String::new()}else{meta.to_string()},at]).map_err(|err|if err.sqlite_error_code()==Some(rusqlite::ErrorCode::ConstraintViolation){AppError::new(ErrorCode::Conflict,"a note for this target already exists")}else{sql_error(err)})?;
    change_tags(e.c, &id, &tag_names, false)?;
    let row = live(e.c, &id)?;
    store_file(e, &row, body, None, None)?;
    e.event("entity.created", "note", &id, &format!("创建笔记：{title}"))?;
    Ok(id)
}
fn update(e: &mut Edit, id: &str, a: &Args) -> Result<Value> {
    let row = live(e.c, id)?;
    let before = row.to_json(&tags(e.c, id)?);
    check_version(a, &before)?;
    let patch = a.nested("patch")?;
    if ["title", "description", "lecture"]
        .iter()
        .all(|key| patch.get(key).is_none())
    {
        return Err(invalid("patch"));
    }
    let title = if let Some(t) = patch.opt_str("title")? {
        name("title", &t, 200)?
    } else {
        row.title.clone()
    };
    let description = limited(
        "description",
        &patch
            .opt_str("description")?
            .unwrap_or_else(|| row.description.clone()),
        4000,
    )?;
    let mut meta = before["metaJson"].clone();
    if !meta.is_object() {
        meta = json!({})
    }
    if let Some(obj) = patch.get("lecture") {
        meta["lecture"] = lecture(e.c, &row.kind, obj)?
    }
    let header = title != row.title || description != row.description;
    if !header && meta == before["metaJson"] {
        return Ok(before);
    }
    e.c.execute(
        "UPDATE notes SET title=?,description=?,meta_json=?,updated_at=? WHERE id=?",
        params![
            title,
            description,
            meta.to_string(),
            next_stamp(&row.updated_at),
            id
        ],
    )
    .map_err(sql_error)?;
    if header {
        rewrite(e, id)?;
    }
    e.event("note.updated", "note", id, "更新笔记元数据")?;
    Ok(live(e.c, id)?.to_json(&tags(e.c, id)?))
}

pub(super) fn handle(d: &Domain, a: &Args, channel: &str) -> Result<Value> {
    let pid = a.required_str("projectId")?;
    match channel {
        "notes.tags.list" => read(d, &pid, |c| {
            Ok(Value::Array(query(c,"SELECT id,name,color,created_at createdAt,updated_at updatedAt,deleted_at deletedAt FROM tags WHERE deleted_at IS NULL ORDER BY lower(name),id",[])?))
        }),
        "notes.links.outbound" => outbound(d, a),
        "notes.create" | "project.notes.quickAdd" => edit(d, &pid, |e| {
            let quick = channel == "project.notes.quickAdd";
            let kind = if quick {
                "scratchpad".into()
            } else {
                a.opt_str("kind")?.unwrap_or_else(|| "scratchpad".into())
            };
            let title = match a.opt_str("title")? {
                Some(t) if !quick || !t.trim().is_empty() => name("title", &t, 200)?,
                _ if quick => format!("Quick note {}", now()[..16].replace('T', " ")),
                _ => String::new(),
            };
            let id = create(
                e,
                &kind,
                &title,
                &a.opt_str("bodyMd")?.unwrap_or_default(),
                (!quick).then_some(a),
            )?;
            if quick {
                return Ok(json!({"noteId":id}));
            }
            Ok(live(e.c, &id)?.to_json(&tags(e.c, &id)?))
        }),
        _ => edit(d, &pid, |e| {
            let id = a.required_str("noteId")?;
            match channel {
                "notes.updateMeta" => update(e, &id, a),
                "notes.delete" => {
                    soft_delete(e, "note", &id, false)?;
                    Ok(json!({"deleted":true}))
                }
                "notes.restore" => {
                    soft_delete(e, "note", &id, true)?;
                    Ok(live(e.c, &id)?.to_json(&tags(e.c, &id)?))
                }
                "notes.tags.add" | "notes.tags.remove" => {
                    let row = live(e.c, &id)?;
                    let names = a.opt_strings("tags")?;
                    if names.is_empty() || names.len() > 50 {
                        return Err(invalid("tags"));
                    }
                    if change_tags(e.c, &id, &names, channel == "notes.tags.remove")? {
                        e.c.execute(
                            "UPDATE notes SET updated_at=? WHERE id=?",
                            params![next_stamp(&row.updated_at), id],
                        )
                        .map_err(sql_error)?;
                        rewrite(e, &id)?;
                        e.event("note.updated", "note", &id, "更新标签")?;
                    }
                    Ok(json!(tags(e.c, &id)?))
                }
                _ => Err(missing(channel)),
            }
        }),
    }
}

fn outbound(d: &Domain, a: &Args) -> Result<Value> {
    static LINKS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"ros://([a-z_]+)/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:[?#]([^\s)>\]]+))?|\]\(\s*([^()\s]+?\.md)(?:#[^()\s]*)?\s*\)").unwrap()
    });
    let (p, n) = notes::load_live(d, a)?;
    let Some(bytes) = write::read_bytes(&write::note_path(d.root(), &p.id, &n.file_path)?)? else {
        return Ok(json!([]));
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut out = vec![];
    read(d, &p.id, |c| {
        let body = super::html::references(markdown::split(&text).body);
        for hit in LINKS.captures_iter(&body) {
            let (href, kind, id, page) = if let Some(md) = hit.get(4) {
                let href = md.as_str();
                (
                    href,
                    "note",
                    href.rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches(".md"),
                    None,
                )
            } else {
                let page = hit
                    .get(3)
                    .and_then(|s| {
                        url::form_urlencoded::parse(s.as_str().as_bytes())
                            .find(|(k, _)| k == "page")
                            .and_then(|(_, v)| v.parse::<u64>().ok())
                    })
                    .filter(|p| *p > 0 && *p <= 9007199254740991);
                (&hit[0], &hit[1], &hit[2], page)
            };
            let resolved = if kind == "paper" {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_papers WHERE paper_id=?)",
                    [id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(sql_error)?
            } else if let Ok(table) = entity_table(kind) {
                c.query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM {table} WHERE id=? AND deleted_at IS NULL)"
                    ),
                    [id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(sql_error)?
            } else {
                false
            };
            out.push(
                json!({"href":href,"type":kind,"targetId":id,"pageNo":page,"resolved":resolved}),
            );
        }
        Ok(Value::Array(out))
    })
}
