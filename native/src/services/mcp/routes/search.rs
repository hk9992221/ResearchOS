//! Preserve MCP search conditions, capability limits and per-scope job history.
use super::*;
use crate::library::store::{self, Partition};

fn parse(p: &Value) -> Result<(String, Value, Value)> {
    let raw = p["query"]
        .as_str()
        .ok_or_else(|| invalid("Expected search query"))?;
    let mut filters = json!({});
    let mut tokens = Vec::new();
    let query = if p["parseConditions"] == false {
        raw.to_string()
    } else {
        let parts =
            regex::Regex::new(r#""[^"]*"|'[^']*'|“[^”]*”|‘[^’]*’|「[^」]*」|[^\s"“”‘’「」']+"#)
                .map_err(internal)?;
        let mut words = Vec::new();
        for word in parts.find_iter(raw).map(|m| m.as_str()) {
            let parsed = match word.split_once(':') {
                Some(("type", v))
                    if matches!(v, "note" | "paper" | "idea" | "experiment" | "db_record") =>
                {
                    let mut kinds = filters["entityTypes"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    kinds.push(json!(v));
                    filters["entityTypes"] = json!(kinds);
                    true
                }
                Some(("year", v)) if v.len() == 4 && v.bytes().all(|v| v.is_ascii_digit()) => {
                    if let Some(y) = v.parse::<u32>().ok().filter(|y| (1000..=2999).contains(y)) {
                        filters["yearMin"] = json!(y);
                        filters["yearMax"] = json!(y);
                        true
                    } else {
                        false
                    }
                }
                Some(("updated", v)) => {
                    if let Some(days) = v
                        .strip_suffix('d')
                        .filter(|s| s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|s| s.parse::<i64>().ok())
                    {
                        filters["updatedAfter"] = json!(timestamp(-days * 86400));
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if parsed {
                tokens.push(word)
            } else {
                words.push(word)
            }
        }
        words.join(" ")
    };
    if let Some(v) = p.get("kinds") {
        filters["entityTypes"] = v.clone();
    }
    for key in [
        "sources",
        "yearMin",
        "yearMax",
        "authors",
        "paperIds",
        "updatedAfter",
    ] {
        if let Some(value) = p.get(key) {
            filters[key] = value.clone();
        }
    }
    if matches!((filters["yearMin"].as_i64(),filters["yearMax"].as_i64()),(Some(a),Some(b)) if a>b)
    {
        return Err(invalid("year_min must not exceed year_max"));
    }
    Ok((query, filters, json!(tokens)))
}

// A remote caller may narrow the user's model policy but cannot enable a
// separate service which the workspace has not authorized.
fn mode<'a>(configured: &str, p: &'a Value) -> (&'static str, &'a str) {
    let requested = p["strategy"].as_str().unwrap_or(configured);
    let mode = match &p["rerank"] {
        Value::Bool(false) => "off",
        Value::String(value) => value.as_str(),
        _ => "auto",
    };
    let allowed = matches!(configured, "rerank" | "rerank_decision");
    let use_decision = matches!(configured, "decision" | "rerank_decision")
        && matches!(requested, "decision" | "rerank_decision");
    let rerank = allowed && (mode == "force" || matches!(requested, "rerank" | "rerank_decision"));
    let strategy = if configured == "keyword" || requested == "keyword" {
        "keyword"
    } else {
        match (use_decision, rerank) {
            (true, true) => "rerank_decision",
            (true, false) => "decision",
            (false, true) => "rerank",
            _ => "hybrid",
        }
    };
    (
        strategy,
        if !allowed && mode == "force" {
            "auto"
        } else {
            mode
        },
    )
}

fn hit(row: &Value) -> Value {
    let mut result = output(&take(
        row,
        &[
            "docId",
            "source",
            "entityId",
            "title",
            "projectName",
            "archived",
            "deleted",
            "updatedAt",
            "snippet",
        ],
    ));
    let nullable = |v: &Value| if v == "" { Value::Null } else { v.clone() };
    result["kind"] = row["entityType"].clone();
    result["project_id"] = nullable(&row["projectId"]);
    for k in ["snippets", "locator", "score"] {
        result[k] = row[k].clone()
    }
    for k in ["pageNo", "blockNo", "heading", "rects"] {
        result[snake(k)] = row["locator"][k].clone()
    }
    if result["rects"].is_null() {
        result["rects"] = json!([])
    }
    let target = &row["target"];
    result["target"] = json!({"kind":target["kind"],"project_id":nullable(&target["projectId"]),"entity_id":target["entityId"],
        "paper_id":nullable(&target["paperId"]),"pdf_path":nullable(&target["pdfPath"]),"page_no":target["locator"]["pageNo"],
        "locator":target["locator"],"source":target["source"]});
    result
}
fn jobs(h: &Host, g: &WorkspaceId, scope: &Value, id: Option<&str>) -> Result<Vec<Value>> {
    let (db, partition, pid) = if scope["scope"] == "global" {
        (h.db(g)?, Partition::Global, "")
    } else {
        let pid = required(scope, "projectId")?;
        h.session
            .open_project(g, pid)
            .map_err(|e| to_app_error(&e))?;
        (
            h.session
                .project_handle(g, pid)
                .map_err(|e| to_app_error(&e))?,
            Partition::Project,
            pid,
        )
    };
    let rows = db
        .with(|conn| {
            if let Some(id) = id {
                Ok(store::job(conn, partition, id)?
                    .into_iter()
                    .collect::<Vec<_>>())
            } else {
                store::recent_jobs(conn, partition, 10)
            }
        })
        .map_err(|e| to_app_error(&e))?;
    let rows = rows
        .into_iter()
        .filter(|row| row.scope_id == pid && row.scope_kind == partition.scope_kind())
        .map(|job| {
            let mut data = output(&take(
                &job.to_json(),
                &[
                    "jobId",
                    "state",
                    "scopeKind",
                    "total",
                    "processed",
                    "failed",
                    "cancelRequested",
                    "createdAt",
                    "startedAt",
                    "finishedAt",
                ],
            ));
            data["project_id"] = json!((!pid.is_empty()).then_some(pid));
            data["last_error"] = json!(job.last_error.as_ref().map(|_| "索引处理发生错误"));
            data
        })
        .collect::<Vec<_>>();
    if id.is_some() && rows.is_empty() {
        return Err(missing("Index job not found in requested scope"));
    }
    Ok(rows)
}
pub(super) fn execute(h: &Host, g: &WorkspaceId, n: &str, p: &Value, call: &Invoke) -> Result {
    let mut scope = take(p, &["projectId", "scope"]);
    if matches!(
        n,
        "search" | "search_index_status" | "search_reindex" | "search_index_cancel"
    ) {
        match required(p, "scope")? {
            "global" if !p["projectId"].is_string() => {}
            "project" if p["projectId"].as_str().is_some_and(|s| !s.is_empty()) => {}
            _ => {
                return Err(invalid(
                    "project_id must be supplied only with project scope",
                ))
            }
        }
    }
    match n {
        "search" => {
            let (query, filters, tokens) = parse(p)?;
            let mut args = take(
                p,
                &["limit", "offset", "includeDeleted", "scope", "projectId"],
            );
            args["query"] = json!(query);
            args["filters"] = filters.clone();
            let policy = call("search.policy.get", Value::Null)?;
            let (strategy, rerank) = mode(required(&policy, "strategy")?, p);
            args["strategy"] = json!(strategy);
            args["rerank"] = json!(rerank);
            let v = call("search.query", args)?;
            let mut result = output(&take(
                &v,
                &[
                    "total",
                    "tookMs",
                    "hasMore",
                    "partial",
                    "degraded",
                    "indexEpoch",
                ],
            ));
            result["hits"] = Value::Array(
                v["hits"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(hit)
                    .collect(),
            );
            result["timings"] = v["timings"].clone();
            result["parsed_query"] = json!(query);
            result["parsed_conditions"] = tokens;
            result["filters"] = filters;
            result["configured_strategy"] = policy["strategy"].clone();
            result["effective_strategy"] = json!(strategy);
            result["effective_rerank"] = json!(rerank);
            if v["degraded"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|code| code == "rerank_timeout" || code == "rerank_unavailable")
            {
                result["warning"] = json!({"code":"RERANK_UNAVAILABLE"});
            }
            Ok(result)
        }
        "search_index_status" => {
            let data = call("search.index.status", scope.clone())?;
            let mut v = output(&data);
            v["doc_counts"] = take(&data, &["docs", "chunks", "dirty", "failed"]);
            v["state"] = json!(if data["indexing"] == true {
                "indexing"
            } else if data["lastError"].is_string() || data["failed"].as_i64().unwrap_or(0) > 0 {
                "degraded"
            } else {
                "ready"
            });
            if !data["lastError"].is_null() {
                v["last_error"] = json!("索引处理发生错误");
            }
            let records = jobs(h, g, &scope, p["jobId"].as_str())?;
            if p.get("jobId").is_some() {
                v["job"] = records[0].clone();
            }
            let active = if p.get("jobId").is_some() {
                jobs(h, g, &scope, None)?
            } else {
                records.clone()
            };
            v["active_jobs"] = Value::Array(
                active
                    .into_iter()
                    .filter(|row| row["state"] == "pending" || row["state"] == "running")
                    .collect(),
            );
            v["jobs"] = Value::Array(records);
            Ok(v)
        }
        "search_policy_get" => {
            let mut config = call("search.policy.get", Value::Null)?;
            let state = call("search.index.status", json!({"scope":"global"}))?;
            config["vector_available"] = state["vectorAvailable"].clone();
            config["rerank_status"] = state["rerankStatus"].clone();
            Ok(config)
        }
        "search_policy_set" => call("search.policy.set", p.clone()),
        "search_reindex" => {
            for k in ["reparsePdf", "rebuildVector"] {
                if let Some(v) = p.get(k) {
                    scope[k] = v.clone()
                }
            }
            job(&call("search.index.reindex", scope)?)
        }
        "search_index_cancel" => {
            jobs(h, g, &scope, Some(required(p, "jobId")?))?;
            call("search.index.cancel", take(p, &["jobId"]))?;
            Ok(json!({"job_id":p["jobId"],"cancel_requested":true}))
        }
        "search_preferences_get" | "search_preferences_update" => {
            h.session
                .ensure_generation(g)
                .map_err(|e| to_app_error(&e))?;
            let root = h.session.root().ok_or_else(|| invalid("No workspace"))?;
            if n.ends_with("_get") {
                call("search.preferences.get", json!({"root":root}))
            } else {
                call("search.preferences.update", json!({"root":root,"change":p}))
            }
        }
        "zotero_status" => {
            let v = call("literature.zotero.status", json!({"refresh":true}))?;
            Ok(
                json!({"connected":v["available"],"api_mode":if v["mode"]=="unavailable"{json!("sqlite")}else{v["mode"].clone()},
                "local_api":{"available":v["mode"]=="local_api","base_url":v["localApiUrl"]},
                "checked_at":timestamp(0),"data_dir":v["dataDir"],"zotero_version":null,
                "last_error":v["lastError"],"diagnostics":v["diagnostics"]}),
            )
        }
        "zotero_libraries" => {
            Ok(json!({"libraries":call("literature.zotero.libraries",Value::Null)?}))
        }
        "zotero_collections" => {
            let mut result = call(
                "literature.zotero.collections",
                json!({"libraryId":p["libraryId"].as_str().unwrap_or("0")}),
            )?;
            if let Some(parent) = p.get("parentKey") {
                if let Some(rows) = result.as_array_mut() {
                    rows.retain(|v| v["parentKey"] == *parent)
                }
            }
            Ok(json!({"collections":result}))
        }
        "zotero_items" => {
            let mut args = remap(&drop_keys(p, &["cursor"]), &[("q", "query")]);
            let start =
                if let Some(offset) = p["cursor"].as_str().and_then(|s| s.parse::<u64>().ok()) {
                    offset
                } else {
                    offset(&p["cursor"])?
                };
            args["offset"] = json!(start);
            args["libraryId"] = json!(p["libraryId"].as_str().unwrap_or("0"));
            let page = call("literature.zotero.items", args)?;
            let items = page["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    let mut item = take(row, &["key", "title", "creators", "year"]);
                    item["has_pdf"] = json!(row["attachments"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|a| a["resolvable"] == true));
                    item
                })
                .collect::<Vec<_>>();
            Ok(json!({"items":items,"next_cursor":page["nextCursor"]}))
        }
        _ => Err(missing("Unknown search action")),
    }
}
