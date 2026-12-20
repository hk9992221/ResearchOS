//! Project resources and the overview widgets use the same row projections.
use super::{
    domain::{sql_error, task_terminal_scope, with_db, Args, Domain, ProjectMeta},
    support::*,
    write,
};
use crate::storage::clock::{format_timestamp, parse_timestamp};
use chrono::{Datelike, Duration, Local, TimeZone};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::time::Instant;

pub(super) fn paired<T>(
    d: &Domain,
    pid: &str,
    f: impl FnOnce(&Connection, &Connection, &ProjectMeta) -> Result<T>,
) -> Result<T> {
    let p = d.project(pid)?;
    let g = d.global()?;
    let h = d.project_handle(pid)?;
    with_db(&g, |global| with_db(&h, |c| f(global, c, &p)))
}
pub(super) fn short(s: &str, limit: usize) -> String {
    if s.chars().count() <= limit {
        s.to_owned()
    } else {
        format!(
            "{}…",
            s.chars()
                .take(limit.saturating_sub(1))
                .collect::<String>()
                .trim_end()
        )
    }
}
pub(super) fn paper(g: &Connection, d: &Domain, id: &str) -> Result<Value> {
    let Some(row) = query(
        g,
        "SELECT metadata,file_path,file_state FROM papers WHERE id=?",
        [id],
    )?
    .pop() else {
        return Ok(
            json!({"id":id,"title":id.chars().take(8).collect::<String>(),"authors":"","year":0,"missing":true}),
        );
    };
    let m = parsed(text(&row, "metadata"));
    let mut names = vec![];
    for k in ["creators", "author"] {
        for v in array(&m[k]) {
            let s = format!("{} {}", text(v, "firstName"), text(v, "lastName"));
            let name = [s.trim(), text(v, "name"), text(v, "literal")]
                .into_iter()
                .find(|s| !s.is_empty());
            if let Some(s) = name {
                names.push(s.to_string())
            }
        }
        if !names.is_empty() {
            break;
        }
    }
    let year = m["issued"]["date-parts"][0][0]
        .as_i64()
        .or_else(|| text(&m, "date").get(..4)?.parse().ok())
        .or_else(|| m["year"].as_i64())
        .unwrap_or(0);
    let missing =
        row["file_state"] != "ok" || write::abs_path(d.root(), text(&row, "file_path")).is_err();
    Ok(
        json!({"id":id,"title":text(&m,"title"),"authors":names.join(", "),"year":year,"missing":missing}),
    )
}
fn papers(c: &Connection, g: &Connection, d: &Domain, limit: i64) -> Result<Vec<Value>> {
    query(
        c,
        "SELECT paper_id FROM project_papers ORDER BY linked_at DESC,paper_id LIMIT ?",
        [limit],
    )?
    .iter()
    .map(|v| paper(g, d, text(v, "paper_id")))
    .collect()
}
fn notes(c: &Connection, limit: i64) -> Result<Vec<Value>> {
    query(c,"SELECT id,title,kind,updated_at updatedAt FROM notes WHERE deleted_at IS NULL ORDER BY updated_at DESC,id LIMIT ?",[limit])
}
fn experiments(c: &Connection, limit: i64) -> Result<Vec<Value>> {
    query(c,"SELECT e.id,e.title,e.updated_at updatedAt,coalesce(nullif((SELECT r.status FROM runs r WHERE r.experiment_id=e.id AND r.deleted_at IS NULL ORDER BY r.updated_at DESC,r.created_at DESC,r.id LIMIT 1),''),'—') lastRunStatus,(SELECT count(*) FROM runs r WHERE r.experiment_id=e.id AND r.deleted_at IS NULL) runCount FROM experiments e WHERE e.deleted_at IS NULL ORDER BY e.updated_at DESC,e.id LIMIT ?",[limit])
}
fn ideas(c: &Connection, limit: i64) -> Result<Vec<Value>> {
    query(c,"SELECT id,title,status,updated_at updatedAt FROM ideas WHERE status IN ('Researching','Validating') AND deleted_at IS NULL ORDER BY updated_at DESC,id LIMIT ?",[limit])
}
fn tasks(c: &Connection, mode: &str) -> Result<Vec<Value>> {
    let extra=match mode{
        "blocked"=>" AND blocked=1 ORDER BY updated_at DESC,id LIMIT 5",
        "my"=>" ORDER BY (deadline IS NULL OR deadline=''),deadline,priority DESC,updated_at DESC,id LIMIT 8",
        _=>" ORDER BY (deadline IS NULL OR deadline=''),deadline,\"column\",updated_at DESC,id LIMIT 20"
    };
    let mut rows=query(c,&format!("SELECT id,title,\"column\",CASE lower(priority) WHEN 'high' THEN 3 WHEN 'medium' THEN 2 WHEN 'low' THEN 1 ELSE 0 END AS priority,deadline,blocked,updated_at updatedAt FROM tasks WHERE deleted_at IS NULL{}{extra}",task_terminal_scope(c)?),[])?;
    for v in &mut rows {
        v["blocked"] = json!(v["blocked"] == 1);
        let s = text(v, "deadline").trim();
        if !valid_date(s) && parse_timestamp(s).is_none() {
            v["deadline"] = Value::Null;
        }
    }
    Ok(rows)
}
fn counts(rows: Vec<Value>) -> Value {
    let mut result = json!({});
    for v in rows {
        result[text(&v, "k")] = v["n"].clone()
    }
    result
}
fn weekly(c: &Connection) -> Result<Value> {
    let today = Local::now().date_naive();
    let monday = today - Duration::days(today.weekday().num_days_from_monday().into());
    let midnight = |days| {
        Local
            .from_local_datetime(&(monday + Duration::days(days)).and_time(chrono::NaiveTime::MIN))
            .earliest()
            .map(|v| format_timestamp(v.timestamp_millis()))
            .ok_or_else(|| invalid("date"))
    };
    let start = midnight(0)?;
    let end = midnight(7)?;
    let report=query(c,"SELECT id,content_md FROM weekly_reports WHERE status='confirmed' AND deleted_at IS NULL AND period_start<=? AND period_end>=? ORDER BY period_start DESC,updated_at DESC,id DESC LIMIT 1",
        params![(monday+Duration::days(6)).to_string(),monday.to_string()])?.pop();
    if let Some(r) = report {
        return Ok(
            json!({"reportId":r["id"],"excerpt":short(text(&r,"content_md"),400),"confirmed":true,"activityCounts":{}}),
        );
    }
    let rows=query(c,"SELECT entity_type k,count(*) n FROM activities WHERE created_at>=? AND created_at<? GROUP BY entity_type ORDER BY n DESC,k LIMIT 6",params![start,end])?;
    Ok(json!({"reportId":null,"excerpt":"","confirmed":false,"activityCounts":counts(rows)}))
}
const WIDGETS: [(&str, &str); 8] = [
    ("current_focus", "currentFocus"),
    ("active_ideas", "activeIdeas"),
    ("recent_experiments", "recentExperiments"),
    ("my_tasks", "myTasks"),
    ("recent_notes", "recentNotes"),
    ("literature", "literature"),
    ("blocked_tasks", "blockedTasks"),
    ("weekly_progress", "weeklyProgress"),
];
fn overview(
    d: &Domain,
    p: &ProjectMeta,
    a: &Args,
    c: &Connection,
    g: &Connection,
) -> Result<Value> {
    if a.opt_str("refresh")?
        .is_some_and(|s| !WIDGETS.iter().any(|(key, _)| *key == s))
    {
        return Err(invalid("refresh"));
    }
    let mut result = json!({
        "project":{"id":p.id,"name":p.name,"summary":p.summary,"goals":p.goals,"status":if p.archived{"archived"}else{"active"},"createdAt":p.created_at,"archived":p.archived},
        "writable":!p.archived,"currentFocus":{"goalsExcerpt":short(&p.goals,200),"focusMd":p.focus_md,"focusEditable":!p.archived,"topIdeas":[]},
        "activeIdeas":[],"recentExperiments":[],"myTasks":{"weekPlanned":false,"items":[]},"recentNotes":[],"literature":[],"blockedTasks":{"items":[]},
        "weeklyProgress":{"reportId":null,"excerpt":"","confirmed":false,"activityCounts":{}},"generatedAt":now()
    });
    let mut views = vec![];
    for (kind, key) in WIDGETS {
        let start = Instant::now();
        let mut pending = false;
        let outcome = (|| -> Result<Value> {
            Ok(match key {
                "currentFocus" => {
                    let mut row = result[key].clone();
                    row["topIdeas"] = json!(ideas(c, 3)?);
                    row
                }
                "activeIdeas" => json!(ideas(c, 5)?),
                "recentExperiments" => {
                    pending = !c
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM runs WHERE deleted_at IS NULL)",
                            [],
                            |r| r.get::<_, bool>(0),
                        )
                        .map_err(sql_error)?;
                    json!(experiments(c, 5)?)
                }
                "myTasks" => {
                    pending = true;
                    json!({"weekPlanned":false,"items":tasks(c,"my")?})
                }
                "recentNotes" => json!(notes(c, 5)?),
                "literature" => json!(papers(c, g, d, 5)?),
                "blockedTasks" => {
                    pending = true;
                    json!({"items":tasks(c,"blocked")?})
                }
                _ => {
                    let v = weekly(c)?;
                    pending = v["confirmed"] != true;
                    v
                }
            })
        })();
        let timeout = start.elapsed().as_millis() > 500;
        let degraded = outcome.is_err() || timeout;
        let reason = if outcome.is_err() {
            Some("query_error")
        } else if timeout {
            Some("timeout")
        } else if pending {
            Some("pending_confirmation")
        } else {
            None
        };
        let available = outcome.is_ok();
        if let Ok(v) = outcome {
            result[key] = v
        }
        views.push(json!({"kind":kind,"available":available,"degraded":degraded,"reason":reason,"pendingConfirmation":pending&&available}));
    }
    result["widgets"] = Value::Array(views);
    Ok(result)
}
pub(super) fn handle(d: &Domain, a: &Args, ch: &str) -> Result<Value> {
    let pid = a.required_str(if ch == "project.resources" {
        "id"
    } else {
        "projectId"
    })?;
    paired(d, &pid, |g, c, p| {
        if ch == "project.overview" {
            return overview(d, p, a, c, g);
        }
        let note_counts = counts(query(
            c,
            "SELECT kind k,count(*) n FROM notes WHERE deleted_at IS NULL GROUP BY kind",
            [],
        )?);
        let buckets=counts(query(c,&format!("SELECT \"column\" k,count(*) n FROM tasks WHERE deleted_at IS NULL{} GROUP BY \"column\"",task_terminal_scope(c)?),[])?);
        Ok(
            json!({"papers":papers(c,g,d,20)?,"noteCounts":note_counts,"notes":notes(c,20)?,"experiments":experiments(c,20)?,"taskBuckets":buckets,"tasks":tasks(c,"resources")?}),
        )
    })
}
