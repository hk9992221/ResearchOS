//! Deterministic evidence and reproducibility checks, shared with task previews.
use super::{
    domain::{sql_error, Args, Domain},
    support::*,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

fn comparison(c: &Connection, id: &str) -> Result<Option<bool>> {
    let rows=query(c,"SELECT r.params,coalesce(s.metrics,'{}') metrics FROM runs r LEFT JOIN snapshots s ON s.id=(
      SELECT ss.id FROM snapshots ss LEFT JOIN ai_outputs o ON o.id=ss.ai_output_id
      WHERE ss.target_type='run' AND ss.target_id=r.id AND (coalesce(ss.ai_output_id,'')='' OR o.status='confirmed')
      AND (ss.ai_analysis IS NULL OR CASE WHEN json_valid(ss.ai_analysis) THEN coalesce(json_extract(ss.ai_analysis,'$.kind'),'results')='results' ELSE 0 END)
      ORDER BY ss.created_at DESC,ss.id DESC LIMIT 1)
      WHERE r.experiment_id=? AND r.status='finished' AND r.deleted_at IS NULL ORDER BY r.id",[id])?;
    if rows.len() < 2 {
        return Ok(None);
    }
    let mut seen = HashSet::new();
    for row in rows {
        let params = parsed(text(&row, "params"));
        let mut conditions = json!({});
        for k in ["dataset", "dataset_version", "split", "protocol", "task"] {
            let v = params[k].get("value").unwrap_or(&params[k]);
            conditions[k] = json!(match v {
                Value::Null => String::new(),
                Value::String(s) => s.clone(),
                _ => v.to_string(),
            });
        }
        let mut keys = HashMap::new();
        for m in array(&parsed(text(&row, "metrics"))["metrics"]) {
            if text(m, "key").trim().is_empty()
                || !m["value"].is_number()
                || text(m, "unit").trim().is_empty()
            {
                continue;
            }
            let context = m
                .get("context")
                .cloned()
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({}));
            if ["dataset", "split"].iter().any(|&k| {
                context[k]
                    .as_str()
                    .unwrap_or_else(|| text(&conditions, k))
                    .trim()
                    .is_empty()
            }) {
                continue;
            }
            let key = json!([m["key"], m["unit"], context, conditions]).to_string();
            *keys.entry(key).or_insert(0) += 1;
        }
        for (key, count) in keys {
            if count == 1 && !seen.insert(key) {
                return Ok(Some(true));
            }
        }
    }
    Ok(Some(false))
}

fn check(c: &Connection, idea: &Value) -> Result<Value> {
    let id = text(idea, "id");
    let title = text(idea, "title");
    let status = text(idea, "status");
    let evidence=query(c,"SELECT direction,content FROM evidence WHERE idea_id=? AND confirmed=1 AND deleted_at IS NULL",[id])?;
    let experiments=query(c,"SELECT e.id,e.title FROM experiments e JOIN entity_relations r ON r.src_type='experiment' AND r.src_id=e.id
        WHERE r.relation='validates' AND r.dst_type='idea' AND r.dst_id=? AND e.deleted_at IS NULL ORDER BY e.created_at,e.id",[id])?;
    let supported = status != "Validating";
    let mut count =
        1 + usize::from(supported) + 2 * experiments.len() + usize::from(status == "Supported");
    let mut items = vec![];
    let mut add = |rule: &str,
                   exp: Option<&Value>,
                   summary: &str,
                   suggestion: String,
                   priority: &str| {
        let target = if let Some(v) = exp {
            json!({"type":"experiment","id":v["id"]})
        } else {
            json!({"type":"idea","id":id})
        };
        items.push(json!({"rule":rule,"ideaId":id,"ideaTitle":title,"experimentId":exp.map(|v|&v["id"]),"experimentTitle":exp.map(|v|text(v,"title")).unwrap_or_default(),
            "summary":summary,"suggestion":suggestion,"priority":priority,"targetEntity":target}));
    };
    if supported && !evidence.iter().any(|r| r["direction"] == "support") {
        add(
            "R-01",
            None,
            "缺少已确认的支撑证据",
            format!("为「{title}」补充并确认支撑证据"),
            "high",
        )
    }
    if experiments.is_empty() {
        add(
            "R-02",
            None,
            "未通过 validates 关联任何验证实验",
            format!("为「{title}」设计并关联验证实验"),
            "high",
        )
    }
    for exp in &experiments {
        let eid = text(exp, "id");
        let label = text(exp, "title");
        let snapshot=c.query_row("SELECT coalesce(s.git_info,'{}') FROM snapshots s JOIN ai_outputs o ON o.id=s.ai_output_id
            WHERE s.target_type='experiment' AND s.target_id=? AND o.status='confirmed' AND CASE WHEN json_valid(s.ai_analysis)
            THEN json_extract(s.ai_analysis,'$.kind') END='results' ORDER BY s.created_at DESC,s.id DESC LIMIT 1",[eid],|r|r.get::<_,String>(0)).optional().map_err(sql_error)?;
        if let Some(raw) = snapshot {
            count += 1;
            let git = parsed(&raw);
            if git["dirty"] == true || text(&git, "commit").trim().is_empty() {
                add(
                    "R-05",
                    Some(exp),
                    "最新确认结果基于脏工作区或无 Commit SHA",
                    format!("提交实验「{label}」工作区代码并复现干净版本结果"),
                    "high",
                )
            }
        } else {
            add(
                "R-03",
                Some(exp),
                "实验尚无已确认的 Results 快照",
                format!("运行并确认实验「{label}」的结果分析快照"),
                "medium",
            )
        }
        match comparison(c, eid)? {
            None => add(
                "R-04",
                Some(exp),
                "实验缺少两个已完成 Run，缺少 Baseline 或对比组",
                format!("为实验「{label}」补充 Baseline 或多参数对比 Run"),
                "medium",
            ),
            Some(false) => add(
                "R-04",
                Some(exp),
                "已完成 Run 缺少可比较指标，需要人工确认对照依据",
                format!("核对实验「{label}」指标、单位、数据划分或定性对照依据"),
                "medium",
            ),
            Some(true) => {}
        }
    }
    const BOUNDARY: [&str; 14] = [
        "边界",
        "适用",
        "条件",
        "局限",
        "前提",
        "仅在",
        "不适用",
        "失效",
        "boundary",
        "limitation",
        "assum",
        "only when",
        "unless",
        "except",
    ];
    if status == "Supported"
        && evidence.iter().any(|v| {
            v["direction"] == "oppose"
                && !BOUNDARY
                    .iter()
                    .any(|k| text(v, "content").to_lowercase().contains(k))
        })
    {
        add(
            "R-06",
            None,
            "存在已确认的反对证据且未说明适用边界",
            format!("复核「{title}」的反例证据并明确假设适用边界"),
            "medium",
        );
    }
    Ok(
        json!({"ideaId":id,"title":title,"status":status,"checked":true,"passed":count.saturating_sub(items.len()),"total":count,"items":items}),
    )
}
pub(super) fn handle(d: &Domain, a: &Args, ch: &str) -> Result<Value> {
    let pid = a.required_str("projectId")?;
    let target = a.opt_str("ideaId")?.filter(|v| !v.is_empty());
    read(d, &pid, |c| {
        let mut ideas = vec![];
        let mut items = vec![];
        let mut complete = 0;
        for row in query(c,"SELECT id,title,status FROM ideas WHERE deleted_at IS NULL AND status IN ('Validating','Supported','PartiallySupported') AND (?1 IS NULL OR id=?1) ORDER BY created_at,id",[target.as_deref()])?{
            let entry=check(c,&row)?;
            if array(&entry["items"]).is_empty(){complete+=1}
            items.extend_from_slice(array(&entry["items"]));
            ideas.push(entry);
        }
        if ch == "project.taskSuggestions" {
            return Ok(Value::Array(items.iter().map(|v|json!({"rule":v["rule"],"title":v["suggestion"],"reason":v["summary"],"priority":v["priority"],"targetEntity":v["targetEntity"]})).collect()));
        }
        Ok(
            json!({"projectId":pid,"generatedAt":now(),"ideaId":target,"checkedIdeas":ideas.len(),"completeIdeas":complete,"ideas":ideas,"items":items}),
        )
    })
}
