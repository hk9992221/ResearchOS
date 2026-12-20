//! Comparison and repeat statistics use numeric values, with absent
//! measurements kept separate from measured zeroes.
use super::experiments::{decode_git, display, load_experiment, load_run};
use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn canonical(value: &Value) -> String {
    match value {
        Value::Object(m) => {
            let mut keys = m.keys().collect::<Vec<_>>();
            keys.sort();
            format!(
                "{{{}}}",
                keys.into_iter()
                    .map(|k| format!("{}:{}", json!(k), canonical(&m[k])))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        _ => value.to_string(),
    }
}
const RESULTS:&str="(s.ai_analysis IS NULL OR CASE WHEN json_valid(s.ai_analysis) THEN coalesce(json_extract(s.ai_analysis,'$.kind'),'results')='results' ELSE 0 END)";
fn observations(p: &Project, v: &Value) -> Result<Vec<Value>> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    for exp in texts(v, "experimentIds")? {
        if !seen.insert(exp) {
            continue;
        }
        load_experiment(p, exp)?;
        for mut run in rows(p.db,"SELECT id,title,status,updated_at version,params,experiment_id FROM runs WHERE experiment_id=? AND deleted_at IS NULL ORDER BY created_at,id",[exp])?{
 let key=s(&run,"id").to_owned();
 let versions=rows(p.db,&format!("SELECT s.id,s.created_at at,CASE WHEN coalesce(s.ai_output_id,'')='' THEN 'manual' WHEN a.status='confirmed' THEN 'confirmed' ELSE 'pending' END status FROM snapshots s LEFT JOIN ai_outputs a ON s.ai_output_id=a.id WHERE s.target_type='run' AND s.target_id=? AND {RESULTS} ORDER BY s.created_at DESC,s.id DESC"),[&key])?;
 let default=versions.iter().find(|x|x["status"]!="pending").or_else(||versions.first()).map(|x|s(x,"id"));
 let chosen=v["versions"][&key].as_str().or(default);
 let mut params=json!({});
 if let Some(obj)=parse(&run,"params",json!({})).as_object(){
 for(k,val)in obj{
 let value=val.get("value").unwrap_or(val);
 params[k]=json!(value.as_str().map(str::to_string).unwrap_or_else(||value.to_string()));
 }
 }
 if s(&run,"title").is_empty(){run["title"]=json!(key.chars().take(8).collect::<String>())}
 run["params"]=params.clone();run["versions"]=json!(versions);
 run["snapshotId"]=json!(chosen);run["git"]=Value::Null;
 let mut metrics=vec![];
 if let Some(sid)=chosen{
 if !versions.iter().any(|ver|ver["id"]==sid){return Err(invalid("invalid snapshot selection"))}
 let snap=one(p.db,"SELECT metrics,git_info FROM snapshots WHERE id=? AND target_id=? AND target_type='run'",[sid,&key],"snapshot")?;
 let git=decode_git(&snap);if !git.is_null(){run["git"]=json!({"commit":git["commit"],"dirty":git["dirty"]})}
 let mut conditions=json!({});
 for field in ["dataset","dataset_version","split","protocol","task"]{conditions[field]=json!(s(&params,field))}
 for metric in parse(&snap,"metrics",json!({}))["metrics"].as_array().into_iter().flatten(){
 let context=metric.get("context").cloned().filter(Value::is_object).unwrap_or(json!({}));
 let identity=canonical(&json!([metric["key"],metric["unit"],context,conditions]));
 let known=["dataset","split"].iter().all(|&k|!context[k].as_str().unwrap_or_else(||s(&conditions,k)).is_empty())&&!s(metric,"unit").trim().is_empty();
 metrics.push(json!({"metric":metric,"key":identity,"known":known}));
 }
 }
 run["metrics"]=json!(metrics);
 out.push(run)
 }
    }
    Ok(out)
}
#[derive(Default)]
struct Group {
    params: Value,
    items: Vec<Value>,
    seeds: HashSet<String>,
}
pub(super) fn statistics(p: &Project, v: &Value) -> Result {
    let runs = observations(p, v)?;
    let measure = v["measure"]
        .as_str()
        .or_else(|| runs.iter().find_map(|r| r["metrics"][0]["key"].as_str()));
    let selected = texts(v, "selected")?;
    let mut groups: Vec<(String, Group)> = vec![];
    let mut excluded = vec![];
    let seed_names = ["seed", "random_seed", "random_state"];
    for run in &runs {
        let key = s(run, "id");

        let mut reject = |reason: &str| excluded.push(json!({"runId":key,"reason":reason}));
        if v.get("selected").is_some() && !selected.contains(&key) {
            reject("unselected");
            continue;
        }
        if v["runVersions"][key].is_string() && v["runVersions"][key] != run["version"] {
            reject("changed");
            continue;
        }
        if run["status"] != "finished" {
            reject("unfinished");
            continue;
        }
        let Some(ver) = run["versions"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["id"] == run["snapshotId"]))
        else {
            reject("missingSnapshot");
            continue;
        };
        if ver["status"] == "pending" {
            reject("pending");
            continue;
        }
        let chosen = v["metricIndices"][key].as_u64();
        let mut found = run["metrics"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(i, m)| {
                m["key"].as_str() == measure && chosen.map_or(true, |n| n == *i as u64)
            });
        let Some((idx, item)) = found.next() else {
            reject("missing");
            continue;
        };
        if found.next().is_some() {
            reject("ambiguous");
            continue;
        }
        let Some(value) = item["metric"]["value"].as_f64().filter(|n| n.is_finite()) else {
            reject("missing");
            continue;
        };
        if item["known"] != true && v["reviewed"] != true {
            reject("unknown");
            continue;
        }
        let mut params = run["params"].clone();
        let seed = seed_names
            .iter()
            .map(|k| s(&run["params"], k).trim())
            .find(|text| !text.is_empty());
        if seed.is_none() && s(v, "repeatNote").trim().is_empty() {
            reject("noSeed");
            continue;
        }
        for k in seed_names {
            remove(&mut params, k)
        }
        let gid = canonical(&params);
        let index = groups
            .iter()
            .position(|(k, _)| k == &gid)
            .unwrap_or_else(|| {
                groups.push((
                    gid,
                    Group {
                        params,
                        ..Default::default()
                    },
                ));
                groups.len() - 1
            });
        let group = &mut groups[index].1;
        if seed.is_some_and(|seed| !group.seeds.insert(seed.to_string())) {
            reject("duplicateSeed");
            continue;
        }
        group
            .items
            .push(json!({"runId":key,"index":idx,"value":value}));
    }
    for key in selected {
        if !runs.iter().any(|run| run["id"] == key) {
            excluded.push(json!({"runId":key,"reason":"missing"}))
        }
    }
    let mut summaries = vec![];
    for (gid, group) in groups {
        let n = group.items.len();
        let (mut mean, mut sum, mut min, mut max) = (0., 0., f64::INFINITY, f64::NEG_INFINITY);
        for (i, item) in group.items.iter().enumerate() {
            let x = item["value"].as_f64().unwrap();
            let d = x - mean;
            mean += d / (i + 1) as f64;
            sum += d * (x - mean);
            min = min.min(x);
            max = max.max(x)
        }
        let sd = (n > 1).then(|| (sum.max(0.) / (n - 1) as f64).sqrt());
        summaries.push(json!({"id":gid,"params":group.params,"observations":group.items,"n":n,"mean":mean,"min":min,"max":max,"sd":sd}));
    }
    Ok(json!({"runs":runs,"groups":summaries,"excluded":excluded}))
}
pub(super) fn matrix(p: &Project, v: &Value) -> Result {
    let mut ids = texts(v, "runIds")?
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if ids.is_empty() {
        let exp = req(v, "experimentId")?;
        load_experiment(p, exp)?;
        ids=rows(p.db,"SELECT id FROM runs WHERE experiment_id=? AND deleted_at IS NULL ORDER BY created_at,id",[exp])?.iter().map(|x|s(x,"id").into()).collect()
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    let base = v["baselineId"]
        .as_str()
        .or_else(|| ids.first().map(String::as_str));
    if base.is_some_and(|b| !ids.iter().any(|k| k == b)) {
        return Err(invalid("baseline not found"));
    }
    let mut runs = vec![];
    let mut params = vec![];
    let mut fields = BTreeSet::new();
    let mut aligned = BTreeMap::new();
    for key in &ids {
        let run = load_run(p, key)?;
        runs.push(json!({"runId":key,"label":display(&run),"gitShortSha":s(&run["gitInfo"],"commitShort"),"dirty":run["gitInfo"]["dirty"]==true,"status":run["status"]}));
        fields.extend(
            run["params"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.keys().cloned()),
        );
        params.push(run["params"].clone());
        let snapshot=find(p.db,&format!("SELECT s.metrics FROM snapshots s LEFT JOIN ai_outputs a ON a.id=s.ai_output_id WHERE s.target_id=? AND s.target_type='run' AND {RESULTS} AND (coalesce(s.ai_output_id,'')='' OR a.status='confirmed') ORDER BY s.created_at DESC,s.id DESC LIMIT 1"),[key])?.unwrap_or_default();
        for metric in parse(&snapshot, "metrics", Value::Null)["metrics"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let name = s(metric, "key");
            let context = metric.get("context").cloned().unwrap_or(json!({}));
            let row = aligned
                .entry((name.to_string(), canonical(&context)))
                .or_insert_with(|| json!({"key":name,"values":{},"delta":{},"pct":{}}));
            if metric.get("context").is_some() {
                row["context"] = context;
            }
            row["values"][key] = metric["value"].clone();
        }
    }
    let mut param_rows = vec![];
    for name in fields {
        let mut values = json!({});
        let mut distinct = HashSet::new();
        for (i, key) in ids.iter().enumerate() {
            let text = s(&params[i][&name], "value");
            values[key] = json!(text);
            distinct.insert(text);
        }
        if distinct.len() > 1 || v["diffParams"] != true {
            param_rows.push(json!({"key":name,"values":values,"isDiff":distinct.len()>1}))
        }
    }
    let mut metric_rows = vec![];
    for ((name, _), mut row) in aligned {
        let lower = name.to_lowercase();
        let minimize = [
            "loss",
            "error",
            "err",
            "mae",
            "mse",
            "rmse",
            "mape",
            "nll",
            "ppl",
            "perplexity",
            "fid",
            "latency",
            "time",
            "cost",
            "params",
            "flops",
        ]
        .iter()
        .any(|k| lower.contains(k));
        let direction = choice(
            v["directions"][&name]
                .as_str()
                .unwrap_or(if minimize { "lower" } else { "higher" }),
            &["higher", "lower"],
        )?;
        let baseline = base.and_then(|b| row["values"][b].as_f64());
        let mut ranks = vec![];
        for key in &ids {
            if let Some(number) = row["values"][key].as_f64() {
                ranks.push((
                    key,
                    if direction == "lower" {
                        number
                    } else {
                        -number
                    },
                ));
                if let Some(b) = baseline.filter(|_| base != Some(key.as_str())) {
                    row["delta"][key] = json!(number - b);
                    if b != 0. {
                        row["pct"][key] = json!((number - b) / b.abs() * 100.)
                    }
                }
            }
        }
        ranks.sort_by(|a, b| a.1.total_cmp(&b.1));
        row["bestRunId"] = json!(ranks.first().map(|x| x.0));
        row["secondBestRunId"] = json!(ranks.get(1).map(|x| x.0));
        row["direction"] = json!(direction);
        metric_rows.push(row)
    }
    Ok(
        json!({"experimentId":v["experimentId"],"baselineId":base,"runs":runs,"paramRows":param_rows,"metricRows":metric_rows}),
    )
}
fn latex(x: &str) -> String {
    x.chars()
        .map(|ch| match ch {
            '\\' => "\\textbackslash{}".to_string(),
            '&' | '%' | '$' | '#' | '_' | '{' | '}' => format!("\\{ch}"),
            '~' => "\\textasciitilde{}".into(),
            '^' => "\\textasciicircum{}".into(),
            '\n' | '\r' => " ".into(),
            _ => ch.to_string(),
        })
        .collect()
}
pub(super) fn compare(p: &Project, v: &Value) -> Result {
    let mut data = matrix(p, v)?;
    let options = &v["table"];
    let format = choice(
        options["format"].as_str().unwrap_or("latex_booktabs"),
        &["latex_booktabs", "markdown", "csv"],
    )?;
    let highlight = options["highlightBest"] != false;
    let delta = options["showDelta"] == true;
    let precision = options["precision"]
        .as_u64()
        .filter(|&n| n > 0)
        .unwrap_or(4)
        .min(10) as usize;
    let runs = data["runs"].as_array().unwrap();
    let escape = |x: &str| match format {
        "latex_booktabs" => latex(x),
        "markdown" => x.replace('|', "\\|").replace('\n', " "),
        _ => x.to_owned(),
    };
    let mut header = vec!["item".to_owned()];
    for run in runs {
        header.push(escape(s(run, "label")));
        if delta {
            header.push(match format {
                "csv" => format!("{} delta_pct", s(run, "label")),
                "markdown" => "Δ%".into(),
                _ => "$\\Delta$\\%".into(),
            })
        }
    }
    let cols = header.len();
    let mut records = vec![header];
    let mut lines = vec![];
    let mut group_at = vec![];
    for (field, filter, title) in [
        ("paramRows", "includeParams", "Hyperparameters"),
        ("metricRows", "includeMetrics", "Metrics"),
    ] {
        let include = texts(options, filter)?;
        let mut first = true;
        for row in data[field].as_array().into_iter().flatten() {
            if !include.is_empty() && !include.contains(&s(row, "key")) {
                continue;
            }
            if first {
                group_at.push((records.len(), title));
                first = false;
            }
            let mut values = vec![escape(s(row, "key"))];
            for run in runs {
                let key = s(run, "runId");
                let mut cell = if field == "paramRows" {
                    escape(s(&row["values"], key))
                } else {
                    row["values"][key]
                        .as_f64()
                        .map(|x| format!("{x:.precision$}"))
                        .unwrap_or_else(|| {
                            if format == "markdown" {
                                "—".into()
                            } else {
                                String::new()
                            }
                        })
                };
                if highlight && row["bestRunId"] == key {
                    cell = match format {
                        "markdown" => format!("**{cell}**"),
                        "latex_booktabs" => format!("\\textbf{{{cell}}}"),
                        _ => cell,
                    };
                } else if highlight && row["secondBestRunId"] == key && format == "latex_booktabs" {
                    cell = format!("\\underline{{{cell}}}")
                }
                values.push(cell);
                if delta {
                    values.push(
                        row["pct"][key]
                            .as_f64()
                            .map(|x| escape(&format!("{x:+.2}%")))
                            .unwrap_or_default(),
                    )
                }
            }
            records.push(values);
        }
    }
    let caption = escape(s(options, "caption"));
    let label = escape(s(options, "label"));
    let table = if format == "csv" {
        let mut writer = csv::Writer::from_writer(vec![]);
        for record in records {
            writer
                .write_record(record)
                .map_err(|_| invalid("CSV output"))?;
        }
        String::from_utf8(writer.into_inner().map_err(|_| invalid("CSV output"))?)
            .map_err(|_| invalid("CSV encoding"))?
    } else {
        let md = format == "markdown";
        if md {
            if !caption.is_empty() {
                lines.push(format!("{caption}\n"))
            }
        } else {
            lines.push("\\begin{table}[htbp]\n\\centering".to_owned());
            if !caption.is_empty() {
                lines.push(format!("\\caption{{{caption}}}"))
            }
            if !label.is_empty() {
                lines.push(format!("\\label{{{label}}}"))
            }
            lines.push(format!(
                "\\begin{{tabular}}{{l{}}}\n\\toprule",
                "r".repeat(cols - 1)
            ));
        }
        for (i, record) in records.iter().enumerate() {
            if let Some((_, title)) = group_at.iter().find(|(index, _)| *index == i) {
                lines.push(if md {
                    format!("| **{title}** |{}", "  |".repeat(cols - 1))
                } else {
                    format!("\\midrule\n\\multicolumn{{{cols}}}{{l}}{{\\textit{{{title}}}}} \\\\")
                });
            }
            lines.push(if md {
                format!("| {} |", record.join(" | "))
            } else {
                format!("{} \\\\", record.join(" & "))
            });
            if md && i == 0 {
                lines.push(format!("| --- |{}", " ---: |".repeat(cols - 1)))
            }
        }
        if !md {
            lines.push("\\bottomrule\n\\end{tabular}\n\\end{table}".into())
        }
        lines.join("\n")
    };
    data["format"] = json!(format);
    data["table"] = json!(table);
    remove(&mut data, "experimentId");
    Ok(data)
}
