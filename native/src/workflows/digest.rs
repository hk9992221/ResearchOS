//! Calendar boundaries, activity projection, and deterministic references.
use super::*;
use chrono::{Datelike, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use std::collections::BTreeMap;
pub(super) const SECTIONS: [(&str, &str); 7] = [
    ("work", "本周工作内容"),
    ("literature", "文献调研进展"),
    ("theory", "理论研究进展"),
    ("experiment", "实验工作与结果"),
    ("idea", "Idea 进展"),
    ("problem", "遇到的问题"),
    ("next_week", "下周计划"),
];
pub(super) fn template() -> Value {
    let sections: Vec<_> = SECTIONS
        .iter()
        .enumerate()
        .map(|(i, (key, title))| json!({"key":key,"title":title,"num":i+1}))
        .collect();
    json!({"id":"default-7","version":1,"sections":sections})
}
pub(super) fn setting(db: &Connection, key: &str) -> Result<String> {
    let value = db
        .query_row("SELECT value FROM settings WHERE key=?", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .sql()?
        .unwrap_or_default();
    Ok(serde_json::from_str::<String>(&value).unwrap_or(value))
}
pub(super) fn zone(p: &Project) -> Result<Tz> {
    Ok(setting(p.global, "weekly.timezone")?
        .parse::<Tz>()
        .ok()
        .or_else(|| iana_time_zone::get_timezone().ok()?.parse().ok())
        .unwrap_or(chrono_tz::UTC))
}
pub(super) fn week(d: NaiveDate) -> String {
    d.format("%G-W%V").to_string()
}
pub(super) fn period(p: &Project, v: &Value, default: bool) -> Result<(NaiveDate, NaiveDate)> {
    let (start, end) = if let Some(d) = v.get("period") {
        (
            kanban::date(req(d, "start")?)?,
            kanban::date(req(d, "end")?)?,
        )
    } else if v.get("periodStart").is_some() {
        (
            kanban::date(req(v, "periodStart")?)?,
            kanban::date(req(v, "periodEnd")?)?,
        )
    } else if default {
        let zone = zone(p)?;
        let day = setting(p.global, "weekly.week_start_day")?
            .parse::<i64>()
            .ok()
            .filter(|d| (0..=6).contains(d))
            .unwrap_or(1);
        let now = Utc::now().with_timezone(&zone).date_naive();
        let off = (now.weekday().num_days_from_sunday() as i64 - day).rem_euclid(7);
        let previous =
            setting(p.global, "weekly.default_period")? == "previous" && v["forceCurrent"] != true;
        let start = now - Duration::days(off + if previous { 7 } else { 0 });
        (start, start + Duration::days(6))
    } else {
        return Err(invalid("period is required"));
    };
    if end < start || (end - start).num_days() >= 366 {
        return Err(invalid("invalid period").detail("reason", "report.invalid_period"));
    }
    Ok((start, end))
}
pub(super) fn periods(p: &Project, v: &Value) -> Result {
    let zone = zone(p)?.name();
    let (start, end) = period(p, &json!({"forceCurrent":true}), true)?;
    let mut map = BTreeMap::new();
    for shift in [0, 7] {
        let a = (start - Duration::days(shift)).to_string();
        let b = (end - Duration::days(shift)).to_string();
        map.insert(
            (a.clone(), b.clone()),
            json!({"timeZone":zone,"periodStart":a,"periodEnd":b,"reportId":null,"status":null}),
        );
    }
    for mut r in rows(
        p.db,
        "SELECT id report_id,period_start,period_end,status FROM weekly_reports
         WHERE deleted_at IS NULL ORDER BY created_at,id",
        [],
    )? {
        r["timeZone"] = json!(zone);
        let key = (s(&r, "periodStart").to_owned(), s(&r, "periodEnd").to_owned());
        map.insert(key, r);
    }
    Ok(json!(map
        .into_values()
        .rev()
        .take(v["limit"].as_u64().unwrap_or(52).clamp(1, 52) as usize)
        .collect::<Vec<_>>()))
}
fn day_start(zone: Tz, d: NaiveDate) -> Result<String> {
    let midnight = d.and_hms_opt(0, 0, 0).ok_or_else(|| invalid("date"))?;
    for minutes in 0..=1440 {
        if let Some(t) = zone
            .from_local_datetime(&(midnight + Duration::minutes(minutes)))
            .earliest()
        {
            return Ok(format_timestamp(t.timestamp_millis()));
        }
    }
    Err(invalid("invalid local midnight"))
}
fn status(x: &Value) -> String {
    for k in ["status", "column_name", "column", "weekPlan"] {
        if let Some(value) = x[k].as_str() {
            return value.into();
        }
    }
    if x["blocked"] == true {
        "受阻".into()
    } else if x["blocked"] == false {
        "未受阻".into()
    } else {
        String::new()
    }
}
fn block(key: &str, title: &str, col: &str, info: &Value, state: &str) -> Value {
    json!({"type":"task","id":key,"title":title,"columnName":col,"isDone":false,"reason":s(info,"reason"),"nextStep":s(info,"nextStep"),"reviewDate":info["reviewDate"],"state":state})
}
pub(super) fn collect(p: &Project, v: &Value) -> Result {
    let (start, end) = period(p, v, true)?;
    let next = end + Duration::days(1);
    let zone = zone(p)?;
    let lo = day_start(zone, start)?;
    let hi = day_start(zone, next)?;
    let max = v["maxEvents"]
        .as_u64()
        .or_else(|| {
            setting(p.global, "weekly.max_digest_events")
                .ok()?
                .parse::<u64>()
                .ok()
        })
        .filter(|n| *n > 0)
        .unwrap_or(2000)
        .min(100000);
    let mut by_type = json!({});
    let mut event_count = 0;
    for r in rows(p.db,"SELECT event_type,count(*) n FROM activities WHERE created_at>=? AND created_at<? GROUP BY event_type",[&lo,&hi])?{
 event_count+=r["n"].as_u64().unwrap_or_default();by_type[s(&r,"eventType")]=r["n"].clone()
 }
    let events=rows(p.db,"SELECT * FROM (SELECT * FROM activities WHERE created_at>=? AND created_at<? ORDER BY created_at DESC,id DESC LIMIT ?) ORDER BY created_at,id",params![lo,hi,max])?;
    let mut buckets: Vec<Vec<Value>> = vec![vec![]; 7];
    let mut warnings = vec![];
    let mut history = BTreeMap::new();
    let mut event_ids = vec![];
    for a in &events {
        p.ctx.check_cancelled()?;
        let ty = s(a, "entityType");
        let key = s(a, "entityId");
        let event = s(a, "eventType");
        let payload = parse(a, "payload", Value::Null);
        let state = &payload["new"];
        let mut summary = s(&payload, "summary").to_owned();
        let mut detail = String::new();
        let mut broken = false;
        let mut section = match ty {
            "paper" => 1,
            "db_record" | "note" => 2,
            "experiment" | "run" | "snapshot" => 3,
            "idea" | "evidence" => 4,
            _ => 0,
        };
        if ty == "note" {
            if let Some(note) = find(p.db, "SELECT kind,title FROM notes WHERE id=?", [key])? {
                if matches!(s(&note, "kind"), "paper_note" | "overview") {
                    section = 1
                }
                detail = s(&note, "title").to_string();
            } else {
                broken = true
            }
        } else if ty == "evidence" {
            if let Some(ev) = find(p.db, "SELECT content FROM evidence WHERE id=?", [key])? {
                detail = s(&ev, "content").chars().take(500).collect()
            } else {
                broken = true
            }
        } else if ty == "snapshot" {
            broken = count(p.db, "SELECT count(*) FROM snapshots WHERE id=?", [key])? == 0;
        } else if matches!(
            ty,
            "idea" | "task" | "experiment" | "run" | "db_record" | "weekly_report" | "paper"
        ) {
            let r = p.reference(ty, key)?;
            detail = s(&r, "title").to_string();
            broken = r["brokenRef"] == true
        }
        if event.starts_with("relation.") {
            let relation = if state.is_object() {
                state
            } else {
                &payload["old"]
            };
            section = match (s(relation, "relation"), s(relation, "dst_type")) {
                ("validates", _) => 3,
                ("derived_from", _) => 4,
                (_, "paper") => 1,
                _ => section,
            };
        }
        if ty == "task" && state["blocked"] == true {
            section = 5;
            history.insert(
                key.to_owned(),
                block(
                    key,
                    state["title"].as_str().unwrap_or(&detail),
                    s(state, "column"),
                    &state["blockedInfo"],
                    "period",
                ),
            );
        }
        if summary.is_empty() {
            summary = if detail.is_empty() {
                event.into()
            } else {
                detail.clone()
            }
        }
        if broken && warnings.len() < 100 {
            warnings.push(format!("引用缺失 {ty} {key}"))
        }
        let unconfirmed=event=="ai.analysis_completed"&&count(p.db,"SELECT count(*) FROM ai_outputs WHERE entity_type=? AND entity_id=? AND status='draft'",[ty,key])?>0;
        let current = json!({"type":ty,"id":key,"kind":event,"summary":summary,"detail":detail,"old":status(&payload["old"]),"new":status(state),"state":if broken{"broken"}else if event=="entity.deleted"{"deleted"}else{"active"},"actor":a["actor"],"firstAt":a["createdAt"],"lastAt":a["createdAt"],"unconfirmedSource":unconfirmed,"broken":broken});
        event_ids.push(a["id"].clone());
        if let Some(prev) = buckets[section].iter_mut().rev().find(|i| {
            i["type"] == ty
                && i["id"] == key
                && i["kind"] == event
                && i["actor"] == a["actor"]
                && matches!(event, "status.changed" | "note.updated")
        }) {
            for k in [
                "lastAt",
                "summary",
                "detail",
                "new",
                "state",
                "unconfirmedSource",
            ] {
                prev[k] = current[k].clone()
            }
        } else {
            buckets[section].push(current)
        }
    }
    let mut blocked: Vec<_> = history.into_values().collect();
    let mut planned = vec![];
    let next_week = week(next);
    let this_week = week(start);
    for t in rows(p.db,"SELECT t.id,t.title,t.\"column\" column_name,t.week_plan,t.deadline,t.updated_at,t.blocked,t.blocked_info FROM tasks t LEFT JOIN task_columns c ON c.name=t.\"column\" WHERE coalesce(c.is_done,0)=0 AND t.deleted_at IS NULL AND t.archived_at IS NULL AND t.completed_at IS NULL ORDER BY t.id",[])?{
 let info=parse(&t,"blockedInfo",json!({}));
 if t["blocked"]==1{blocked.push(block(s(&t,"id"),s(&t,"title"),s(&t,"columnName"),&info,"current"))}
 let due=s(&t,"deadline");
 let origin=if t["weekPlan"]==next_week{"week_plan"}else if t["weekPlan"].is_null()&&!due.is_empty()&&due>=next.to_string().as_str()&&due<(next+(next-start)).to_string().as_str(){"deadline"}else if t["weekPlan"]==this_week{"carry_over"}else{continue};
 planned.push(json!({"type":"task","id":t["id"],"title":t["title"],"columnName":t["columnName"],"isDone":false,"deadline":t["deadline"],"weekPlan":t["weekPlan"],"origin":origin,"updatedAt":t["updatedAt"],"blocked":t["blocked"]==1,"blockedReason":s(&info,"reason")}));
 }
    let mut counts = json!({});
    let mut sections = vec![];
    for (i, (key, title)) in SECTIONS.iter().enumerate() {
        counts[*key] = json!(buckets[i].len());
        sections.push(json!({"key":key,"title":title,"items":buckets[i]}))
    }
    let mut out = json!({"periodStart":start.to_string(),"periodEnd":end.to_string(),"timeZone":zone.name(),"eventCount":event_count,"countsByType":by_type,"countsBySection":counts,"truncated":event_count>max,"warnings":warnings,"sections":sections,"planned":planned,"blocked":blocked});
    out["digestHash"] = json!(hex_digest(json!([out, event_ids]).to_string().as_bytes()));
    out["collectedAt"] = json!(now());
    Ok(out)
}
pub(super) fn coverage(d: &Value) -> Value {
    json!({"period_start":d["periodStart"],"period_end":d["periodEnd"],"timezone":d["timeZone"],"event_count":d["eventCount"],"counts_by_type":d["countsByType"],"counts_by_section":d["countsBySection"],"truncated":d["truncated"],"digest_hash":d["digestHash"],"computed_at":d["collectedAt"]})
}
pub(super) fn facts(d: &Value, i: usize) -> Vec<&Value> {
    let extra = match i {
        5 => "blocked",
        6 => "planned",
        _ => "",
    };
    d["sections"][i]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(d[extra].as_array().into_iter().flatten())
        .collect()
}
pub(super) fn skeleton(name: &str, start: &str, end: &str, d: &Value) -> String {
    let zone = s(d, "timeZone").parse::<Tz>().unwrap_or(chrono_tz::UTC);
    let mut out = format!("# Weekly Research Report — {name}（{start} – {end}）\n");
    for (i, (_, title)) in SECTIONS.iter().enumerate() {
        out.push_str(&format!("\n## {}. {title}\n", i + 1));
        let items = facts(d, i);
        if items.is_empty() {
            out.push_str("- 本周期无记录\n")
        }
        for item in items {
            let mut summary = if let Some(origin) = item["origin"].as_str() {
                let label = match origin {
                    "week_plan" => "周计划",
                    "deadline" => "截止日",
                    "carry_over" => "本周计划顺延",
                    _ => origin,
                };
                format!("{}（来源：{label}）", s(item, "title"))
            } else if item.get("reason").is_some() {
                format!(
                    "{}受阻：{}（列：{}；原因：{}；下一步：{}）",
                    if item["state"] == "period" {
                        "本周"
                    } else {
                        "当前"
                    },
                    s(item, "title"),
                    s(item, "columnName"),
                    s(item, "reason"),
                    s(item, "nextStep")
                )
            } else {
                let at = chrono::DateTime::parse_from_rfc3339(s(item, "firstAt"))
                    .ok()
                    .map(|x| x.with_timezone(&zone).format("%m-%d %H:%M").to_string())
                    .unwrap_or_default();
                let detail = if s(item, "detail").is_empty() || item["detail"] == item["summary"] {
                    String::new()
                } else {
                    format!("；{}", s(item, "detail"))
                };
                format!("{}（{at}{detail}）", s(item, "summary"))
            };
            if item["unconfirmedSource"] == true {
                summary.push_str("（待确认）")
            }
            out.push_str(&format!(
                "- {}[[ref:{}:{}]]\n",
                summary.replace(['\r', '\n'], " "),
                s(item, "type"),
                s(item, "id")
            ));
        }
    }
    out
}
pub(super) fn heading(line: &str) -> Option<usize> {
    let text = line
        .trim()
        .strip_prefix("##")?
        .trim()
        .trim_start_matches(|ch: char| ch.is_ascii_digit())
        .trim()
        .trim_start_matches(['.', '、', ',', '，', ':', '：', ')', '）', ']', '】'])
        .trim();
    SECTIONS.iter().position(|(_, title)| text == *title)
}
pub(super) fn section_region(body: &str, index: usize) -> Result<(usize, usize)> {
    let mut start = None;
    let mut pos = 0;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("##") && !trimmed.starts_with("###") {
            if let Some(start) = start {
                return Ok((start, pos));
            }
            if heading(trimmed) == Some(index) {
                start = Some(pos + line.len())
            }
        }
        pos += line.len()
    }
    start
        .map(|x| (x, pos))
        .ok_or_else(|| invalid("找不到指定章节"))
}
fn normalized(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .collect::<String>()
        .replace('（', "(")
        .replace('）', ")")
        .replace('，', ",")
        .replace('。', ".")
        .replace('：', ":")
}
fn violation(rule: &str, section: &str, ty: &str, key: &str, text: &str, message: &str) -> Value {
    let fingerprint = hex_digest(format!("{rule}|{section}|{key}|{text}").as_bytes());
    let mut out = json!({"rule":rule,"severity":if matches!(rule,"V4"|"V6"){"warning"}else{"error"},"section":section,"fingerprint":format!("sha256:{fingerprint}"),"message":message});
    if !key.is_empty() {
        out["ref"] = json!({"type":ty,"id":key})
    }
    out
}
pub(super) fn validate(body: &str, d: &Value, meta: &Value) -> Vec<Value> {
    let refs = regex::Regex::new(r"\[\[ref:([a-z_]+):([0-9a-f-]{36})\]\]").unwrap();
    let numbers = regex::Regex::new(r"[0-9]+(?:\.[0-9]+)?%?").unwrap();
    let number = |t: &str| {
        t.trim_end_matches('%')
            .parse::<f64>()
            .map(|x| x.to_string())
            .unwrap_or_else(|_| t.to_owned())
    };
    let mut known = HashSet::new();
    let mut drafts = HashSet::new();
    let mut allowed = HashSet::new();
    let zone = s(d, "timeZone").parse::<Tz>().unwrap_or(chrono_tz::UTC);
    let timestamp = regex::Regex::new(r"\d{2}-\d{2} \d{2}:\d{2}").unwrap();
    let mut recorded_times = HashSet::new();
    let mut source = format!("{} {}", s(d, "periodStart"), s(d, "periodEnd"));
    for i in 0..7 {
        for fact in facts(d, i) {
            if let Ok(at) = chrono::DateTime::parse_from_rfc3339(s(fact, "firstAt")) {
                recorded_times.insert(at.with_timezone(&zone).format("%m-%d %H:%M").to_string());
            }
            let reference = (s(fact, "type"), s(fact, "id"));
            known.insert(reference);
            if fact["unconfirmedSource"] == true {
                drafts.insert(reference);
            }
            for k in [
                "title",
                "summary",
                "detail",
                "old",
                "new",
                "columnName",
                "deadline",
                "weekPlan",
            ] {
                source.push(' ');
                source.push_str(s(fact, k));
            }
        }
    }
    for n in numbers.find_iter(&source) {
        allowed.insert(number(n.as_str()));
    }
    let planned: Vec<_> = d["planned"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| (s(t, "id"), normalized(s(t, "title"))))
        .collect();
    let mut issues = vec![];
    let mut present = HashSet::new();
    let mut current = None;
    let mut last = 0;
    for line in body.lines().map(str::trim) {
        if line.starts_with("##") && !line.starts_with("###") {
            current = heading(line);
            if let Some(i) = current {
                if present.insert(i) && i < last {
                    issues.push(violation(
                        "V6",
                        SECTIONS[i].0,
                        "",
                        "",
                        "order",
                        "章节顺序与默认七节结构不一致",
                    ))
                }
                last = i;
            } else {
                issues.push(violation(
                    "V6",
                    "",
                    "",
                    "",
                    line.trim_start_matches('#').trim(),
                    "未识别的章节标题",
                ))
            }
            continue;
        }
        let Some(i) = current else { continue };
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let section = SECTIONS[i].0;
        let norm = normalized(line);
        let cited = refs
            .captures_iter(line)
            .map(|c| (c.get(1).unwrap().as_str(), c.get(2).unwrap().as_str()))
            .collect::<Vec<_>>();
        for &(ty, key) in &cited {
            if !known.contains(&(ty, key)) {
                issues.push(violation(
                    "V4",
                    section,
                    ty,
                    key,
                    ty,
                    "引用不在本周期活动汇总中，可能已失效",
                ))
            }
        }
        if i != 6 {
            for (key, title) in &planned {
                if title.chars().count() >= 4 && norm.contains(title) {
                    issues.push(violation(
                        "V1",
                        section,
                        "task",
                        key,
                        title,
                        "计划任务出现在已开展的工作中",
                    ))
                }
            }
        } else if !line.contains("本周期无记录")
            && !planned.iter().any(|(key, title)| {
                cited.contains(&("task", *key))
                    || (cited.is_empty() && title.chars().count() >= 4 && norm.contains(title))
            })
        {
            let first = cited.iter().find(|x| x.0 == "task").map_or("", |x| x.1);
            issues.push(violation(
                "V5",
                section,
                "task",
                first,
                &norm,
                "下周计划条目缺少候选任务引用",
            ))
        }
        if (1..=4).contains(&i)
            && line.starts_with('-')
            && !line.contains("待确认")
            && (cited.iter().any(|r| drafts.contains(r))
                || (cited.is_empty()
                    && [
                        "表明", "证明", "发现", "显示", "提升", "改进", "显著", "成功", "有效",
                        "证实",
                    ]
                    .iter()
                    .any(|x| line.contains(x))))
        {
            issues.push(violation(
                "V3",
                section,
                "",
                "",
                &norm,
                "成果性表述缺少已确认来源",
            ))
        }
        let clean = refs.replace_all(line, "");
        let clean = timestamp.replace_all(&clean, |parts: &regex::Captures<'_>| {
            if recorded_times.contains(&parts[0]) {
                String::new()
            } else {
                parts[0].to_owned()
            }
        });
        for n in numbers.find_iter(&clean) {
            let text = n.as_str();
            let value = number(text);
            if allowed.contains(&value) || matches!(text.parse::<u32>(), Ok(1..=7 | 1900..=2100)) {
                continue;
            }
            issues.push(violation(
                "V2",
                section,
                "",
                "",
                text,
                &format!("数值「{text}」在活动汇总中无来源"),
            ));
        }
    }
    for (i, (key, title)) in SECTIONS.iter().enumerate() {
        if !present.contains(&i) {
            issues.push(violation(
                "V6",
                key,
                "",
                "",
                "missing",
                &format!("缺少章节「{title}」"),
            ))
        }
    }
    let mut seen = HashSet::new();
    issues.retain(|x| seen.insert(s(x, "fingerprint").to_owned()));
    for issue in &mut issues {
        if let Some(prior) = meta["checks"]["violations"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|x| x["fingerprint"] == issue["fingerprint"] && x["ack"].is_object())
        {
            issue["ack"] = prior["ack"].clone()
        }
    }
    if issues.len() > 200 {
        issues.sort_by_key(|i| i["severity"] != "error")
    }
    issues
}
