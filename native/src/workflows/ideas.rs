use super::*;

const STATES: &[&str] = &[
    "New",
    "Researching",
    "Validating",
    "Supported",
    "PartiallySupported",
    "Inconclusive",
    "Rejected",
    "OnHold",
];
const DIRECTIONS: &[&str] = &["support", "oppose"];
const IDEA:&str="id,title,description,status,nullif(rejection_reason,'') rejection_reason,verification_plan,created_at,updated_at,deleted_at";

pub(super) fn read(c: &str) -> bool {
    matches!(
        c,
        "ideas.list" | "ideas.get" | "ideas.history" | "ideas.evidence.list" | "ideas.evidence.get"
    )
}
pub(super) fn run(p: &Project, c: &str, v: &Value) -> Result {
    match c {
        "ideas.create" | "ideas.derive" => create(p, v, c == "ideas.derive"),
        "ideas.list" => list(p, v),
        _ if c.starts_with("ideas.evidence.") => evidence(p, c, v),
        _ => {
            let key = req(v, "ideaId")?;
            let mut old = idea(
                p,
                key,
                matches!(
                    c,
                    "ideas.get" | "ideas.history" | "ideas.delete" | "ideas.restore"
                ),
            )?;
            match c {
                "ideas.update" => {
                    let patch = fields(v, "patch")?;
                    check_version(v, &old)?;
                    let title = if patch.get("title").is_some() {
                        bounded(req(patch, "title")?, 200)?
                    } else {
                        s(&old, "title")
                    };
                    let desc = if patch.get("description").is_some() {
                        if crate::knowledge::html::unsupported(s(&old, "description")) {
                            return Err(conflict("Unknown HTML version is read-only"));
                        }
                        bounded(opt(patch, "description")?, 100000)?
                    } else {
                        s(&old, "description")
                    };
                    if let Some(plan) = patch.get("verificationPlan") {
                        for k in ["support", "oppose", "boundary"] {
                            if !plan[k].is_string() {
                                return Err(invalid("verificationPlan"));
                            }
                        }
                    }
                    if !["title", "description", "verificationPlan"]
                        .iter()
                        .any(|&k| patch.get(k).is_some())
                    {
                        return Ok(old);
                    }
                    p.db.execute("UPDATE ideas SET title=?,description=?,verification_plan=coalesce(?,verification_plan),updated_at=? WHERE id=?",params![title,desc,patch.get("verificationPlan").map(Value::to_string),now_after(&old),key]).sql()?;
                    p.changed("idea", key, "updated")?;
                    idea(p, key, false)
                }
                "ideas.get" => {
                    old["relations"] = relations(p, key)?;
                    old["history"] = history(p, key, &json!({"limit":5}))?["items"].take();
                    old["evidence"]=one(p.db,"SELECT count(*) FILTER (WHERE confirmed AND direction='support') support,count(*) FILTER (WHERE confirmed AND direction='oppose') oppose,count(*) FILTER (WHERE NOT confirmed) drafts FROM evidence WHERE idea_id=? AND deleted_at IS NULL",[key],"counts")?;
                    Ok(old)
                }
                "ideas.history" => history(p, key, v),
                "ideas.changeStatus" => change(p, v, &old, key),
                "ideas.delete" | "ideas.restore" => {
                    let del = c == "ideas.delete";
                    let changed = old["deletedAt"].is_null() == del;
                    if changed {
                        p.db.execute(
                            "UPDATE ideas SET deleted_at=? WHERE id=?",
                            params![del.then(now), key],
                        )
                        .sql()?;
                        p.log(
                            "idea",
                            key,
                            if del {
                                "entity.deleted"
                            } else {
                                "entity.restored"
                            },
                            s(&old, "title"),
                            json!({}),
                        )?;
                    }
                    if del {
                        Ok(json!({"deleted":changed}))
                    } else {
                        idea(p, key, false)
                    }
                }
                "ideas.links.add" | "ideas.links.remove" => {
                    let target = fields(v, "target")?;
                    let ty = choice(req(target, "type")?, &["paper", "note", "experiment"])?;
                    let dst = req(target, "id")?;
                    let add = c == "ideas.links.add";
                    let triple = if ty == "experiment" {
                        [ty, dst, "validates", "idea", key]
                    } else {
                        ["idea", key, "related_to", ty, dst]
                    };
                    if add {
                        let r = p.reference(ty, dst)?;
                        if r["brokenRef"] == true {
                            return Err(missing(ty));
                        }
                        if r["deleted"] == true {
                            return Err(AppError::new(ErrorCode::EntityDeleted, "target deleted"));
                        }
                    }
                    let changed = p.edge(triple, add)?;
                    Ok(if add {
                        json!({"added":changed})
                    } else {
                        json!({"removed":changed})
                    })
                }
                _ => Err(missing(c)),
            }
        }
    }
}
fn normalize(mut v: Value) -> Value {
    let plan = parse(&v, "verificationPlan", json!({}));
    if plan == json!({}) {
        remove(&mut v, "verificationPlan")
    } else {
        v["verificationPlan"] = plan
    }
    v
}
pub(super) fn idea(p: &Project, key: &str, deleted: bool) -> Result {
    let row = one(
        p.db,
        &format!("SELECT {IDEA} FROM ideas WHERE id=?"),
        [key],
        "idea",
    )?;
    if !deleted {
        live(&row, "idea")?
    }
    Ok(normalize(row))
}
fn create(p: &Project, v: &Value, derive: bool) -> Result {
    let title = bounded(req(v, "title")?, 200)?;
    let description = bounded(opt(v, "description")?, 100_000)?;
    let key = id();
    let at = now();
    let mut summary = format!("创建 Idea：{title}");
    if derive {
        let parent = req(v, "parentIdeaId")?;
        summary = format!("由「{}」衍生", s(&idea(p, parent, false)?, "title"));
        let mut seen = HashSet::new();
        let mut current = parent.to_owned();
        loop {
            if !seen.insert(current.clone()) {
                return Err(conflict("derived_from cycle"));
            }
            let next=find(p.db,"SELECT dst_id FROM entity_relations WHERE src_type='idea' AND src_id=? AND relation='derived_from' AND dst_type='idea' LIMIT 1",[&current])?;
            let Some(next) = next else { break };
            if seen.len() >= 20 {
                return Err(AppError::new(
                    ErrorCode::LimitExceeded,
                    "derived_from chain exceeds 20",
                ));
            }
            current = s(&next, "dstId").into();
        }
    }
    p.db.execute(
        "INSERT INTO ideas(id,title,description,created_at,updated_at) VALUES(?,?,?,?,?)",
        params![key, title, description, at, at],
    )
    .sql()?;
    p.log("idea", &key, "entity.created", &summary, json!({}))?;
    if derive {
        p.edge(
            [
                "idea",
                &key,
                "derived_from",
                "idea",
                req(v, "parentIdeaId")?,
            ],
            true,
        )?;
    }
    idea(p, &key, false)
}

fn change(p: &Project, v: &Value, old: &Value, key: &str) -> Result {
    check_version(v, old)?;
    let status = choice(req(v, "status")?, STATES)?;
    if old["status"] == status {
        return Ok(old.clone());
    }
    let reason = if status == "Rejected" {
        bounded(req(v, "rejectionReason")?, 4000)?
    } else {
        s(old, "rejectionReason")
    };
    let mut data = json!({"old":{"status":old["status"]},"new":{"status":status}});
    if let Some(d) = v.get("decision") {
        if !d["evidenceIds"].is_array() {
            return Err(invalid("decision.evidenceIds"));
        }
        let mut seen = HashSet::new();
        let mut basis = vec![];
        for eid in texts(d, "evidenceIds")? {
            if !seen.insert(eid) {
                continue;
            }
            let ev = get_evidence(p, eid, false)?;
            if ev["ideaId"] != key || ev["confirmed"] != true {
                return Err(invalid(
                    "Decision evidence must be confirmed and belong to this idea",
                ));
            }
            let mut version = recorded(&ev).to_owned();
            if version.is_empty() {
                version = s(
                    &p.endpoint(s(&ev, "sourceType"), s(&ev, "sourceId"))?,
                    "version",
                )
                .into()
            }
            basis.push(json!({"id":eid,"direction":ev["direction"],"content":ev["content"],"source":{"type":ev["sourceType"],"id":ev["sourceId"]},"version":version,"provenance":ev["provenance"]}));
        }
        let mut decision = json!({"basis":basis});
        if d["includeVerificationPlan"] == true && old.get("verificationPlan").is_some() {
            decision["verificationPlan"] = old["verificationPlan"].clone()
        }
        for (source, k, name) in [
            (d, "alternatives", "alternatives"),
            (d, "reviewCondition", "reviewCondition"),
            (v, "rejectionReason", "reason"),
            (v, "note", "note"),
        ] {
            if let Some(text) = source.get(k) {
                decision[name] = text.clone()
            }
        }
        data["new"]["decision"] = decision;
    }
    p.db.execute(
        "UPDATE ideas SET status=?,rejection_reason=?,updated_at=? WHERE id=?",
        params![status, reason, now_after(old), key],
    )
    .sql()?;
    let labels = [
        "新建",
        "研究中",
        "验证中",
        "已支持",
        "部分支持",
        "不确定",
        "已否定",
        "搁置",
    ];
    let label = |st: &str| labels[STATES.iter().position(|x| *x == st).unwrap_or_default()];
    let mut summary = format!("{} → {}", label(s(old, "status")), label(status));
    if status == "Rejected" {
        summary.push_str(&format!("：{reason}"))
    }
    if !s(v, "note").trim().is_empty() {
        summary.push_str(&format!("（{}）", s(v, "note").trim()))
    }
    p.log("idea", key, "status.changed", &summary, data)?;
    idea(p, key, false)
}

fn list(p: &Project, v: &Value) -> Result {
    let statuses = texts(v, "status")?;
    for status in &statuses {
        choice(status, STATES)?;
    }
    let query = opt(v, "q")?.trim();
    // Filter HTML before counting and paging. Searching raw markup would
    // match selectors and miss words containing decoded character references.
    let deleted = flag(v, "includeDeleted")?;
    let statuses = json!(statuses).to_string();
    let mut matching = Vec::new();
    if !query.is_empty() {
        let needle = query.to_lowercase();
        let mut statement =
            p.db.prepare(
                "SELECT id,description FROM ideas WHERE (deleted_at IS NOT NULL)=?1
            AND (?2='[]' OR status IN (SELECT value FROM json_each(?2)))
            AND description GLOB '<!-- researchos:html:v*'",
            )
            .sql()?;
        let mut records = statement.query(params![deleted, statuses]).sql()?;
        while let Some(row) = records.next().sql()? {
            let body: String = row.get(1).sql()?;
            if crate::knowledge::html::text(&body)
                .to_lowercase()
                .contains(&needle)
            {
                matching.push(row.get::<_, String>(0).sql()?);
            }
        }
    }
    let matches = json!(matching).to_string();
    let args = params![deleted, statuses, query, matches];
    let cond=" FROM ideas i WHERE (deleted_at IS NOT NULL)=?1 AND (?2='[]' OR status IN (SELECT value FROM json_each(?2))) AND (?3='' OR instr(lower(title),lower(?3)) OR CASE WHEN description GLOB '<!-- researchos:html:v*' THEN i.id IN (SELECT value FROM json_each(?4)) ELSE instr(lower(description),lower(?3)) END)";
    let total = count(p.db, &format!("SELECT count(*){cond}"), args)?;
    let cur = cursor(v, "updated_desc")?.unwrap_or_default();
    let limit = limit(v);
    let mut list=rows(p.db,&format!("SELECT {IDEA},
 (SELECT count(*) FROM evidence WHERE idea_id=i.id AND confirmed=1 AND direction='support' AND deleted_at IS NULL) support_count,
 (SELECT count(*) FROM evidence WHERE idea_id=i.id AND confirmed=1 AND direction='oppose' AND deleted_at IS NULL) oppose_count,
 (SELECT count(*) FROM evidence WHERE idea_id=i.id AND confirmed=0 AND deleted_at IS NULL) draft_count,
 (SELECT count(*) FROM entity_relations WHERE src_type='idea' AND src_id=i.id AND relation='related_to' AND dst_type='paper') linked_papers,
 (SELECT count(*) FROM entity_relations WHERE src_type='idea' AND src_id=i.id AND relation='related_to' AND dst_type='note') linked_notes,
 (SELECT count(*) FROM entity_relations WHERE dst_type='idea' AND dst_id=i.id AND relation='validates' AND src_type='experiment') linked_experiments,
 (SELECT dst_id FROM entity_relations WHERE src_type='idea' AND src_id=i.id AND relation='derived_from' ORDER BY created_at,id LIMIT 1) derived_from_id,
 (SELECT j.title FROM entity_relations r JOIN ideas j ON j.id=r.dst_id WHERE r.src_type='idea' AND r.src_id=i.id AND r.relation='derived_from' ORDER BY r.created_at,r.id LIMIT 1) derived_from_title
 {cond} AND (?5='' OR (i.updated_at,i.id)<(?5,?6)) ORDER BY i.updated_at DESC,i.id DESC LIMIT ?7"),params![deleted,statuses,query,matches,s(&cur,"key"),s(&cur,"id"),limit+1])?;
    let next = if list.len() > limit {
        list.pop();
        let last = &list[limit - 1];
        encode_cursor("updated_desc", s(last, "updatedAt"), s(last, "id"))
    } else {
        Value::Null
    };
    Ok(
        json!({"items":list.into_iter().map(normalize).collect::<Vec<_>>(),"total":total,"limit":limit,"offset":0,"nextCursor":next}),
    )
}

fn relations(p: &Project, key: &str) -> Result {
    let mut out = json!({"papers":[],"notes":[],"experiments":[],"derivedFrom":[],"derived":[]});
    for edge in rows(p.db,"SELECT * FROM entity_relations WHERE (src_type='idea' AND src_id=?1) OR (dst_type='idea' AND dst_id=?1) ORDER BY created_at,id",[key])?{
 let outwards=edge["srcType"]=="idea"&&edge["srcId"]==key;
 let (ty,other)=if outwards{(s(&edge,"dstType"),s(&edge,"dstId"))}else{(s(&edge,"srcType"),s(&edge,"srcId"))};
 let field=match(outwards,s(&edge,"relation"),ty){
 (true,"related_to","paper")=>"papers",(true,"related_to","note")=>"notes",(false,"validates","experiment")=>"experiments",
 (true,"derived_from","idea")=>"derivedFrom",(false,"derived_from","idea")=>"derived",_=>continue};
 out[field].as_array_mut().unwrap().push(p.reference(ty,other)?);
 }
    Ok(out)
}
fn history(p: &Project, key: &str, v: &Value) -> Result {
    let reference = p.reference("idea", key)?;
    let kinds = texts(v, "kinds")?;
    let mut list = vec![];
    for a in rows(p.db,"SELECT id,event_type,entity_type,entity_id,payload,actor,created_at FROM activities WHERE (entity_type='idea' AND entity_id=?1) OR (entity_type='evidence' AND entity_id IN (SELECT id FROM evidence WHERE idea_id=?1))",[key])?{
 let payload=parse(&a,"payload",json!({}));
 let ev=a["entityType"]=="evidence";
 let kind=if ev{"evidence"}else{match s(&a,"eventType"){
 "entity.created"=>"created","entity.deleted"=>"deleted","entity.restored"=>"restored","status.changed"=>"status","ai.analysis_completed"=>"ai",_=>"relation"}};
 if !kinds.is_empty()&&!kinds.contains(&kind){continue}
 let target=if ev{json!({"type":"evidence","id":a["entityId"],"title":"","deleted":false,"brokenRef":false})}else{reference.clone()};
 let mut entry=json!({"at":a["createdAt"],"activityId":a["id"],"kind":kind,"eventType":a["eventType"],"summary":s(&payload,"summary"),"actor":a["actor"],"old":s(&payload["old"],"status"),"new":s(&payload["new"],"status"),"ref":target,"synthesized":false});
 let mut decision=payload["new"]["decision"].clone();
 if let Some(items)=decision["basis"].as_array_mut(){
 for b in items{
 let r=p.reference(s(&b["source"],"type"),s(&b["source"],"id"))?;
 b["sourceBroken"]=r["brokenRef"].clone();b["sourceDeleted"]=r["deleted"].clone();
 }
 entry["decision"]=decision;
 }
 list.push((s(&a,"createdAt").to_string(),s(&a,"id").to_string(),entry));
 }
    if kinds.is_empty() || kinds.contains(&"derived") {
        for child in rows(p.db,"SELECT i.id,i.title,i.created_at FROM ideas i JOIN entity_relations r ON r.src_id=i.id AND r.src_type='idea' WHERE r.dst_type='idea' AND r.dst_id=? AND r.relation='derived_from'",[key])?{
 let child_id=s(&child,"id");
 let entry=json!({"at":child["createdAt"],"activityId":null,"kind":"derived","eventType":"","summary":format!("衍生出 Idea：{}",s(&child,"title")),"actor":"user","old":"","new":"","ref":p.reference("idea",child_id)?,"synthesized":true});
 list.push((s(&child,"createdAt").to_string(),format!("derived:{child_id}"),entry))
 }
    }
    list.sort_by(|a, b| (&b.0, &b.1).cmp(&(&a.0, &a.1)));
    let total = list.len();
    if let Some(cur) = cursor(v, "history")? {
        list.retain(|(at, key, _)| (at.as_str(), key.as_str()) < (s(&cur, "key"), s(&cur, "id")))
    }
    let limit = limit(v);
    let next = if list.len() > limit {
        let last = &list[limit - 1];
        encode_cursor("history", &last.0, &last.1)
    } else {
        Value::Null
    };
    let items: Vec<Value> = list.into_iter().take(limit).map(|x| x.2).collect();
    Ok(json!({"items":items,"total":total,"nextCursor":next}))
}

pub(super) fn content_hash(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    hex_digest(
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .nfc()
            .collect::<String>()
            .as_bytes(),
    )
}
fn recorded(ev: &Value) -> &str {
    let prov = &ev["provenance"];
    prov["sourceVersion"]
        .as_str()
        .or_else(|| {
            prov["sources"]
                .as_array()?
                .iter()
                .find(|x| x["type"] == ev["sourceType"] && x["id"] == ev["sourceId"])?
                .get("version")?
                .as_str()
        })
        .unwrap_or_default()
}
fn view(p: &Project, mut ev: Value) -> Result {
    let ty = s(&ev, "sourceType");
    let key = s(&ev, "sourceId");
    let target = p.endpoint(ty, key)?;
    let mut source = json!({"type":ty,"id":key});
    let prov = parse(&ev, "provenance", Value::Null);
    if let Some(locator) = prov.get("locator") {
        source["locator"] = locator.clone()
    }
    ev["source"] = source;
    ev["sourceTitle"] = target["title"].clone();
    ev["sourceDeleted"] = target["deleted"].clone();
    ev["sourceBroken"] = target["brokenRef"].clone();
    ev["confirmed"] = json!(ev["confirmed"] == 1);
    ev["aiGenerated"] = json!(ev["aiGenerated"] == 1);
    ev["provenance"] = if prov == json!({}) { Value::Null } else { prov };
    let mut changed = target["deleted"] == false
        && target["brokenRef"] == false
        && !recorded(&ev).is_empty()
        && target["version"] != recorded(&ev);
    if let Some(versions) = ev["provenance"]["comparison"]["versions"].as_object() {
        for (run, version) in versions {
            let live_run=find(p.db,"SELECT updated_at FROM runs WHERE id=? AND deleted_at IS NULL AND status='finished'",[run])?;
            changed |= live_run.as_ref().and_then(|r| r.get("updatedAt")) != Some(version)
        }
    }
    ev["sourceChanged"] = json!(changed);
    Ok(ev)
}
pub(super) fn get_evidence(p: &Project, key: &str, deleted: bool) -> Result {
    let ev = one(p.db, "SELECT * FROM evidence WHERE id=?", [key], "evidence")?;
    if !deleted {
        live(&ev, "evidence")?
    }
    view(p, ev)
}
fn evidence(p: &Project, c: &str, v: &Value) -> Result {
    if c == "ideas.evidence.confirm" && v.get("evidenceIds").is_some() {
        if !matches!(p.ctx.mcp_principal(), Some((_, "evidence_confirm", false))) {
            return Err(AppError::new(
                ErrorCode::Forbidden,
                "批量确认需要经审批的 MCP 请求",
            ));
        }
        let parent = req(v, "ideaId")?;
        let batch = texts(v, "evidenceIds")?;
        if batch.is_empty() || v.get("evidenceId").is_some() {
            return Err(invalid("evidenceIds"));
        }
        let mut seen = HashSet::new();
        for &key in &batch {
            p.ctx.check_cancelled()?;
            if !seen.insert(key) || get_evidence(p, key, false)?["ideaId"] != parent {
                return Err(invalid("evidenceIds"));
            }
            let mut item = json!({"evidenceId":key});
            if let Some(direction) = v.get("direction") {
                item["direction"] = direction.clone()
            }
            evidence(p, c, &item)?;
        }
        return Ok(json!({"confirmed":batch.len(),"evidenceIds":batch}));
    }
    if c == "ideas.evidence.list" {
        let parent = opt(v, "ideaId")?;
        if !parent.is_empty() {
            idea(p, parent, true)?;
        }
        let dir = opt(v, "direction")?;
        if !dir.is_empty() {
            choice(dir, DIRECTIONS)?;
        }
        let confirmed = v
            .get("confirmed")
            .map(|_| flag(v, "confirmed"))
            .transpose()?;
        let del = flag(v, "includeDeleted")?;
        let cond=" FROM evidence WHERE (deleted_at IS NOT NULL)=?1 AND ((?2='' AND idea_id IN (SELECT id FROM ideas WHERE deleted_at IS NULL)) OR idea_id=?2) AND (?3='' OR direction=?3) AND (?4 IS NULL OR confirmed=?4)";
        let total = count(
            p.db,
            &format!("SELECT count(*){cond}"),
            params![del, parent, dir, confirmed],
        )?;
        let cur = cursor(v, "evidence")?.unwrap_or_default();
        let limit = limit(v);
        let mut list=rows(p.db,&format!("SELECT *{cond} AND (?5='' OR (created_at,id)<(?5,?6)) ORDER BY created_at DESC,id DESC LIMIT ?7"),params![del,parent,dir,confirmed,s(&cur,"key"),s(&cur,"id"),limit+1])?;
        let next = if list.len() > limit {
            list.pop();
            let last = &list[limit - 1];
            encode_cursor("evidence", s(last, "createdAt"), s(last, "id"))
        } else {
            Value::Null
        };
        let items = list
            .into_iter()
            .map(|ev| view(p, ev))
            .collect::<Result<Vec<_>>>()?;
        return Ok(json!({"items":items,"total":total,"limit":limit,"offset":0,"nextCursor":next}));
    }
    if c == "ideas.evidence.create" {
        let parent = req(v, "ideaId")?;
        idea(p, parent, false)?;
        let direction = choice(req(v, "direction")?, DIRECTIONS)?;
        let content = bounded(req(v, "content")?, 8000)?;
        let src = fields(v, "source")?;
        let ty = choice(req(src, "type")?, &["paper", "note", "experiment", "run"])?;
        let dst = req(src, "id")?;
        let r = p.endpoint(ty, dst)?;
        if r["deleted"] == true || r["brokenRef"] == true {
            return Err(invalid("source unavailable").detail("reason", "evidence.invalid_source"));
        }
        let pending = flag(v, "pending")?;
        let mut prov = json!({"v":1,"sourceVersion":r["version"],"pending":pending});
        if let Some(loc) = src.get("locator") {
            prov["locator"] = loc.clone()
        }
        if v.get("condition").is_some() {
            prov["condition"] = json!(opt(v, "condition")?.trim())
        }
        if let Some(sel) = v.get("result") {
            if ty != "run" || sel["sourceVersion"] != r["version"] {
                return Err(invalid("run changed"));
            }
            let sid = req(sel, "snapshotId")?;
            let snap=find(p.db,"SELECT s.metrics,s.created_at FROM snapshots s LEFT JOIN ai_outputs a ON a.id=s.ai_output_id WHERE s.target_type='run' AND s.target_id=? AND s.id=? AND (s.ai_output_id IS NULL OR a.status='confirmed')",[dst,sid])?.ok_or_else(||invalid("result snapshot unavailable"))?;
            let mut result = json!({"snapshotId":sid,"createdAt":snap["createdAt"]});
            if !s(sel, "metricKey").is_empty() {
                let metrics = parse(&snap, "metrics", Value::Null);
                let matches = |m: &Value| {
                    m["key"] == sel["metricKey"]
                        && m["value"].as_f64().is_some()
                        && m["value"].as_f64() == sel["value"].as_f64()
                        && s(m, "unit") == s(sel, "unit")
                };
                let items = metrics["metrics"]
                    .as_array()
                    .ok_or_else(|| invalid("metrics unavailable"))?;
                let metric = match sel.get("metricIndex") {
                    None => items.iter().find(|m| matches(m)),
                    Some(i) => i
                        .as_u64()
                        .and_then(|n| items.get(n as usize))
                        .filter(|m| matches(m)),
                }
                .ok_or_else(|| invalid("metric unavailable"))?;
                result["metric"] = metric.clone();
            }
            prov["result"] = result;
        }
        if let Some(comparison) = v.get("comparison") {
            let other = req(comparison, "runId")?;
            req(comparison, "basis")?;
            if ty != "run" || other == dst {
                return Err(invalid("two distinct runs are required"));
            }
            let runs=rows(p.db,"SELECT id,experiment_id,updated_at FROM runs WHERE id IN (?,?) AND deleted_at IS NULL AND status='finished'",[dst,other])?;
            if runs.len() != 2 || runs[0]["experimentId"] != runs[1]["experimentId"] {
                return Err(invalid(
                    "two finished runs in the same experiment are required",
                ));
            }
            let mut versions = json!({});
            for run in runs {
                versions[s(&run, "id")] = run["updatedAt"].clone()
            }
            prov["comparison"] = comparison.clone();
            prov["comparison"]["versions"] = versions;
        }
        let key = id();
        let at = now();
        p.db.execute("INSERT INTO evidence(id,idea_id,direction,content,source_type,source_id,confirmed,provenance,content_hash,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",params![key,parent,direction,content,ty,dst,!pending,prov.to_string(),content_hash(content),at,at]).sql()?;
        p.log(
            "evidence",
            &key,
            "entity.created",
            &format!(
                "添加{}（来源：{}）",
                if pending {
                    "待判断材料"
                } else if direction == "support" {
                    "支持证据"
                } else {
                    "反对证据"
                },
                s(&r, "title")
            ),
            json!({}),
        )?;
        return get_evidence(p, &key, false);
    }
    let key = req(v, "evidenceId")?;
    let old = get_evidence(p, key, c == "ideas.evidence.delete")?;
    if c == "ideas.evidence.get" {
        return Ok(old);
    }
    let parent = s(&old, "ideaId");
    idea(p, parent, false)?;
    match c {
        "ideas.evidence.delete" | "ideas.evidence.discard" => {
            let discard = c == "ideas.evidence.discard";
            if discard && (req(v, "ideaId")? != parent || old["confirmed"] == true) {
                return Err(invalid("cannot discard this evidence"));
            }
            let deleted =
                p.db.execute(
                    "UPDATE evidence SET deleted_at=? WHERE id=? AND deleted_at IS NULL",
                    params![now(), key],
                )
                .sql()?
                    > 0;
            if deleted {
                p.log(
                    "evidence",
                    key,
                    "entity.deleted",
                    if discard {
                        "丢弃证据草稿"
                    } else {
                        "删除证据"
                    },
                    json!({}),
                )?;
            }
            return Ok(if discard {
                json!({"discarded":deleted})
            } else {
                json!({"deleted":deleted})
            });
        }
        "ideas.evidence.update" => {
            check_version(v, &old)?;
            let patch = fields(v, "patch")?;
            let dir = if patch.get("direction").is_some() {
                if old["confirmed"] == true {
                    return Err(conflict("direction of confirmed evidence cannot change")
                        .detail("reason", "evidence.direction_locked"));
                }
                choice(req(patch, "direction")?, DIRECTIONS)?
            } else {
                s(&old, "direction")
            };
            let content = if patch.get("content").is_some() {
                bounded(req(patch, "content")?, 8000)?
            } else {
                s(&old, "content")
            };
            if patch.get("direction").is_none() && patch.get("content").is_none() {
                return Ok(old);
            }
            p.db.execute(
                "UPDATE evidence SET direction=?,content=?,content_hash=?,updated_at=? WHERE id=?",
                params![dir, content, content_hash(content), now_after(&old), key],
            )
            .sql()?;
            p.changed("evidence", key, "updated")?;
        }
        "ideas.evidence.confirm" => {
            if old["aiGenerated"] != true
                && (old["provenance"]["pending"] != true || v.get("direction").is_none())
            {
                return Err(invalid("expected a draft"));
            }
            if old["confirmed"] == true {
                return Ok(old);
            }
            if old["sourceDeleted"] == true || old["sourceBroken"] == true {
                return Err(invalid("source unavailable"));
            }
            let dir = if v.get("direction").is_some() {
                choice(req(v, "direction")?, DIRECTIONS)?
            } else {
                s(&old, "direction")
            };
            p.db.execute(
                "UPDATE evidence SET direction=?,confirmed=1,updated_at=? WHERE id=?",
                params![dir, now_after(&old), key],
            )
            .sql()?;
            p.log(
                "evidence",
                key,
                "status.changed",
                "确认证据",
                json!({"old":{"status":"draft"},"new":{"status":"confirmed"}}),
            )?;
        }
        _ => return Err(missing(c)),
    }
    get_evidence(p, key, false)
}
