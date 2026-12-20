use super::{common::*, search::Target, store::Partition, zotero};
use std::collections::HashSet;
const POLICY: &str = "search.strategy";
const PREFS: &str = "search.preferences";
const MIGRATED: &str = "search.preferences_migrated";
pub(super) fn strategy(s: &str) -> Result<&str> {
    match s {
        "keyword" | "hybrid" | "decision" | "rerank" | "rerank_decision" => Ok(s),
        _ => Err(invalid("未知的检索策略", "strategy")),
    }
}
pub(super) fn policy(l: &Literature) -> Result<String> {
    let value = l
        .global()?
        .with_app(|c| read_setting(c, "settings", POLICY, json!("hybrid")))?;
    Ok(value
        .as_str()
        .and_then(|s| strategy(s).ok())
        .unwrap_or("hybrid")
        .to_owned())
}
fn same(a: &Value, b: &Value) -> bool {
    ["scope", "query", "projectId"]
        .iter()
        .all(|&k| a[k] == b[k])
        && a.get("filters").unwrap_or(&json!({})) == b.get("filters").unwrap_or(&json!({}))
}
fn valid(entry: &Value, stored: bool) -> Result<()> {
    let m = obj(entry, "entry")?;
    reject_unknown(
        m,
        &["id", "query", "scope", "projectId", "filters"],
        "entry",
    )?;
    if stored != m.contains_key("id") || stored && !(1..=64).contains(&text(entry, "id").len()) {
        return Err(invalid("搜索条目编号无效", "id"));
    }
    if !(1..=2048).contains(&text(entry, "query").chars().count()) {
        return Err(invalid("搜索语句无效", "query"));
    }
    match text(entry, "scope") {
        "global" => {}
        "project" => {
            required_id(m, "projectId")?;
        }
        _ => return Err(bad("搜索范围无效")),
    }
    if let Some(filters) = m.get("filters") {
        validate(obj(filters, "filters")?)?;
    }
    Ok(())
}
fn check(v: &Value) -> Result<()> {
    if !v["rememberHistory"].is_boolean() {
        return Err(bad("历史开关无效"));
    }
    for (k, n) in [("history", 20), ("saved", 500)] {
        let list = values(obj(v, "preferences")?, k)?;
        if list.len() > n {
            return Err(bad("搜索条目过多"));
        }
        for entry in list {
            valid(entry, true)?;
        }
    }
    Ok(())
}
pub(super) fn dispatch(l: &Literature, ch: &str, m: &Args) -> Result {
    if ch == "search.policy.get" {
        reject_unknown(m, &[], ch)?;
        return Ok(json!({"strategy":policy(l)?}));
    }
    if ch == "search.policy.set" {
        reject_unknown(m, &["strategy"], ch)?;
        let value = required_string(m, "strategy")?;
        strategy(&value)?;
        l.global()?
            .with_app(|c| setting(c, "settings", POLICY, &json!(value)))?;
        return Ok(json!({"strategy":value}));
    }
    reject_unknown(
        m,
        if ch == "search.preferences.get" {
            &["root"][..]
        } else {
            &["root", "change"][..]
        },
        ch,
    )?;
    let root = required_string(m, "root")?;
    let clean = |s: &str| {
        s.trim_start_matches(r"\\?\")
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string()
    };
    if clean(&root) != clean(&l.root()?.to_string_lossy()) {
        return Err(conflict("工作区已切换"));
    }
    l.global()?.with_app(|c| {
        tx(c, |c| {
            let stored = read_setting(c, "settings", PREFS, Value::Null)?;
            let mut current = if stored.is_null() {
                json!({"saved":[],"history":[],"rememberHistory":false})
            } else {
                stored.clone()
            };
            check(&current)?;
            if ch == "search.preferences.get" {
                return Ok(current);
            }
            let change = obj(arg(m, "change")?, "change")?;
            let action = required_string(change, "action")?;
            match action.as_str() {
                "save" | "remember" => {
                    reject_unknown(change, &["action", "entry"], "change")?;
                    let mut entry = arg(change, "entry")?.clone();
                    valid(&entry, false)?;
                    if entry["scope"] == "project"
                        && c.query_row(
                            "SELECT 1 FROM projects WHERE id=?",
                            [text(&entry, "projectId")],
                            |_| Ok(()),
                        )
                        .optional()
                        .map_err(db)?
                        .is_none()
                    {
                        return Err(absent("搜索项目不存在"));
                    }
                    let history = action == "remember";
                    if history && current["rememberHistory"] != true {
                        return Ok(current);
                    }
                    let target = if history { "history" } else { "saved" };
                    entry["id"] = json!(uuid::Uuid::new_v4().to_string());
                    let list = current[target].as_array_mut().unwrap();
                    list.retain(|v| !same(v, &entry));
                    list.insert(0, entry);
                    list.truncate(if history { 20 } else { 500 });
                }
                "clear_saved" | "clear_history" => {
                    reject_unknown(change, &["action"], "change")?;
                    current[&action[6..]] = json!([]);
                }
                "history_enabled" => {
                    reject_unknown(change, &["action", "enabled"], "change")?;
                    current["rememberHistory"] = json!(arg(change, "enabled")?
                        .as_bool()
                        .ok_or_else(|| bad("历史开关无效"))?)
                }
                "migrate" => {
                    reject_unknown(change, &["action", "preferences"], "change")?;
                    if read_setting(c, "settings", MIGRATED, json!(0))? == 1 {
                        return Ok(current);
                    }
                    let incoming = arg(change, "preferences")?;
                    check(incoming)?;
                    if stored.is_null() {
                        current["rememberHistory"] = incoming["rememberHistory"].clone()
                    }
                    for (k, n) in [("history", 20), ("saved", 500)] {
                        let list = current[k].as_array_mut().unwrap();
                        for entry in array(incoming, k) {
                            if list.len() < n && !list.iter().any(|v| same(v, entry)) {
                                list.push(entry.clone())
                            }
                        }
                    }
                    setting(c, "settings", MIGRATED, &json!(1))?;
                }
                _ => return Err(invalid("未知的偏好操作", "action")),
            }
            setting(c, "settings", PREFS, &current)?;
            Ok(current)
        })
    })
}
pub(super) fn validate(m: &Args) -> Result<()> {
    reject_unknown(
        m,
        &[
            "sources",
            "entityTypes",
            "yearMin",
            "yearMax",
            "authors",
            "paperIds",
            "updatedAfter",
        ],
        "filters",
    )?;
    for k in ["yearMin", "yearMax"] {
        if optional_i64(m, k)?.is_some_and(|v| !(1000..=2999).contains(&v)) {
            return Err(invalid("年份无效", k));
        }
    }
    for (k, max) in [
        ("sources", 16),
        ("entityTypes", 8),
        ("authors", 50),
        ("paperIds", 200),
    ] {
        if let Some(value) = m.get(k) {
            let items = super::string_array(value, k)?;
            if items.len() > max
                || items.iter().any(|s| match k {
                    "authors" => !(1..=200).contains(&s.trim().chars().count()),
                    "paperIds" => !super::ids::is_valid_id(s),
                    "entityTypes" => !super::store::is_entity_type(s),
                    _ => !super::model::is_source_type(s),
                })
            {
                return Err(invalid("筛选项无效", k));
            }
        }
    }
    if let Some(stamp) = optional_string(m, "updatedAfter")? {
        if stamp.len() != 24 || crate::storage::clock::parse_timestamp(&stamp).is_none() {
            return Err(invalid("时间格式无效", "updatedAfter"));
        }
    }
    Ok(())
}
pub(super) fn restrict(l: &Literature, targets: &mut [Target], m: &Args) -> Result<()> {
    let min = optional_i64(m, "yearMin")?;
    let max = optional_i64(m, "yearMax")?;
    let authors = m
        .get("authors")
        .map(|v| super::string_array(v, "authors"))
        .transpose()?
        .unwrap_or_default();
    let requested: HashSet<_> = if m.contains_key("paperIds") {
        ids(m, "paperIds")?.into_iter().collect()
    } else {
        HashSet::new()
    };
    let meta = min.is_some() || max.is_some() || !authors.is_empty();
    if !meta && requested.is_empty() {
        return Ok(());
    }
    let mut papers = HashSet::new();
    for (id, raw) in l.global()?.with_app(|c| {
        rows(c, "SELECT id,metadata FROM papers", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
    })? {
        if !requested.is_empty() && !requested.contains(&id) {
            continue;
        }
        let v: Value = serde_json::from_str(&raw).unwrap_or_default();
        let year = zotero::year(&v);
        if min.is_some_and(|n| year.is_none_or(|y| y < n))
            || max.is_some_and(|n| year.is_none_or(|y| y > n))
        {
            continue;
        }
        if !authors.is_empty()
            && !zotero::creators(&v).iter().any(|s| {
                authors
                    .iter()
                    .any(|a| s.to_lowercase().contains(&a.trim().to_lowercase()))
            })
        {
            continue;
        }
        papers.insert(id);
    }
    for target in targets {
        let mut allowed = match target.partition {
            Partition::Global => papers
                .iter()
                .flat_map(|id| {
                    [
                        super::model::paper_metadata_doc_id(id),
                        super::model::paper_fulltext_doc_id(id),
                    ]
                })
                .collect::<Vec<_>>(),
            Partition::Project if !meta => target
                .handle
                .with_app(|c| {
                    rows(
                        c,
                        "SELECT id,paper_id FROM notes WHERE paper_id IS NOT NULL",
                        [],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                    )
                })?
                .into_iter()
                .filter(|(_, id)| papers.contains(id))
                .map(|(id, _)| format!("note:{id}"))
                .collect(),
            _ => Vec::new(),
        };
        if let Some(existing) = &target.restricted {
            let existing = existing.iter().collect::<HashSet<_>>();
            allowed.retain(|id| existing.contains(id));
        }
        target.restricted = Some(allowed);
    }
    Ok(())
}
