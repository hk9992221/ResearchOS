//! Research history is stored in project_settings. Positions are hints only;
//! visible titles and parents are always resolved from this project.
use super::{
    domain::{sql_error, Args, Domain},
    reports::{paired, paper},
    support::*,
};
use crate::storage::clock::parse_timestamp;
use chrono::{DateTime, Local};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;

const OPEN_TASKS:&str=" FROM tasks t LEFT JOIN task_columns c ON c.name=t.\"column\"
 WHERE t.deleted_at IS NULL AND t.completed_at IS NULL AND t.archived_at IS NULL AND coalesce(c.is_done,0)=0";
fn source(kind: &str) -> Result<String> {
    Ok(match kind{
        "note"=>"SELECT id entityId,title,updated_at AS at FROM notes WHERE deleted_at IS NULL AND file_state='ok'".into(),
        "idea"=>"SELECT id entityId,title,updated_at AS at FROM ideas WHERE deleted_at IS NULL AND status IN ('New','Researching','Validating')".into(),
        "experiment"=>"SELECT id entityId,title,updated_at AS at FROM experiments WHERE deleted_at IS NULL".into(),
        "run"=>"SELECT r.id entityId,e.title||CASE WHEN r.title='' THEN '' ELSE ' · '||r.title END title,r.updated_at AS at,e.id experimentId FROM runs r JOIN experiments e ON e.id=r.experiment_id WHERE r.deleted_at IS NULL AND e.deleted_at IS NULL".into(),
        "task"=>format!("SELECT t.id entityId,t.title,t.updated_at AS at {OPEN_TASKS}"),
        _=>return Err(invalid("kind"))
    })
}
fn valid(position: &Value) -> bool {
    let kind = text(position, "kind");
    (kind == "pdf" || source(kind).is_ok())
        && (1..=64).contains(&text(position, "entityId").len())
        && parse_timestamp(text(position, "at")).is_some()
        && position
            .get("page")
            .map_or(true, |v| v.as_u64().is_some_and(|n| n > 0))
        && position.get("reading").is_none_or(|v| {
            kind == "pdf"
                && v.as_object().is_some_and(|m| {
                    m.iter().all(|(k, v)| match k.as_str() {
                        "mode" => matches!(v.as_str(), Some("original" | "zh" | "parallel")),
                        "revision" | "document" | "translation" | "block" => v
                            .as_str()
                            .is_some_and(|s| (1..=128).contains(&s.encode_utf16().count())),
                        _ => false,
                    })
                })
        })
        && position.get("cursor").map_or(true, |v| v.is_u64())
        && position.get("view").map_or(true, |v| {
            v.as_str().is_some_and(|s| {
                (1..=32).contains(&s.len())
                    && s.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_')
            })
        })
        && position.as_object().is_some_and(|m| {
            m.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "kind" | "at" | "entityId" | "page" | "cursor" | "view" | "reading"
                )
            })
        })
}
fn history(c: &Connection) -> Result<Vec<Value>> {
    let raw = c
        .query_row(
            "SELECT value FROM project_settings WHERE key='research.sessions'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?
        .unwrap_or_default();
    Ok(array(&parsed(&raw))
        .iter()
        .take(10)
        .filter(|v| {
            parse_timestamp(text(v, "endedAt")).is_some()
                && v["reminder"].is_string()
                && v["positions"].is_array()
                && array(&v["positions"]).iter().all(valid)
                && v["progress"].is_array()
        })
        .cloned()
        .collect())
}
fn progress(c: &Connection, today: bool) -> Result<Vec<Value>> {
    let rows=query(c,"SELECT CASE WHEN event_type='note.updated' THEN coalesce(json_extract(payload,'$.last_saved_at'),created_at) ELSE created_at END AS at,
      coalesce(json_extract(payload,'$.actor'),actor) actor,substr(json_extract(payload,'$.summary'),1,500) summary FROM activities
      WHERE created_at<=? AND json_valid(payload) AND NOT(entity_type='project' AND event_type='entity.created') ORDER BY at DESC,id DESC LIMIT 64",[now()])?;
    let mut day = today.then(|| Local::now().date_naive());
    let mut seen = HashSet::new();
    let mut out = vec![];
    for mut row in rows {
        let Some(t) = DateTime::parse_from_rfc3339(text(&row, "at")).ok() else {
            continue;
        };
        let date = t.with_timezone(&Local).date_naive();
        if *day.get_or_insert(date) != date {
            break;
        }
        let summary = text(&row, "summary").trim().to_owned();
        if summary.is_empty() || !seen.insert((text(&row, "actor").to_string(), summary.clone())) {
            continue;
        }
        row["summary"] = json!(summary);
        out.push(row);
        if out.len() == 8 {
            break;
        }
    }
    Ok(out)
}
fn recent_files(c: &Connection) -> Result<Vec<Value>> {
    let rows=query(c,"SELECT s.id,s.target_type kind,s.target_id entityId,s.file_manifest manifest,e.title,e.id experimentId FROM snapshots s
      LEFT JOIN runs r ON s.target_type='run' AND r.id=s.target_id AND r.deleted_at IS NULL
      JOIN experiments e ON e.id=CASE WHEN s.target_type='run' THEN r.experiment_id ELSE s.target_id END
      WHERE e.deleted_at IS NULL ORDER BY s.created_at DESC,s.id DESC LIMIT 3",[])?;
    let mut out = vec![];
    let mut seen = HashSet::new();
    for row in rows {
        let manifest = parsed(text(&row, "manifest"));
        for f in array(manifest.get("files").unwrap_or(&manifest)) {
            let path = text(f, "path");
            if path.is_empty()
                || !text(f, "exclusionReason").is_empty()
                || !text(f, "exclusion_reason").is_empty()
                || parse_timestamp(text(f, "mtime")).is_none()
                || !seen.insert((text(&row, "entityId").to_owned(), path.to_owned()))
            {
                continue;
            }
            out.push(json!({"kind":row["kind"],"entityId":row["entityId"],"title":row["title"],"experimentId":row["experimentId"],"at":f["mtime"],"view":"snapshots","snapshotId":row["id"],"source":path}));
        }
    }
    out.sort_by(|x, y| text(y, "at").cmp(text(x, "at")));
    out.truncate(3);
    Ok(out)
}
fn materials(
    d: &Domain,
    pid: &str,
    c: &Connection,
    g: &Connection,
    mut positions: Vec<Value>,
) -> Result<Vec<Value>> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    positions.sort_by(|x, y| text(y, "at").cmp(text(x, "at")));
    for mut item in positions {
        let kind = text(&item, "kind");
        let id = text(&item, "entityId");
        if !seen.insert((kind.to_string(), id.to_string())) {
            continue;
        }
        if kind == "pdf" {
            if !c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_papers WHERE project_id=? AND paper_id=?)",
                    params![pid, id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(sql_error)?
            {
                continue;
            }
            let v = paper(c, g, d, pid, id, &item["reading"])?;
            if v["missing"] == true {
                continue;
            }
            item["title"] = v["title"].clone();
        } else {
            let Some(v) = query(
                c,
                &format!("SELECT * FROM ({}) WHERE entityId=?", source(kind)?),
                [id],
            )?
            .pop() else {
                continue;
            };
            item["title"] = v["title"].clone();
            if v["experimentId"].is_string() {
                item["experimentId"] = v["experimentId"].clone()
            }
        }
        out.push(item);
    }
    let mut recent = vec![];
    for kind in ["note", "run", "experiment", "idea"] {
        for mut row in query(
            c,
            &format!("{} ORDER BY at DESC,entityId LIMIT ?", source(kind)?),
            [if kind == "note" { 3 } else { 1 }],
        )? {
            if seen.insert((kind.into(), text(&row, "entityId").into())) {
                row["kind"] = json!(kind);
                recent.push(row)
            }
        }
    }
    recent.sort_by(|x, y| text(y, "at").cmp(text(x, "at")));
    out.extend(recent);
    out.extend(recent_files(c)?);
    Ok(out)
}
pub(super) fn handle(d: &Domain, a: &Args, ch: &str) -> Result<Value> {
    let pid = a.required_str("projectId")?;
    let mut positions = a.array("positions")?.clone();
    if positions.len() > 12 || !positions.iter().all(valid) {
        return Err(invalid("positions"));
    }
    if ch == "project.endSession" {
        let reminder = limited(
            "reminder",
            a.opt_str("reminder")?
                .ok_or_else(|| invalid("reminder"))?
                .trim(),
            500,
        )?;
        return edit(d, &pid, |e| {
            let at = now();
            let row = json!({"endedAt":at,"reminder":reminder,"progress":progress(e.c,true)?,"positions":positions});
            let mut sessions = history(e.c)?;
            sessions.insert(0, row.clone());
            sessions.truncate(10);
            e.c.execute("INSERT INTO project_settings(key,value,updated_at) VALUES('research.sessions',?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
                params![Value::Array(sessions).to_string(),at]).map_err(sql_error)?;
            Ok(row)
        });
    }
    paired(d, &pid, |g, c, _| {
        let sessions = history(c)?;
        let last = sessions.first().unwrap_or(&Value::Null);
        positions.extend_from_slice(array(&last["positions"]));
        let materials = materials(d, &pid, c, g, positions)?;
        let mut tasks = vec![];
        for blocked in [false, true] {
            for mut row in query(c,&format!("SELECT t.id,t.title,t.updated_at updatedAt {OPEN_TASKS} AND t.blocked=? ORDER BY CASE c.kind WHEN 'in_progress' THEN 0 WHEN 'review' THEN 1 ELSE 2 END,coalesce(nullif(t.deadline,''),'9999-12-31'),CASE t.priority WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END,t.updated_at DESC,t.id LIMIT 3"),[blocked])?{
                row["blocked"]=json!(blocked); tasks.push(row)
            }
        }
        let rejected=query(c,"SELECT id,title,rejection_reason reason,updated_at updatedAt FROM ideas WHERE status='Rejected' AND deleted_at IS NULL ORDER BY updated_at DESC,id LIMIT 2",[])?;
        let mut changes = progress(c, false)?;
        if !sessions.is_empty()
            && changes
                .first()
                .map_or(true, |v| text(v, "at") <= text(last, "endedAt"))
        {
            changes = array(&last["progress"]).to_vec()
        }
        let until = now();
        let time = std::iter::once(text(last, "endedAt"))
            .chain(changes.iter().take(1).map(|v| text(v, "at")))
            .chain(
                materials
                    .iter()
                    .filter(|v| v["source"].is_null())
                    .map(|v| text(v, "at")),
            )
            .chain(tasks.iter().chain(&rejected).map(|v| text(v, "updatedAt")))
            .filter(|v| parse_timestamp(v).is_some() && *v <= until.as_str())
            .max();
        Ok(
            json!({"lastAt":time,"sessions":sessions,"progress":changes,"materials":materials,"tasks":tasks,"rejected":rejected}),
        )
    })
}
