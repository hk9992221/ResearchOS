use super::*;
mod charts;
mod dashboard;
mod documents;
mod experiments;
mod kanban;
mod notes;
mod papers;
mod projects;
mod search;
mod weekly;
fn patch(p: &Value, top: &[&str]) -> Value {
    let mut args = take(p, top);
    args["patch"] = drop_keys(p, top);
    args
}
fn offset(v: &Value) -> Result<u64> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
    if v.is_null() || v == "" {
        return Ok(0);
    }
    let data = B64
        .decode(v.as_str().unwrap_or(""))
        .map_err(|_| invalid("Invalid page cursor"))?;
    serde_json::from_slice::<Value>(&data)
        .ok()
        .and_then(|v| v["offset"].as_u64())
        .filter(|v| *v <= i32::MAX as u64)
        .ok_or_else(|| invalid("Invalid cursor"))
}
fn next(offset: u64, shown: usize, total: u64) -> Value {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
    let pos = offset + shown as u64;
    if pos >= total || shown == 0 {
        Value::Null
    } else {
        json!(B64.encode(json!({"offset":pos}).to_string()))
    }
}
impl Host {
    fn business(&self, g: &WorkspaceId, name: &str, p: &Value, call: &Invoke) -> Result {
        match name.split('_').next().unwrap_or_default() {
            "idea" | "evidence" | "task" | "kanban" | "column" | "checklist" => {
                kanban::execute(name, p, call)
            }
            "note" | "record" | "database" => notes::execute(self, g, name, p, call),
            "project" | "dashboard" | "relation" => dashboard::execute(self, g, name, p, call),
            "search" | "zotero" => search::execute(self, g, name, p, call),
            "paper" | "literature" => papers::execute(self, g, name, p, call),
            "report" => weekly::execute(name, p, call),
            "experiment" | "run" => experiments::execute(name, p, call),
            _ => Err(missing("Unknown MCP operation")),
        }
    }
}
type Invoke<'a> = dyn Fn(&'static str, Value) -> Result + 'a;
fn camel(k: &str) -> String {
    let mut upper = false;
    k.chars()
        .filter_map(|c| {
            if c == '_' {
                upper = true;
                None
            } else if upper {
                upper = false;
                Some(c.to_ascii_uppercase())
            } else {
                Some(c)
            }
        })
        .collect()
}
fn snake(k: &str) -> String {
    let mut out = String::new();
    for c in k.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase())
        } else {
            out.push(c)
        }
    }
    out
}
fn rename(value: &Value, key: fn(&str) -> String) -> Value {
    match value {
        Value::Array(v) => Value::Array(v.iter().map(|s| rename(s, key)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    (
                        key(k),
                        if matches!(
                            k.as_str(),
                            "versions"
                                | "runVersions"
                                | "run_versions"
                                | "metric_indices"
                                | "metricIndices"
                                | "expected_counts"
                                | "expectedCounts"
                                | "attachment_choices"
                                | "attachmentChoices"
                                | "mapping"
                                | "values"
                                | "metadata"
                                | "attributes"
                                | "metrics"
                                | "params"
                                | "config"
                                | "properties"
                                | "cells"
                                | "frontmatter"
                                | "data"
                                | "fields"
                                | "extra"
                                | "metadata_json"
                                | "values_json"
                                | "payload"
                                | "patch"
                                | "raw"
                        ) {
                            v.clone()
                        } else {
                            rename(v, key)
                        },
                    )
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}
fn input(a: &Value) -> Value {
    rename(a, camel)
}
fn output(a: &Value) -> Value {
    rename(a, snake)
}
fn take(a: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| a.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}
fn drop_keys(a: &Value, keys: &[&str]) -> Value {
    let mut v = a.clone();
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| !keys.contains(&k.as_str()))
    }
    v
}
fn remap(a: &Value, keys: &[(&str, &str)]) -> Value {
    let mut v = a.clone();
    if let Some(m) = v.as_object_mut() {
        for (src, dest) in keys {
            if let Some(x) = m.remove(*src) {
                m.insert(dest.to_string(), x);
            }
        }
    }
    v
}
fn job(v: &Value) -> Result {
    let job = required(v, "jobId")?;
    Ok(json!({"status":"job","job_id":job,"poll_after_ms":1000}))
}
fn audit_view(v: &Value, job: bool, detail: bool) -> Value {
    let mut obj = if job {
        take(
            v,
            &[
                "tool",
                "state",
                "progress",
                "stage",
                "readOnly",
                "createdAt",
                "startedAt",
                "finishedAt",
            ],
        )
    } else {
        take(
            v,
            &[
                "tool",
                "title",
                "summary",
                "note",
                "state",
                "clientId",
                "createdAt",
                "expiresAt",
                "resolvedAt",
                "resolvedBy",
            ],
        )
    };
    for field in ["projectId", "impact", "errorCode", "result", "error"] {
        if !v[field].is_null() && (!job || detail || field == "projectId") {
            obj[field] = v[field].clone()
        }
    }
    obj[if job { "jobId" } else { "confirmationId" }] = v["id"].clone();
    let mut result = output(&obj);
    if job
        && detail
        && matches!(
            v["tool"].as_str(),
            Some("paper_import" | "paper_folder_import" | "paper_refresh_metadata")
        )
        && !v["result"].is_null()
    {
        result["result"] = papers::report_view(&v["result"])
    }
    if job && detail && v["tool"] == "project_export" && v["result"].is_object() {
        let artifact = &v["result"];
        result["result"] = json!({"artifact_path":artifact["path"],"bytes":artifact["bytes"],"format":artifact["format"],
            "papers_included":artifact["papersIncluded"],"files_included":artifact["fileCount"],"archive_sha256":artifact["sha256"],"warnings":artifact["warnings"]})
    }
    result
}
fn import_view(plan: &Value) -> Value {
    let files = plan["files"].as_array();
    let verified = files
        .into_iter()
        .flatten()
        .filter(|f| f["matchesManifest"] == true)
        .count();
    json!({
        "plan_id":plan["planId"],"source_path":plan["sourcePath"],"container":plan["container"],
        "exported_at":plan["exportedAt"],"schema_project":plan["schemaVersion"],"schema_global":plan["schemaGlobal"].as_u64().unwrap_or(0),
        "project":{"id":plan["projectId"],"name":plan["projectName"]},"counts":plan["counts"],
        "integrity_ok":files.is_some_and(|f|f.len()==verified),"verified_files":verified,
        "issues":plan["issues"],"conflict":{"id_taken":plan["idConflict"],"name_taken":plan["nameConflict"]},
        "expires_at":plan["expiresAt"],"can_import":plan["canImport"]
    })
}
fn import_impact(plan: &Value, a: &Value) -> Result {
    if plan["canImport"] != true || a["mode"] == "restore_exact" && plan["idConflict"] == true {
        return Err(conflict("Project cannot be imported with this identity"));
    }
    Ok(
        json!({"project_id":plan["projectId"],"project_name":plan["projectName"],"bytes":plan["totalBytes"],
        "files":plan["fileCount"],"papers":plan["counts"]["papers"],"id_conflict":plan["idConflict"],
        "name_conflict":plan["nameConflict"],"mode":a["mode"],"name":a["name"],
        "manifest_hash":plan.get("manifestHash").cloned().unwrap_or_else(||json!(calls::digest(&plan["files"])))}),
    )
}
fn delete_impact(plan: &Value) -> Value {
    // Count changes and changes of identity both invalidate a pending deletion.
    let ids = take(plan, &["paperIds", "exclusivePaperIds", "sharedPaperIds"]);
    json!({"project_name":plan["projectName"],"entity_counts":plan["entityCounts"],"trashed":plan["trashedCount"],
        "blockers":plan["blockers"],"dir_bytes":plan["dirBytes"],"papers_shared":plan["sharedPaperIds"].as_array().map_or(0,Vec::len),
        "papers_orphaned":plan["exclusivePaperIds"].as_array().map_or(0,Vec::len),"paper_impact_known":plan["paperImpactUnknown"]!=true,
        "last_exported_at":plan["lastExportedAt"],"export_recommended":plan["exportRecommended"],"scope_hash":calls::digest(&ids)})
}
impl Host {
    pub(super) fn preview(
        &self,
        g: &WorkspaceId,
        client: &str,
        name: &str,
        a: &Value,
        safe: &Value,
    ) -> Result {
        let invoke = |channel, args| self.invoke(g, client, name, channel, args);
        match name {
            "project_delete" => Ok(delete_impact(&invoke(
                "project.delete.plan",
                json!({"id":a["project_id"]}),
            )?)),
            "trash_empty" => {
                let info = projects::trash_info(&invoke(
                    "trash.list",
                    json!({"projectId":a["project_id"]}),
                )?)?;
                if info["counts"] != a["expected_counts"] {
                    return Err(
                        conflict("Trash contents changed").detail("actual", info["counts"].clone())
                    );
                }
                Ok(info)
            }
            "project_import_confirm" => import_impact(
                &invoke(
                    "export.import.inspect",
                    json!({"sourcePath":a["source_path"]}),
                )?,
                a,
            ),
            "search_policy_set" => {
                let policy = invoke("search.policy.get", Value::Null)?;
                Ok(
                    json!({"previous_strategy":policy["strategy"],"strategy":a["strategy"],"external_model":a["strategy"]!="keyword"}),
                )
            }
            "paper_folder_delete" => papers::folder_impact(&input(a), &invoke),
            "paper_sync_apply" => {
                let report = invoke(
                    "literature.sync.check",
                    json!({"projectId":a["project_id"],"paperIds":[a["paper_id"]]}),
                )?;
                let item = report["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|v| v["paperId"] == a["paper_id"])
                    .ok_or_else(|| missing("Paper unavailable"))?;
                if !item["sourceHash"].is_string() {
                    return Err(AppError::new(
                        ErrorCode::ExternalUnavailable,
                        "Zotero PDF unavailable",
                    ));
                }
                if item["sourceHash"] != a["expected_new_hash"] {
                    return Err(conflict("Upstream hash changed")
                        .detail("current_source_hash", item["sourceHash"].clone()));
                }
                if item["changed"] == false {
                    return Ok(json!({"paper_id":a["paper_id"],"changed":false}));
                }
                if !item["localHash"].is_string() {
                    return Err(conflict("Local PDF unavailable"));
                }
                Ok(
                    json!({"paper_id":a["paper_id"],"old_hash":item["localHash"],"new_hash":item["sourceHash"],
                    "old_bytes":item["localSize"],"new_bytes":item["sourceSize"],"expected_new_hash":a["expected_new_hash"],
                    "upstream_path":null,"source_state":"ok","local_state":"ok"}),
                )
            }
            "report_confirm" => {
                let report = invoke(
                    "weekly.reports.get",
                    json!({"projectId":a["project_id"],"reportId":a["report_id"]}),
                )?;
                let mut impact = safe.clone();
                impact["updated_at"] = report["updatedAt"].clone();
                impact["content_hash"] = json!(calls::digest(&report["contentMd"]));
                Ok(impact)
            }
            _ => Ok(safe.clone()),
        }
    }
    pub(super) fn approve(
        &self,
        g: &WorkspaceId,
        client: &str,
        t: &Value,
        a: &Value,
        expected: &Value,
        safe: &Value,
    ) -> Result {
        let name = required(t, "name")?;
        let call = |channel, args| self.invoke(g, client, name, channel, args);
        let verify = |current: Value| {
            if &current == expected {
                Ok(())
            } else {
                Err(AppError::new(
                    ErrorCode::ConfirmationScopeMismatch,
                    "Scope changed since approval was requested",
                ))
            }
        };
        match name {
            "project_delete" => {
                let plan = call("project.delete.plan", json!({"id":a["project_id"]}))?;
                verify(delete_impact(&plan))?;
                Ok(output(&call(
                    "project.delete.confirm",
                    json!({"id":a["project_id"],"confirmName":plan["projectName"],"token":plan["confirmationToken"]}),
                )?))
            }
            "project_import_confirm" => {
                let plan = call(
                    "export.import.inspect",
                    json!({"sourcePath":a["source_path"]}),
                )?;
                verify(import_impact(&plan, a)?)?;
                let mut args = take(a, &["name"]);
                args["planId"] = plan["planId"].clone();
                args["newIdentity"] = json!(a["mode"] == "new_identity");
                let submitted = call("export.import.start", args)?;
                let result = self.jobs.wait(required(&submitted, "jobId")?)?.value()?;
                Ok(output(&take(
                    &result,
                    &[
                        "projectId",
                        "projectName",
                        "mode",
                        "restoredFiles",
                        "migratedSchema",
                        "brokenRefs",
                        "warnings",
                    ],
                )))
            }
            "paper_folder_delete" => {
                verify(self.preview(g, client, name, a, safe)?)?;
                let hash = required(expected, "hash")?;
                call(
                    "literature.folders.delete",
                    json!({"projectId":a["project_id"],"id":a["folder_id"],"expectedHash":hash}),
                )
            }
            _ => {
                verify(self.preview(g, client, name, a, safe)?)?;
                self.route(g, client, t, a)
            }
        }
    }
    pub(super) fn route(&self, g: &WorkspaceId, client: &str, tool: &Value, a: &Value) -> Result {
        let name = required(tool, "name")?;
        let invoke = |channel, args| self.invoke(g, client, name, channel, args);
        let mut p = input(a);
        match name {
            "server_status" => {
                let state = self.status()?;
                let zotero = invoke("literature.zotero.status", json!({}))
                    .is_ok_and(|v| v["available"] == true);
                let registry = self
                    .registry
                    .get()
                    .and_then(Weak::upgrade)
                    .ok_or_else(|| internal("Dispatcher closed"))?;
                let modules: Vec<_> = [
                    "project",
                    "notes",
                    "ideas",
                    "kanban",
                    "experiments",
                    "literature",
                    "weekly",
                    "search",
                    "backup",
                    "export",
                    "mcp",
                ]
                .into_iter()
                .filter(|name| {
                    crate::contracts::generated::COMMAND_CHANNELS
                        .iter()
                        .any(|ch| ch.starts_with(&format!("{name}.")) && registry.get(ch).is_some())
                })
                .collect();
                Ok(
                    json!({"app_version":VERSION,"mcp_versions":PROTOCOLS,"access_mode":state["accessMode"],"workspace_root":self.session.root(),"modules":modules,"ai_available":state["aiAvailable"],"zotero_available":zotero,"transports":["http"],"tool_count":state["toolsCount"]}),
                )
            }
            "job_get"
            | "job_list"
            | "job_cancel"
            | "confirmation_get"
            | "confirmation_list"
            | "confirmation_cancel" => {
                let (kind, op) = name.split_once('_').unwrap();
                let job = kind == "job";
                let key = format!("mcp.{kind}s.{op}");
                p = remap(&p, &[("jobId", "id"), ("confirmationId", "id")]);
                let v = if job {
                    self.jobs(g, &key, &p, Some(client))?
                } else {
                    self.confirmations(g, &key, &p, Some(client))?
                };
                match op {
                    "list" => Ok(
                        json!({format!("{kind}s"):v.as_array().into_iter().flatten().map(|v|audit_view(v,job,false)).collect::<Vec<_>>()}),
                    ),
                    "cancel" => Ok(
                        json!({format!("{kind}_id"):p["id"],"state":if job{"cancelling"}else{"cancelled"}}),
                    ),
                    _ => Ok(audit_view(&v, job, true)),
                }
            }
            "backup_status" => invoke("backup.status", Value::Null),
            "backup_cancel" => {
                invoke("backup.cancel", Value::Null)?;
                Ok(json!({"cancellation_requested":true}))
            }
            "backup_disable" => {
                invoke("backup.disable", Value::Null)?;
                Ok(json!({"disabled":true}))
            }
            "backup_save" | "backup_schedule" | "backup_restore" | "backup_list" => {
                let cmd = match name {
                    "backup_restore" => "backup.restore",
                    "backup_list" => "backup.list",
                    _ => "backup.save",
                };
                let value = invoke(cmd, p)?;
                Ok(if value.is_array() {
                    json!({"backups":output(&value)})
                } else {
                    output(&value)
                })
            }
            "paper_sync_check"
                if p["projectId"].as_str().map_or(true, str::is_empty)
                    && p["paperIds"].as_array().map_or(true, Vec::is_empty) =>
            {
                Err(invalid("Provide project_id or paper_ids"))
            }
            "paper_sync_check" => self.defer(
                g,
                client,
                tool,
                "literature.sync.check",
                p,
                papers::sync_view,
            ),
            "experiment_series" | "experiment_series_export" => {
                if p.get("x").is_some() != p.get("y").is_some() {
                    return Err(invalid("Provide both x and y"));
                }
                let export = name.ends_with("_export");
                self.defer(
                    g,
                    client,
                    tool,
                    "experiments.series",
                    drop_keys(&p, &["format"]),
                    move |v| if export { charts::series(v, &p) } else { Ok(v) },
                )
            }
            "report_export" => self.defer(g, client, tool, "weekly.reports.export", p, Ok),
            "project_export" => {
                if p["format"] == "tar_gz" {
                    p["format"] = json!("tar.gz")
                }
                if p["destDir"] == "" {
                    p = drop_keys(&p, &["destDir"])
                }
                job(&invoke("export.project.start", p)?)
            }
            "project_import_inspect" => Ok(import_view(&invoke("export.import.inspect", p)?)),
            _ => self.project_tools(g, name, &p, &invoke),
        }
    }
}
