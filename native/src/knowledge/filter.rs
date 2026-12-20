//! Typed record filters. No user-supplied field or operator becomes SQL.
use super::{domain::Args, support::*};
use serde_json::{json, Value};
use std::cmp::Ordering;
enum Predicate<'a> {
    Group(bool, Vec<Self>),
    Leaf(&'a str, &'a str, &'a Value),
}
fn key(v: &Value) -> &str {
    ["fieldId", "field_id", "field"]
        .iter()
        .find_map(|k| v[*k].as_str())
        .unwrap_or_default()
}
fn compile<'a>(
    fields: &[Value],
    v: &'a Value,
    depth: usize,
    leaves: &mut usize,
) -> Result<Option<Predicate<'a>>> {
    if depth > 3 || !v.is_object() {
        return Err(invalid("filter"));
    }
    let id = key(v);
    if let Some(list) = v.get("children") {
        let logic = v["op"].as_str().unwrap_or_else(|| text(v, "kind"));
        if !id.is_empty() || !matches!(logic, "and" | "or") || array(list).is_empty() {
            return Err(invalid("filter"));
        }
        let mut children = vec![];
        for node in array(list) {
            if let Some(p) = compile(fields, node, depth + 1, leaves)? {
                children.push(p)
            }
        }
        return Ok((!children.is_empty()).then_some(Predicate::Group(logic == "and", children)));
    }
    *leaves += 1;
    if *leaves > 30 || id.is_empty() {
        return Err(invalid("filter"));
    }
    let Some(f) = fields.iter().find(|v| v["id"] == id) else {
        return Ok(None);
    };
    let op = match v["operator"].as_str().unwrap_or_else(|| text(v, "op")) {
        "is" => "eq",
        "is_not" => "neq",
        "starts_with" => "startsWith",
        "is_empty" => "isEmpty",
        "is_not_empty" => "isNotEmpty",
        "is_any_of" => "isAnyOf",
        "has_any" => "hasAny",
        "has_none" => "hasNone",
        "has_all" => "hasAll",
        "is_true" => "isTrue",
        "is_false" => "isFalse",
        s => s,
    };
    let t = text(f, "type");
    let allowed = match t {
        "text" | "url" => matches!(
            op,
            "eq" | "neq" | "contains" | "startsWith" | "isEmpty" | "isNotEmpty"
        ),
        "number" | "date" => {
            matches!(
                op,
                "gt" | "gte" | "lt" | "lte" | "between" | "isEmpty" | "isNotEmpty"
            ) || t == "number" && matches!(op, "eq" | "neq")
        }
        "select" => matches!(op, "eq" | "neq" | "isAnyOf" | "isEmpty" | "isNotEmpty"),
        "multi_select" | "tags" | "relation" => {
            matches!(op, "hasAny" | "hasNone" | "isEmpty") || t != "relation" && op == "hasAll"
        }
        "checkbox" => matches!(op, "isTrue" | "isFalse"),
        _ => false,
    };
    let value = &v["value"];
    let suitable = |v: &Value| match t {
        "number" => v.is_number(),
        "date" => valid_date(v.as_str().unwrap_or_default()),
        "relation" => v["type"].is_string() && uuid::Uuid::parse_str(text(v, "id")).is_ok(),
        _ => v.is_string(),
    };
    let valid = match op {
        "isTrue" | "isFalse" | "isEmpty" | "isNotEmpty" => true,
        "between" => array(value).len() == 2 && array(value).iter().all(suitable),
        "hasAny" | "hasNone" | "hasAll" | "isAnyOf" => {
            !array(value).is_empty() && array(value).iter().all(|v| suitable(v) && v != "")
        }
        _ => suitable(value),
    };
    if !allowed || !valid {
        return Err(invalid("filter"));
    }
    Ok(Some(Predicate::Leaf(id, op, value)))
}
fn cmp(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .partial_cmp(&y.as_f64())
            .unwrap_or(Ordering::Equal),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => a.as_str().cmp(&b.as_str()),
    }
}
impl Predicate<'_> {
    fn matches(&self, data: &Value) -> bool {
        let Self::Leaf(id, op, value) = self else {
            return match self {
                Self::Group(true, children) => children.iter().all(|c| c.matches(data)),
                Self::Group(false, children) => children.iter().any(|c| c.matches(data)),
                _ => false,
            };
        };
        let raw = &data[*id];
        let arg = *value;
        if raw.is_null() {
            return matches!(*op, "isEmpty" | "isFalse" | "neq" | "hasNone");
        }
        let empty = raw == "" || raw.is_array() && array(raw).is_empty();
        let folded = || raw.as_str().unwrap_or_default().to_lowercase();
        let wanted = || arg.as_str().unwrap_or_default().to_lowercase();
        match *op {
            "isEmpty" => empty,
            "isNotEmpty" => !empty,
            "isFalse" => raw == false,
            "isTrue" => raw == true,
            "eq" | "neq" => {
                let equal = if raw.is_string() {
                    folded() == wanted()
                } else {
                    cmp(raw, arg).is_eq()
                };
                equal == (*op == "eq")
            }
            "contains" => folded().contains(&wanted()),
            "startsWith" => folded().starts_with(&wanted()),
            "between" => !cmp(raw, &arg[0]).is_lt() && !cmp(raw, &arg[1]).is_gt(),
            "gt" => cmp(raw, arg).is_gt(),
            "gte" => !cmp(raw, arg).is_lt(),
            "lt" => cmp(raw, arg).is_lt(),
            "lte" => !cmp(raw, arg).is_gt(),
            "isAnyOf" => array(arg).contains(raw),
            "hasAny" => array(arg).iter().any(|v| array(raw).contains(v)),
            "hasNone" => array(arg).iter().all(|v| !array(raw).contains(v)),
            "hasAll" => array(arg).iter().all(|v| array(raw).contains(v)),
            _ => false,
        }
    }
}
fn sort_value(r: &Value, key: &str) -> Value {
    match key {
        "__title__" => r["title"].clone(),
        "__created_at__" => r["createdAt"].clone(),
        "__updated_at__" => r["updatedAt"].clone(),
        _ => match &r["data"][key] {
            Value::Array(items) => match items.first() {
                Some(v) if v.is_object() => json!(format!("{}:{}", text(v, "type"), text(v, "id"))),
                first => first.cloned().unwrap_or_default(),
            },
            v => v.clone(),
        },
    }
}
pub(super) fn page(mut rows: Vec<Value>, fields: &[Value], a: &Args) -> Result<Value> {
    let needle = a.opt_str("q")?.unwrap_or_default().trim().to_lowercase();
    let predicate = match a.get("filter") {
        None | Some(Value::Null) => None,
        Some(v) => compile(fields, v, 1, &mut 0)?,
    };
    rows.retain(|r| {
        text(r, "title").to_lowercase().contains(&needle)
            && predicate.as_ref().map_or(true, |p| p.matches(&r["data"]))
    });
    let mut sorts = vec![];
    if a.get("sorts").is_some() {
        if a.array("sorts")?.len() > 20 {
            return Err(invalid("sorts"));
        }
        for item in a.array("sorts")? {
            let id = key(item);
            if !matches!(id, "__title__" | "__created_at__" | "__updated_at__")
                && !fields.iter().any(|f| f["id"] == id)
            {
                continue;
            }
            if item.get("direction").is_some() && !matches!(text(item, "direction"), "asc" | "desc")
            {
                return Err(invalid("direction"));
            }
            sorts.push((
                id,
                item["desc"]
                    .as_bool()
                    .unwrap_or(item["direction"] == "desc"),
            ));
        }
    }
    if !sorts.is_empty() {
        rows.sort_by(|left, right| {
            for (id, desc) in &sorts {
                let x = sort_value(left, id);
                let y = sort_value(right, id);
                if x.is_null() != y.is_null() {
                    return x.is_null().cmp(&y.is_null());
                }
                let ord = cmp(&x, &y);
                if !ord.is_eq() {
                    return if *desc { ord.reverse() } else { ord };
                }
            }
            text(left, "id").cmp(text(right, "id"))
        })
    }
    let total = rows.len();
    let limit = a
        .opt_i64("limit")?
        .filter(|&v| v > 0)
        .unwrap_or(100)
        .min(500) as usize;
    let offset = a.opt_i64("offset")?.unwrap_or(0).max(0) as usize;
    let items = rows
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect::<Vec<_>>();
    Ok(json!({"total":total,"items":items,"limit":limit,"offset":offset}))
}
