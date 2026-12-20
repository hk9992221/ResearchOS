use super::*;
fn id_view(v: &Value, k: &str) -> Value {
    remap(&output(v), &[("id", k)])
}
fn views(v: &Value, key: &str) -> Value {
    Value::Array(
        v.as_array()
            .into_iter()
            .flatten()
            .map(|v| id_view(v, key))
            .collect(),
    )
}
fn target(p: &Value) -> Result {
    let (kind, key) = if p["runId"].is_string() {
        ("run", "runId")
    } else {
        ("experiment", "experimentId")
    };
    Ok(json!({"projectId":p["projectId"],"target":{"kind":kind,"id":required(p,key)?}}))
}
pub(super) fn execute(n: &str, p: &Value, call: &Invoke) -> Result {
    match n {
        "run_list" => Ok(json!({"runs":views(&call("experiments.runs.list",p.clone())?,"run_id")})),
        "run_create" => {
            Ok(json!({"run":id_view(&call("experiments.runs.create",p.clone())?,"run_id")}))
        }
        "run_update" => Ok(
            json!({"run":id_view(&call("experiments.runs.update",patch(p,&["projectId","runId","expectedUpdatedAt"]))?,"run_id")}),
        ),
        "run_delete" => call("experiments.runs.delete", p.clone()),
        "experiment_create" => {
            let v = call("experiments.create", p.clone())?;
            Ok(json!({"experiment":id_view(&v,"experiment_id"),"dir_ref":v["dirRef"]}))
        }
        "experiment_get" => {
            let v = call("experiments.get", p.clone())?;
            Ok(
                json!({"experiment":id_view(&v["experiment"],"experiment_id"),"dir_refs":v["dirRefs"],"runs":views(&v["runs"],"run_id"),
                "recent_snapshots":views(&v["recentSnapshots"],"snapshot_id"),"linked_ideas":v["linkedIdeas"]}),
            )
        }
        "experiment_update" | "experiment_relink_dir" => {
            let v = call(
                "experiments.update",
                patch(p, &["projectId", "experimentId", "expectedUpdatedAt"]),
            )?;
            if n == "experiment_relink_dir" {
                let updated = call("experiments.get", take(p, &["projectId", "experimentId"]))?;
                return Ok(
                    json!({"experiment_id":p["experimentId"],"dir_status":updated["dirRefs"].as_array().and_then(|v|v.first())}),
                );
            }
            Ok(json!({"experiment":id_view(&v,"experiment_id")}))
        }
        "experiment_delete" => call("experiments.delete", p.clone()),
        "experiment_list" => {
            let mut args = drop_keys(p, &["cursor"]);
            let start = offset(&p["cursor"])?;
            args["offset"] = json!(start);
            let limit = p["limit"].as_u64().unwrap_or(50);
            args["limit"] = json!(limit);
            let v = call("experiments.list", args)?;
            let rows = v["items"]
                .as_array()
                .or_else(|| v.as_array())
                .ok_or_else(|| internal("Invalid experiment list"))?;
            let total = v["total"]
                .as_u64()
                .unwrap_or(start + rows.len() as u64 + u64::from(rows.len() as u64 == limit));
            Ok(
                json!({"items":rows.iter().map(|r|id_view(r,"experiment_id")).collect::<Vec<_>>(),"next_cursor":next(start,rows.len(),total)}),
            )
        }
        "experiment_snapshot_get" => Ok(
            json!({"snapshot":id_view(&call("experiments.snapshots.get",p.clone())?,"snapshot_id")}),
        ),
        "experiment_snapshot_list" => Ok(
            json!({"snapshots":views(&call("experiments.snapshots.list",target(p)?)?,"snapshot_id")}),
        ),
        "experiment_generate_outline" => job(&call("experiments.ai.outline", p.clone())?),
        "experiment_scan" => job(&call("experiments.scan.start", target(p)?)?),
        "experiment_analyze_results" => {
            let mut args = target(p)?;
            args["experimentId"] = p["experimentId"].clone();
            if let Some(ids) = p.get("runIds") {
                args["runIds"] = ids.clone()
            }
            job(&call("experiments.ai.results", args)?)
        }
        "experiment_git_info" => Ok(remap(
            &output(&call("experiments.git.info", target(p)?)?),
            &[("repo_root", "repo")],
        )),
        "experiment_compare_table" => {
            let mut args = take(
                p,
                &[
                    "projectId",
                    "experimentId",
                    "runIds",
                    "baselineId",
                    "diffParams",
                    "directions",
                ],
            );
            args["table"] = take(
                p,
                &[
                    "format",
                    "caption",
                    "label",
                    "includeParams",
                    "includeMetrics",
                    "precision",
                    "highlightBest",
                    "showDelta",
                ],
            );
            let result = call("experiments.compare", args)?;
            Ok(
                json!({"format":result["format"],"table":result["table"],"baseline":result["baselineId"],"runs":result["runs"],"matrix":{"param_rows":result["paramRows"],"metric_rows":result["metricRows"]}}),
            )
        }
        "experiment_statistics" | "experiment_statistics_export" => {
            let args = drop_keys(p, &["mode", "format", "x", "y", "baselineId"]);
            let mut stats = call("experiments.statistics", args.clone())?;
            let manifest = super::charts::manifest(&stats, p)?;
            if n == "experiment_statistics_export" {
                return super::charts::export(&stats, p, manifest);
            }
            stats["manifest"] = manifest;
            Ok(stats)
        }
        _ => Err(missing("Unknown experiment operation")),
    }
}
