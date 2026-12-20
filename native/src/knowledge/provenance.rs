//! Timeline and idea lineage built from live rows, snapshots and status history.
use super::{
    context::{key, Data},
    domain::{Args, Domain},
    reports::{paired, short},
    support::*,
};
use crate::storage::clock::format_timestamp;
use chrono::{DateTime, Local};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

struct Range {
    from: Option<String>,
    to: Option<String>,
}
impl Range {
    fn has(&self, t: &str) -> bool {
        !t.is_empty()
            && self.from.as_ref().map_or(true, |v| t >= v.as_str())
            && self.to.as_ref().map_or(true, |v| t <= v.as_str())
    }
}
fn normalized(a: &Args, field: &str) -> Result<Option<String>> {
    a.opt_str(field)?
        .map(|v| {
            let s = if valid_date(&v) {
                format!("{v}T00:00:00Z")
            } else {
                v
            };
            DateTime::parse_from_rfc3339(&s)
                .map(|v| format_timestamp(v.timestamp_millis()))
                .map_err(|_| invalid(field))
        })
        .transpose()
}
fn kind(t: &str) -> &'static str {
    match t {
        "idea" => "idea_status_changed",
        "experiment" | "run" | "snapshot" => "experiment_analyzed",
        "evidence" => "evidence_recorded",
        "paper" => "paper_imported",
        "weekly_report" => "weekly_confirmed",
        _ => "note_created",
    }
}
fn milestone(t: &str, id: &str, name: &str, at: &str, label: &str) -> Value {
    json!({"id":format!("{t}:{id}"),"at":at,"kind":name,"entity":{"type":t,"id":id},"title":label,"summary":"","badge":"","linkedNodes":[],"routine":false})
}
fn collect(data: &Data, c: &Connection, range: &Range, milestones: bool) -> Result<Vec<Value>> {
    let mut nodes = vec![];
    for idea in data.by_type("idea") {
        let mut v = milestone(
            "idea",
            text(idea, "id"),
            "idea_proposed",
            text(idea, "createdAt"),
            text(idea, "title"),
        );
        v["summary"] = json!(short(text(idea, "description"), 200));
        v["badge"] = idea["status"].clone();
        nodes.push(v);
    }
    for edge in &data.links {
        if edge.rel != "derived_from" || edge.src.0 != "idea" || edge.dst.0 != "idea" {
            continue;
        }
        let Some(child) = data.rows.get(&edge.src) else {
            continue;
        };
        let mut v = milestone(
            "idea",
            &edge.src.1,
            "idea_derived",
            &edge.at,
            text(child, "title"),
        );
        v["id"] = json!(format!("derived:{}:{}", edge.src.1, edge.dst.1));
        v["badge"] = json!("derived_from");
        v["linkedNodes"] = json!([{"type":"idea","id":edge.dst.1}]);
        if let Some(parent) = data.rows.get(&edge.dst) {
            v["summary"] = json!(format!("派生自「{}」", text(parent, "title")))
        }
        nodes.push(v)
    }
    for item in &data.evidence {
        let title = data
            .rows
            .get(&key("idea", text(item, "ideaId")))
            .map(|v| text(v, "title"))
            .unwrap_or("证据");
        let mut v = milestone(
            "evidence",
            text(item, "id"),
            "evidence_recorded",
            text(item, "createdAt"),
            title,
        );
        v["summary"] = json!(short(text(item, "content"), 200));
        v["badge"] = json!(format!(
            "{}{}",
            text(item, "direction"),
            if item["confirmed"] == 1 {
                ""
            } else {
                " · draft"
            }
        ));
        v["linkedNodes"] = json!([{"type":"idea","id":item["ideaId"]},{"type":item["sourceType"],"id":item["sourceId"]}]);
        nodes.push(v)
    }
    for e in data.by_type("experiment") {
        let id = text(e, "id");
        let Some(s) = data
            .snapshots
            .iter()
            .find(|v| v["experimentId"] == id && range.has(text(v, "createdAt")))
        else {
            continue;
        };
        let mut v = milestone(
            "experiment",
            id,
            "experiment_analyzed",
            text(s, "createdAt"),
            text(e, "title"),
        );
        let git = parsed(text(s, "gitInfo"));
        let sha = git["short_sha"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| text(&git, "commit"));
        v["badge"] = json!(format!(
            "{}{}",
            sha.chars().take(8).collect::<String>(),
            if git["dirty"] == true { "*" } else { "" }
        ));
        v["summary"] = json!(super::context::digest(text(s, "metrics")));
        let mut links = data
            .links
            .iter()
            .filter(|l| l.rel == "validates" && l.src == key("experiment", id))
            .map(|l| json!({"type":l.dst.0,"id":l.dst.1}))
            .collect::<Vec<_>>();
        if s["targetType"] == "run" {
            links.push(json!({"type":"run","id":s["targetId"]}))
        }
        links.push(json!({"type":"snapshot","id":s["id"]}));
        v["linkedNodes"] = Value::Array(links);
        nodes.push(v)
    }
    for n in &data.notes {
        let mut v = milestone(
            "note",
            text(n, "id"),
            "note_created",
            text(n, "createdAt"),
            text(n, "title"),
        );
        v["summary"] = json!(short(
            &text(n, "body")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            160
        ));
        v["linkedNodes"] = n["links"].clone();
        nodes.push(v)
    }
    for p in data.by_type("paper") {
        nodes.push(milestone(
            "paper",
            text(p, "id"),
            "paper_imported",
            text(p, "createdAt"),
            text(p, "title"),
        ))
    }
    for w in query(c,"SELECT id,period_start||' ~ '||period_end title,coalesce(confirmed_at,updated_at) AS at FROM weekly_reports WHERE deleted_at IS NULL AND status='confirmed'",[])?{
        let mut v=milestone("weekly_report",text(&w,"id"),"weekly_confirmed",text(&w,"at"),text(&w,"title"));
        v["id"]=json!(format!("weekly:{}",text(&w,"id")));v["badge"]=json!("confirmed");nodes.push(v)
    }
    for r in query(c,"SELECT id,entity_type t,entity_id target,event_type event,payload,created_at AS at FROM activities WHERE event_type IN ('note.updated','entity.updated','status.changed')",[])?{
        let t=text(&r,"t");let id=text(&r,"target");let payload=parsed(text(&r,"payload"));
        let routine=r["event"]!="status.changed";
        if routine&&milestones||!routine&&t!="idea"{continue}
        let summary=text(&payload,"summary");
        let mut v=milestone(t,id,kind(t),text(&r,"at"),summary);
        let prefix=if routine{if r["event"]=="note.updated"{"edit"}else{"edited"}}else{"status"};
        v["id"]=json!(format!("{prefix}:{}",text(&r,"id")));
        if routine{v["routine"]=json!(true);v["badge"]=json!("updated");}
        else{
            v["summary"]=json!(summary);v["badge"]=json!(text(&payload["new"],"status"));
            if let Some(idea)=data.rows.get(&key("idea",id)){v["title"]=idea["title"].clone()}
            let mut links=data.evidence.iter().filter(|ev|ev["ideaId"]==id&&range.has(text(ev,"createdAt"))).map(|ev|json!({"type":"evidence","id":ev["id"]})).collect::<Vec<_>>();
            links.extend(data.links.iter().filter(|v|v.rel=="validates"&&v.dst.1==id&&range.has(&v.at)).map(|v|json!({"type":"experiment","id":v.src.1})));
            v["linkedNodes"]=Value::Array(links);
        }
        nodes.push(v)
    }
    nodes.retain(|v| range.has(text(v, "at")));
    nodes.sort_by(|a, b| {
        text(a, "at")
            .cmp(text(b, "at"))
            .then(text(a, "id").cmp(text(b, "id")))
    });
    Ok(nodes)
}
fn ancestors(data: &Data, focus: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::from([focus.to_owned()]);
    let mut stack = vec![key("idea", focus)];
    while let Some(id) = stack.pop() {
        for l in &data.links {
            if l.rel != "derived_from" {
                continue;
            }
            if let Some(k) = l.other(&id) {
                if k.0 == "idea" && seen.insert(k.1.clone()) {
                    stack.push(k.clone());
                }
            }
        }
    }
    seen
}
fn lineage(
    data: &Data,
    range: &Range,
    nodes: &[Value],
    family: Option<&BTreeSet<String>>,
) -> Value {
    let mut map = BTreeMap::new();
    let mut parents = BTreeMap::new();
    let mut order = vec![];
    let dated = range.from.is_some() || range.to.is_some();
    for idea in data.by_type("idea") {
        let id = text(idea, "id");
        if family.is_some_and(|ids| !ids.contains(id))
            || range
                .to
                .as_ref()
                .is_some_and(|end| text(idea, "createdAt") > end.as_str())
        {
            continue;
        }
        let related = nodes.iter().any(|v| {
            v["entity"]["id"] == id || array(&v["linkedNodes"]).iter().any(|r| r["id"] == id)
        });
        if dated && !related && !data.links.iter().any(|l| l.dst.1 == id && range.has(&l.at)) {
            continue;
        }
        let mut support = 0;
        let mut oppose = 0;
        let mut papers = BTreeSet::new();
        let mut notes = BTreeSet::new();
        let mut experiments = vec![];
        for ev in &data.evidence {
            if ev["ideaId"] != id || !range.has(text(ev, "createdAt")) {
                continue;
            }
            if ev["direction"] == "support" {
                support += 1
            } else {
                oppose += 1
            }
            if ev["sourceType"] == "paper" {
                papers.insert(text(ev, "sourceId").to_owned());
            }
            if ev["sourceType"] == "note" {
                notes.insert(text(ev, "sourceId").to_owned());
            }
        }
        for n in &data.notes {
            if !range.has(text(n, "createdAt"))
                || !array(&n["links"])
                    .iter()
                    .any(|v| v["type"] == "idea" && v["id"] == id)
            {
                continue;
            }
            notes.insert(text(n, "id").into());
            if !text(n, "paperId").is_empty() {
                papers.insert(text(n, "paperId").into());
            }
        }
        for e in &data.links {
            let Some(k) = e.other(&key("idea", id)) else {
                continue;
            };
            if range.to.as_ref().is_some_and(|end| &e.at > end) {
                continue;
            }
            match (e.rel.as_str(), k.0.as_str()) {
                ("derived_from", "idea") if e.src.1 == id => {
                    parents.insert(id.to_string(), k.1.clone());
                }
                ("validates", "experiment") => {
                    if let Some(v) = data.rows.get(k) {
                        let runs = data.runs(&k.1);
                        let badge = runs
                            .iter()
                            .find(|r| {
                                range
                                    .to
                                    .as_ref()
                                    .map_or(true, |t| text(r, "updatedAt") <= t.as_str())
                            })
                            .map(|r| text(r, "status"))
                            .unwrap_or("no_run");
                        experiments.push(json!({"id":k.1,"title":v["title"],"badge":badge}));
                    }
                }
                (_, "note") => {
                    notes.insert(k.1.clone());
                }
                (_, "paper") => {
                    papers.insert(k.1.clone());
                }
                _ => {}
            }
        }
        let refs = |kind: &str, ids: BTreeSet<String>| {
            ids.into_iter()
                .filter_map(|id| {
                    data.rows
                        .get(&key(kind, &id))
                        .map(|v| json!({"id":id,"title":v["title"],"badge":""}))
                })
                .collect::<Vec<_>>()
        };
        order.push((text(idea, "createdAt").to_owned(), id.to_owned()));
        map.insert(id.to_owned(),json!({"id":id,"title":idea["title"],"status":idea["status"],"rejectionReason":idea["rejectionReason"],"createdAt":idea["createdAt"],"updatedAt":idea["updatedAt"],
            "papers":refs("paper",papers),"notes":refs("note",notes),"experiments":experiments,"supportCount":support,"opposeCount":oppose,"children":[]}));
    }
    order.sort();
    // Remove before descending so malformed historical cycles remain finite.
    fn subtree(
        id: &str,
        map: &mut BTreeMap<String, Value>,
        children: &BTreeMap<String, Vec<String>>,
        depth: usize,
    ) -> Option<Value> {
        if depth > 48 {
            return None;
        }
        let mut row = map.remove(id)?;
        if let Some(ids) = children.get(id) {
            row["children"] = Value::Array(
                ids.iter()
                    .filter_map(|s| subtree(s, map, children, depth + 1))
                    .collect(),
            )
        }
        Some(row)
    }
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut roots = vec![];
    for (_, id) in &order {
        if let Some(parent) = parents.get(id).filter(|k| map.contains_key(*k)) {
            children.entry(parent.clone()).or_default().push(id.clone())
        } else {
            roots.push(id.clone())
        }
    }
    roots.extend(order.into_iter().map(|(_, id)| id));
    json!({"roots":roots.iter().filter_map(|id|subtree(id,&mut map,&children,0)).collect::<Vec<_>>()})
}
fn narrative(report: &Value) -> String {
    let mut lines = vec![
        format!("# 科研脉络 · {}\n", text(report, "projectName")),
        format!("生成时间：{}\n", text(report, "generatedAt")),
        "## 假设演化\n".to_string(),
    ];
    let mut failures = vec![];
    let mut basis = vec![];
    let mut stack = array(&report["focusedLineage"]["roots"])
        .iter()
        .rev()
        .map(|v| (0, v))
        .collect::<Vec<_>>();
    if stack.is_empty() {
        lines.push("（尚无可回放的 Idea 演化）".into())
    }
    while let Some((depth, node)) = stack.pop() {
        let title = text(node, "title");
        lines.push(format!(
            "{}- **{}**（{}） 支持 {} · 反对 {}",
            "  ".repeat(depth),
            title,
            text(node, "status"),
            node["supportCount"],
            node["opposeCount"]
        ));
        if node["status"] == "Rejected" || !text(node, "rejectionReason").is_empty() {
            failures.push(format!("- **{title}**：{}", text(node, "rejectionReason")))
        }
        for e in array(&node["experiments"]) {
            basis.push(format!(
                "- {title} · {} · {}",
                text(e, "title"),
                text(e, "badge")
            ))
        }
        stack.extend(
            array(&node["children"])
                .iter()
                .rev()
                .map(|v| (depth + 1, v)),
        );
    }
    lines.push("\n## 里程碑\n".into());
    for section in array(&report["sections"]) {
        lines.push(format!("### {}\n", text(section, "label")));
        for node in array(&section["nodes"]) {
            let label = match text(node, "kind") {
                "paper_imported" => "引入文献",
                "note_created" => "记录笔记",
                "idea_proposed" => "提出想法",
                "idea_derived" => "衍生想法",
                "idea_status_changed" => "想法状态",
                "experiment_analyzed" => "实验分析",
                "evidence_recorded" => "记录证据",
                _ => "确认周报",
            };
            lines.push(format!(
                "- {} · {label} · {} {}",
                text(node, "at")
                    .chars()
                    .take(16)
                    .collect::<String>()
                    .replace('T', " "),
                text(node, "title"),
                text(node, "badge")
            ));
            if !text(node, "summary").is_empty() {
                lines.push(format!("  - {}", text(node, "summary")))
            }
        }
    }
    if array(&report["sections"]).is_empty() {
        lines.push("（该范围内没有活动）".into())
    }
    lines.push("\n## 失败原因\n".into());
    if failures.is_empty() {
        failures.push("（没有被否决的假设）".into())
    }
    lines.extend(failures);
    lines.push("\n## 实验依据\n".into());
    if basis.is_empty() {
        basis.push("（没有关联实验）".into())
    }
    lines.extend(basis);
    lines.join("\n")
}
pub(super) fn handle(d: &Domain, a: &Args, _: &str) -> Result<Value> {
    let pid = a.required_str("projectId")?;
    let range = Range {
        from: normalized(a, "from")?,
        to: normalized(a, "to")?,
    };
    if matches!((&range.from,&range.to),(Some(from),Some(to)) if from>to) {
        return Err(invalid("to"));
    }
    let milestones = a.opt_bool("milestones")?.unwrap_or_default();
    let focus = a.opt_str("focusIdeaId")?.filter(|v| !v.is_empty());
    let month = match a.opt_str("granularity")?.as_deref() {
        None | Some("week") => false,
        Some("month") => true,
        _ => return Err(invalid("granularity")),
    };
    let markdown = match a.opt_str("format")?.as_deref() {
        None | Some("json") => false,
        Some("markdown") => true,
        _ => return Err(invalid("format")),
    };
    paired(d, &pid, |g, c, p| {
        let mut data = Data::load(d, &pid, g, c)?;
        if let Some(to) = &range.to {
            for r in query(c,"SELECT entity_id,payload FROM activities WHERE entity_type='idea' AND event_type='status.changed' AND created_at>? ORDER BY created_at DESC,id DESC",[to])?{
                if let Some(v)=data.rows.get_mut(&key("idea",text(&r,"entity_id"))){
                    let payload=parsed(text(&r,"payload"));
                    if payload["old"]["status"].is_string(){v["status"]=payload["old"]["status"].clone();}
                    if v["status"]!="Rejected"{v["rejectionReason"]=json!("")}
                }
            }
        }
        let mut nodes = collect(&data, c, &range, milestones)?;
        let all = lineage(&data, &range, &nodes, None);
        let focused = if let Some(id) = &focus {
            let family = ancestors(&data, id);
            let mut allowed = family.clone();
            for e in &data.links {
                if e.rel == "validates" && family.contains(&e.dst.1) {
                    allowed.insert(e.src.1.clone());
                }
            }
            for ev in &data.evidence {
                if family.contains(text(ev, "ideaId")) {
                    allowed.insert(text(ev, "id").to_owned());
                    allowed.insert(text(ev, "sourceId").into());
                }
            }
            for n in &data.notes {
                if array(&n["links"])
                    .iter()
                    .any(|v| family.contains(text(v, "id")))
                {
                    allowed.insert(text(n, "id").into());
                    allowed.insert(text(n, "paperId").into());
                }
            }
            nodes.retain(|v| allowed.contains(text(&v["entity"], "id")));
            lineage(&data, &range, &nodes, Some(&family))
        } else {
            all.clone()
        };
        let mut sections: BTreeMap<String, Value> = BTreeMap::new();
        for v in &nodes {
            let Ok(ts) = DateTime::parse_from_rfc3339(text(v, "at")) else {
                continue;
            };
            let k = ts
                .with_timezone(&Local)
                .format(if month { "%Y-%m" } else { "%G-W%V" })
                .to_string();
            let s = sections
                .entry(k.clone())
                .or_insert_with(|| json!({"key":k,"label":k,"at":v["at"],"nodes":[]}));
            if let Some(items) = s["nodes"].as_array_mut() {
                items.push(v.clone())
            }
        }
        let mut result = json!({"projectId":pid,"projectName":p.name,"from":range.from,"to":range.to,"focusIdeaId":focus,"milestones":milestones,"nodeCount":nodes.len(),"nodes":nodes,"sections":sections.into_values().collect::<Vec<_>>(),"lineage":all,"focusedLineage":focused,"markdown":null,"generatedAt":now()});
        if markdown {
            result["markdown"] = json!(narrative(&result))
        }
        Ok(result)
    })
}
