use super::*;
use crate::contracts::{DashboardSnapshot, DashboardUpdate};
fn entity(db: &Arc<DbHandle>, pid: &str, t: &str, key: &str) -> Result<(String, bool)> {
    let sql = match t {
        "paper" | "pdf" => {
            "SELECT paper_id,0 FROM project_papers WHERE paper_id=?1 AND project_id=?2"
        }
        "note" => "SELECT title,deleted_at IS NOT NULL FROM notes WHERE id=?1",
        "idea" => "SELECT title,deleted_at IS NOT NULL FROM ideas WHERE id=?1",
        "task" => "SELECT title,deleted_at IS NOT NULL FROM tasks WHERE id=?1",
        "experiment" => "SELECT title,deleted_at IS NOT NULL FROM experiments WHERE id=?1",
        "run" => "SELECT id,deleted_at IS NOT NULL FROM runs WHERE id=?1",
        "weekly_report" => {
            "SELECT period_start,deleted_at IS NOT NULL FROM weekly_reports WHERE id=?1"
        }
        "db_record" => "SELECT title,deleted_at IS NOT NULL FROM db_records WHERE id=?1",
        "db_field" => "SELECT name,deleted_at IS NOT NULL FROM db_fields WHERE id=?1",
        "research_database" => {
            "SELECT name,deleted_at IS NOT NULL FROM research_databases WHERE id=?1"
        }
        "snapshot" => "SELECT id,0 FROM snapshots WHERE id=?1",
        "evidence" => "SELECT content,deleted_at IS NOT NULL FROM evidence WHERE id=?1",
        "entity_relation" => "SELECT relation,0 FROM entity_relations WHERE id=?1",
        "project" if key == pid => return Ok((pid.to_string(), false)),
        _ => {
            return Err(AppError::new(
                ErrorCode::BadEntityType,
                "Invalid entity type",
            ))
        }
    };
    with(db, |c| {
        let get = |r: &Row<'_>| Ok((r.get(0)?, r.get(1)?));
        if sql.contains("?2") {
            c.query_row(sql, [key, pid], get)
        } else {
            c.query_row(sql, [key], get)
        }
    })
}
fn relation(h: &Host, n: &str, p: &Value) -> Result {
    let pid = required(p, "projectId")?;
    let db = project(&h.session, pid, n != "relation_list")?;
    if n == "relation_list" {
        let src = p["srcId"].is_string();
        let (t, k, kind, ref_id) = if src {
            ("src_type", "src_id", "srcType", "srcId")
        } else {
            ("dst_type", "dst_id", "dstType", "dstId")
        };
        let typ = required(p, kind)?;
        let key = required(p, ref_id)?;
        let mut list=rows(&db,&format!("SELECT src_type,src_id,relation,dst_type,dst_id,id FROM entity_relations WHERE {t}=?1 AND {k}=?2 AND (?3 IS NULL OR relation=?3) ORDER BY created_at,id"),params![typ,key,p["relation"].as_str()],|r|{
            let text=|i|r.get::<_,String>(i);
            Ok(json!({"src_type":text(0)?,"src_id":text(1)?,"relation":text(2)?,"dst_type":text(3)?,"dst_id":text(4)?,"relation_id":text(5)?}))
        })?;
        for link in &mut list {
            let (kind, id) = if src {
                ("dst_type", "dst_id")
            } else {
                ("src_type", "src_id")
            };
            let info = entity(&db, pid, required(link, kind)?, required(link, id)?);
            link["missing"] = json!(info.is_err());
            if let Ok((title, deleted)) = info {
                link["title"] = json!(title);
                link["deleted"] = json!(deleted)
            } else {
                link["title"] = Value::Null;
                link["deleted"] = json!(false)
            }
        }
        return Ok(json!({"relations":list}));
    }
    let st = required(p, "srcType")?;
    let sk = required(p, "srcId")?;
    let dt = required(p, "dstType")?;
    let dk = required(p, "dstId")?;
    let rel = required(p, "relation")?;
    if st == dt && sk == dk {
        return Err(AppError::new(
            ErrorCode::SelfRelation,
            "Cannot link an entity to itself",
        ));
    }
    if !matches!(
        (st, rel, dt),
        ("note", "references", "note" | "paper")
            | ("idea", "derived_from", "idea")
            | ("experiment", "validates", "idea")
            | (
                "task",
                "deliverable_of",
                "note" | "idea" | "experiment" | "run" | "weekly_report"
            )
            | (_, "related_to", _)
    ) || [st, dt].contains(&"pdf")
    {
        return Err(AppError::new(
            ErrorCode::RelationNotAllowed,
            "Invalid relation direction",
        ));
    }
    let add = n == "relation_add";
    if add && (entity(&db, pid, st, sk)?.1 || entity(&db, pid, dt, dk)?.1) {
        return Err(AppError::new(
            ErrorCode::EntityDeleted,
            "An endpoint has been deleted",
        ));
    }
    let key = if add {
        id()
    } else {
        required(p, "relationId")?.to_string()
    };
    let data = output(&drop_keys(p, &["projectId"]));
    let (changed, actual) = with(&db, |c| {
        let tx = c.unchecked_transaction()?;
        let stamp = now_timestamp();
        let old=tx.query_row("SELECT id FROM entity_relations WHERE src_type=?1 AND src_id=?2 AND relation=?3 AND dst_type=?4 AND dst_id=?5",params![st,sk,rel,dt,dk],|r|r.get::<_,String>(0)).optional()?;
        if add {
            if let Some(existing) = old {
                return Ok((false, existing));
            }
            tx.execute("INSERT INTO entity_relations(id,src_type,src_id,relation,dst_type,dst_id,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![key,st,sk,rel,dt,dk,stamp])?;
        } else {
            if old.as_deref() != Some(&key) {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            tx.execute("DELETE FROM entity_relations WHERE id=?1", [&key])?;
        }
        let kind = if add {
            "relation.added"
        } else {
            "relation.removed"
        };
        let body = json!({"actor":"mcp","summary":kind,(if add{"new"}else{"old"}):data});
        tx.execute("INSERT INTO activities(id,event_type,entity_type,entity_id,payload,actor,created_at) VALUES(?1,?2,?3,?4,?5,'mcp',?6)",params![id(),kind,st,sk,body.to_string(),stamp])?;
        tx.commit()?;
        Ok((true, key))
    })?;
    if changed {
        event(
            h.events.as_ref(),
            "entity.changed",
            json!({"projectId":pid,"entityType":st,"entityId":sk,"op":"updated"}),
        )
    }
    Ok(if add {
        json!({"added":changed,"relation_id":actual})
    } else {
        json!({"removed":true})
    })
}
fn material(h: &Host, p: &Value) -> Result {
    let pid = required(p, "projectId")?;
    let key = required(p, "entityId")?;
    let kind = required(p, "kind")?;
    let db = project(&h.session, pid, false)?;
    let paper = p.get("splitPaperId");
    let note = p.get("splitNoteId");
    if (paper.is_some() && note.is_some())
        || (kind != "note"
            && ["splitPaperId", "splitNoteId", "block", "cursor"]
                .iter()
                .any(|k| p.get(*k).is_some()))
        || ((p.get("page").is_some() && paper.is_none() || p.get("annotation").is_some())
            && kind != "pdf")
        || p["splitNoteId"] == key
    {
        return Err(invalid("Invalid material location"));
    }
    let check = |t, k| -> Result<()> {
        if entity(&db, pid, t, k)?.1 {
            return Err(missing("Material was deleted"));
        }
        Ok(())
    };
    check(kind, key)?;
    if note.is_some() {
        check("note", required(p, "splitNoteId")?)?
    }
    if paper.is_some() {
        check("pdf", required(p, "splitPaperId")?)?
    }
    let mut path = url::Url::parse("https://localhost/").map_err(internal)?;
    {
        let mut segments = path
            .path_segments_mut()
            .map_err(|_| invalid("Invalid route"))?;
        segments.extend(["p", pid, if kind == "pdf" { "paper" } else { kind }, key]);
        if kind == "pdf" {
            segments.push("pdf");
        }
    }
    for (k, q) in [
        ("page", "page"),
        ("annotation", "annotation"),
        ("cursor", "cursor"),
        ("block", "block"),
        ("query", "q"),
        ("offset", "offset"),
        ("splitPaperId", "studyPaper"),
        ("splitNoteId", "studyNote"),
    ] {
        if let Some(v) = p.get(k) {
            path.query_pairs_mut().append_pair(
                q,
                &v.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string()),
            );
        }
    }
    let route = &path[url::Position::BeforePath..];
    h.dashboard.get().ok_or_else(unavailable)?.open(route)?;
    Ok(json!({"path":route}))
}
fn unavailable() -> AppError {
    AppError::new(ErrorCode::ExternalUnavailable, "Desktop not connected")
}
pub(super) fn execute(h: &Host, g: &WorkspaceId, n: &str, p: &Value, call: &Invoke) -> Result {
    h.session
        .ensure_generation(g)
        .map_err(|e| to_app_error(&e))?;
    let root = h
        .session
        .root()
        .ok_or_else(unavailable)?
        .to_string_lossy()
        .to_string();
    let pid = p["projectId"].as_str();
    let desktop = h.dashboard.get();
    let read = || desktop.ok_or_else(unavailable)?.read(&root, pid);
    let set = |update| desktop.ok_or_else(unavailable)?.update(&root, update);
    match n {
        "relation_add" | "relation_remove" | "relation_list" => relation(h, n, p),
        "dashboard_tasks" => Ok(output(&call("project.dashboardTasks", p.clone())?)),
        "project_open_material" => material(h, p),
        "project_resume" | "project_end_session" => {
            let mut args = p.clone();
            if args.get("positions").is_none() {
                args["positions"] = json!(read().unwrap_or_default().positions)
            }
            if n == "project_end_session" && args.get("reminder").is_none() {
                args["reminder"] = json!("")
            }
            call(
                if n == "project_resume" {
                    "project.resume"
                } else {
                    "project.endSession"
                },
                args,
            )
        }
        "dashboard_capture" => {
            let target = match required(p, "kind")? {
                "task" if !p["bodyMd"].is_string() => "project.tasks.quickAdd",
                "note" if !p["column"].is_string() && !p["weekPlan"].is_string() => {
                    "project.notes.quickAdd"
                }
                "idea"
                    if !p["bodyMd"].is_string()
                        && !p["column"].is_string()
                        && !p["weekPlan"].is_string() =>
                {
                    "project.ideas.quickAdd"
                }
                _ => return Err(invalid("Fields do not match capture kind")),
            };
            let created = call(target, drop_keys(p, &["kind", "remember"]))?;
            let remembered = p["remember"] != false
                && set(DashboardUpdate {
                    pinned: None,
                    capture: Some(pid.map(str::to_owned)),
                })
                .is_ok();
            Ok(
                json!({"project_id":pid,"kind":p["kind"],"entity_id":created.get("id").unwrap_or(&created["noteId"]),"remembered":remembered}),
            )
        }
        "dashboard_preferences_update" => {
            let pinned = p
                .get("pinnedProjectIds")
                .map(|v| serde_json::from_value::<Vec<String>>(v.clone()).map_err(invalid_text))
                .transpose()?;
            let capture = p
                .get("captureProjectId")
                .map(|v| v.as_str().map(str::to_string));
            if pinned.is_none() && capture.is_none() {
                return Err(invalid("Select a preference to update"));
            }
            for key in pinned.iter().flatten().chain(capture.iter().flatten()) {
                if call("project.get", json!({"id":key}))?["status"] != "active" {
                    return Err(invalid("Project is archived"));
                }
            }
            set(DashboardUpdate { pinned, capture })?;
            let state = read()?;
            Ok(json!({"pinned_project_ids":state.pinned,"capture_project_id":state.capture}))
        }
        "dashboard_get" => {
            let mut result = call("project.dashboard", take(p, &["refresh"]))?;
            let state = read();
            result["desktop_available"] = json!(state.is_ok());
            let DashboardSnapshot {
                mut pinned,
                capture,
                mut recent,
                ..
            } = state.unwrap_or_default();
            if let Some(rows) = result["projects"].as_array_mut() {
                let active = |id: &str| {
                    rows.iter()
                        .any(|row| row["archived"] != true && row["project"]["id"] == id)
                };
                pinned.retain(|s| active(s));
                recent.retain(|r| r["projectId"].as_str().is_some_and(active));
                let saved = capture.filter(|s| active(s));
                if let Some(days) = p["inactiveDays"].as_i64().filter(|n| *n > 0) {
                    let cutoff = timestamp(-days * 86400);
                    rows.retain(|r| {
                        r["archived"] != true
                            && r["degraded"] != true
                            && r["lastResearchActivityAt"]
                                .as_str()
                                .or(r["lastActivityAt"].as_str())
                                .or(r["project"]["createdAt"].as_str())
                                .is_some_and(|at| at <= cutoff.as_str())
                    })
                }
                rows.sort_by_key(|r| {
                    pinned
                        .iter()
                        .position(|pid| r["project"]["id"] == *pid)
                        .unwrap_or(usize::MAX)
                });
                result["capture_project_id"] = json!(saved)
            }
            result["pinned_project_ids"] = json!(pinned);
            result["recent_work"] = json!(recent);
            Ok(result)
        }
        _ => Err(missing("Unknown dashboard action")),
    }
}
fn invalid_text(e: serde_json::Error) -> AppError {
    invalid(e.to_string())
}
