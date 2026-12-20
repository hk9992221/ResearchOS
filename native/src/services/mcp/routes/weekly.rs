use super::*;
fn period(v: &Value) -> Result {
    let start = required(v, "periodStart")?;
    let end = required(v, "periodEnd")?;
    if [start, end]
        .iter()
        .any(|t| chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d").is_err())
        || start > end
    {
        return Err(invalid("Invalid date range"));
    }
    Ok(json!({"start":start,"end":end}))
}
fn reports_for_project(key: &str, dates: &Value, call: &Invoke) -> Result<Vec<Value>> {
    let mut page = 1u64;
    let mut reports = Vec::new();
    loop {
        let v = call(
            "weekly.reports.list",
            json!({"projectId":key,"to":dates["end"],"status":["confirmed"],"page":page,"pageSize":100,"order":"period_start"}),
        )?;
        let rows = v["items"]
            .as_array()
            .ok_or_else(|| internal("Unexpected report list"))?;
        for item in rows {
            if item["periodEnd"].as_str() < dates["start"].as_str() {
                continue;
            }
            let detail = call(
                "weekly.reports.get",
                json!({"projectId":key,"reportId":item["reportId"]}),
            )?;
            if detail["status"] == "confirmed" && detail["deletedAt"].is_null() {
                reports.push(output(&detail))
            }
        }
        if rows.is_empty() || page * 100 >= v["total"].as_u64().unwrap_or(0) {
            break;
        }
        page += 1
    }
    Ok(reports)
}
fn summary(p: &Value, call: &Invoke) -> Result {
    let dates = period(p)?;
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    let title = match p["kind"].as_str() {
        Some("meeting") => "Meeting summary",
        Some("quarter") => "Quarterly summary",
        _ => "Monthly summary",
    };
    let mut sections = vec![format!("# {title}")];
    for key in p["projectIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !seen.insert(key) {
            continue;
        }
        let project = take(&call("project.get", json!({"id":key}))?, &["id", "name"]);
        sections.push(format!("## {}", required(&project, "name")?));
        let (reports, error) = match reports_for_project(key, &dates, call) {
            Ok(v) => (v, None),
            Err(e) => (vec![], Some(e.message().to_owned())),
        };
        if reports.is_empty() {
            sections.push(
                if error.is_some() {
                    "Unavailable"
                } else {
                    "No confirmed reports"
                }
                .into(),
            )
        }
        for r in &reports {
            sections.push(format!(
                "### {} ({} – {})\n\n{}",
                r["title"].as_str().unwrap_or(""),
                r["period_start"].as_str().unwrap_or(""),
                r["period_end"].as_str().unwrap_or(""),
                r["content_md"].as_str().unwrap_or("")
            ))
        }
        rows.push(json!({"project":project,"reports":reports,"error":error}))
    }
    let md = sections.join("\n\n");
    let escaped = md
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let html=format!("<!doctype html><html><meta charset=\"utf-8\"><title>{title}</title><body><pre style=\"white-space:pre-wrap\">{escaped}</pre></body></html>");
    Ok(json!({"rows":rows,"markdown":md,"html":html}))
}
pub(super) fn execute(n: &str, p: &Value, call: &Invoke) -> Result {
    let project = || take(p, &["projectId"]);
    match n {
        "report_create" | "report_digest" => {
            let mut args = take(p, &["projectId", "maxEvents"]);
            args["period"] = period(p)?;
            if n == "report_digest" {
                return Ok(json!({"digest":output(&call("weekly.digest.get",args)?)}));
            }
            args["skeleton"] = json!(false);
            let v = call("weekly.reports.create", args)?;
            Ok(json!({"report_id":v["reportId"],"status":v["status"]}))
        }
        "report_list" => {
            let mut args = take(p, &["projectId", "from", "to"]);
            if let Some(status) = p.get("status") {
                args["status"] = if status.is_array() {
                    status.clone()
                } else {
                    json!([status])
                }
            }
            let start = offset(&p["cursor"])?;
            let limit = p["limit"].as_u64().unwrap_or(50).clamp(1, 200);
            let mut items = Vec::new();
            let mut total = 0u64;
            while (items.len() as u64) < limit {
                let pos = start + items.len() as u64;
                args["pageSize"] = json!(100);
                args["page"] = json!(pos / 100 + 1);
                let page = call("weekly.reports.list", args.clone())?;
                total = page["total"].as_u64().unwrap_or(0);
                let count = items.len();
                items.extend(
                    page["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .skip((pos % 100) as usize)
                        .take(limit as usize - count)
                        .map(output),
                );
                if count == items.len() || start + items.len() as u64 >= total {
                    break;
                }
            }
            Ok(json!({"items":items,"total":total,"next_cursor":next(start,items.len(),total)}))
        }
        "report_get" => {
            let r = call("weekly.reports.get", p.clone())?;
            Ok(json!({"report":output(&drop_keys(&r,&["contentMd"])),"content_md":r["contentMd"]}))
        }
        "report_summary" => summary(p, call),
        "report_update" => Ok(json!({"report":output(&call("weekly.reports.update",p.clone())?)})),
        "report_validate" => Ok(take(
            &call("weekly.reports.validate", p.clone())?,
            &["ok", "violations"],
        )),
        "report_confirm" => Ok(output(&call("weekly.reports.confirm", p.clone())?)),
        "report_delete" => call("weekly.reports.delete", p.clone()),
        "report_generate" => {
            let r = call("weekly.reports.get", take(p, &["projectId", "reportId"]))?;
            let mut args = project();
            args["period"] = period(&r)?;
            for k in ["replace", "skillId"] {
                if let Some(v) = p.get(k) {
                    args[k] = v.clone()
                }
            }
            job(&call("weekly.reports.generate", args)?)
        }
        _ => Err(missing("Unknown report operation")),
    }
}
