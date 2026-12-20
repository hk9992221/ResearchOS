use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::fmt::Write;
fn text(v: &Value) -> String {
    if v.is_null() {
        String::new()
    } else {
        v.as_str()
            .map(str::to_string)
            .unwrap_or_else(|| v.to_string())
    }
}
fn record(w: &mut csv::Writer<Vec<u8>>, values: Vec<Value>) -> Result<()> {
    w.write_record(values.iter().map(|v| {
        let s = text(v);
        if v.is_string() && s.trim_start().starts_with(['=', '+', '-', '@']) {
            format!("'{s}")
        } else {
            s
        }
    }))
    .map_err(internal)
}
fn csv(data: &Value, p: &Value, manifest: &Value, series: bool, raw: bool) -> Result<String> {
    let mut w = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(vec![]);
    if series {
        w.write_record(["run", "file", "x", "y", "segment"])
            .map_err(internal)?;
        for row in data["points"].as_array().into_iter().flatten() {
            record(
                &mut w,
                vec![
                    p["runId"].clone(),
                    p["file"].clone(),
                    row[0].clone(),
                    row[1].clone(),
                    row[2].clone(),
                ],
            )?
        }
    } else {
        if raw {
            w.write_record(["group", "run", "snapshot", "metric", "value"])
        } else {
            w.write_record([
                "group",
                "n",
                "mean",
                "sample_sd",
                "min",
                "max",
                "delta",
                "pct",
                "params",
            ])
        }
        .map_err(internal)?;
        let runs = data["runs"]
            .as_array()
            .ok_or_else(|| invalid("Run data unavailable"))?;
        let groups = data["groups"]
            .as_array()
            .ok_or_else(|| invalid("Group data unavailable"))?;
        let baseline = groups
            .iter()
            .find(|v| v["id"] == manifest["baseline"])
            .and_then(|v| v["mean"].as_f64());
        for (i, g) in groups.iter().enumerate() {
            if raw {
                for item in g["observations"].as_array().into_iter().flatten() {
                    let run = runs
                        .iter()
                        .find(|v| v["id"] == item["runId"])
                        .ok_or_else(|| invalid("Unknown observation"))?;
                    record(
                        &mut w,
                        vec![
                            json!(i + 1),
                            item["runId"].clone(),
                            run["snapshotId"].clone(),
                            manifest["measure"].clone(),
                            item["value"].clone(),
                        ],
                    )?
                }
            } else {
                let delta = baseline.zip(g["mean"].as_f64()).map(|(b, y)| y - b);
                let pct = baseline
                    .zip(delta)
                    .filter(|(b, _)| *b != 0.)
                    .map(|(b, d)| d / b.abs() * 100.);
                record(
                    &mut w,
                    vec![
                        json!(i + 1),
                        g["n"].clone(),
                        g["mean"].clone(),
                        g["sd"].clone(),
                        g["min"].clone(),
                        g["max"].clone(),
                        json!(delta),
                        json!(pct),
                        g["id"].clone(),
                    ],
                )?
            }
        }
    }
    String::from_utf8(w.into_inner().map_err(internal)?).map_err(internal)
}
pub(super) fn manifest(data: &Value, p: &Value) -> Result {
    let runs = data["runs"]
        .as_array()
        .ok_or_else(|| internal("Missing runs"))?;
    let groups = data["groups"]
        .as_array()
        .ok_or_else(|| internal("Missing groups"))?;
    let measure = p
        .get("measure")
        .or_else(|| runs.iter().find_map(|r| r["metrics"][0].get("key")));
    let baseline = if let Some(id) = p.get("baselineId") {
        if !groups.iter().any(|g| g["id"] == *id) {
            return Err(invalid("Invalid baseline group"));
        }
        Some(id)
    } else {
        groups.first().map(|v| &v["id"])
    };
    let source=runs.iter().map(|r|{
        let mut row=take(r,&["id","version","snapshotId","experimentId","git","status","params"]);
        row["missing"]=json!(["seed","dataset_version","environment"].into_iter().filter(|&k|r["params"][k].is_null()&&!(k=="seed"&&(!r["params"]["random_seed"].is_null()||!r["params"]["random_state"].is_null()))).collect::<Vec<_>>());
        row["sources"]=json!(r["metrics"].as_array().into_iter().flatten().enumerate().filter(|(_,v)|Some(&v["key"])==measure).map(|(i,v)|json!({"index":i,"value":v["metric"]["value"],"source":v["metric"]["source"]})).collect::<Vec<_>>());
        row
    }).collect::<Vec<_>>();
    Ok(
        json!({"format":1,"measure":measure,"baseline":baseline,"filters":drop_keys(p,&["format","x","y","mode","baselineId"]),"groups":groups,"excluded":data["excluded"],"definition":"sample SD, n-1","runs":source,"mode":p["mode"].as_str().unwrap_or("errorBars"),"x":p["x"],"y":p["y"]}),
    )
}
pub(super) fn series(data: Value, p: &Value) -> Result {
    let mut manifest = take(p, &["projectId", "runId", "file", "x", "y"]);
    for k in ["sha256", "columns", "gaps"] {
        manifest[k] = data[k].clone()
    }
    manifest["count"] = json!(data["points"].as_array().map_or(0, Vec::len));
    manifest["seriesParser"] = json!(1);
    export(&data, p, manifest)
}
pub(super) fn export(data: &Value, p: &Value, manifest: Value) -> Result {
    let format = required(p, "format")?;
    let series = data["points"].is_array();
    let content = match format {
        "csv" | "raw_csv" => csv(data, p, &manifest, series, format == "raw_csv")?,
        "json" => serde_json::to_string_pretty(&if series {
            json!({"manifest":manifest,"points":data["points"]})
        } else {
            manifest.clone()
        })
        .map_err(internal)?,
        "svg" | "pdf" => chart(data, p, series, format == "pdf")?,
        _ => return Err(invalid("Unknown chart format")),
    };
    let mut result = json!({"format":format,"content":content,"manifest":manifest});
    if format == "pdf" {
        result["encoding"] = json!("base64")
    }
    Ok(result)
}
#[derive(Default)]
struct Canvas {
    svg: String,
    pdf: String,
}
impl Canvas {
    fn line(&mut self, x: f64, y: f64, x2: f64, y2: f64) {
        let _ = write!(self.svg, r#"<path d="M{x:.2} {y:.2}L{x2:.2} {y2:.2}"/>"#);
        let _ = writeln!(
            self.pdf,
            "{x:.2} {:.2} m {x2:.2} {:.2} l S",
            440. - y,
            440. - y2
        );
    }
    fn mark(&mut self, x: f64, y: f64, r: f64, shade: f64) {
        let (x, y, w) = (x - r, y - r, 2. * r);
        let _ = write!(
            self.svg,
            r#"<rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{w:.2}" fill="rgb(10,113,130)" opacity="{shade:.2}" stroke="none"/>"#
        );
        let _ = writeln!(
            self.pdf,
            "{:.3} {:.3} {:.3} rg {x:.2} {:.2} {w:.2} {w:.2} re f",
            1. - shade,
            1. - 0.6 * shade,
            1. - 0.5 * shade,
            440. - y - w
        );
    }
    fn label(&mut self, x: f64, y: f64, label: &str) {
        let v = label
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let _ = write!(
            self.svg,
            r#"<text x="{x:.2}" y="{y:.2}" fill="rgb(30,50,66)" font-size="13" font-family="sans-serif" stroke="none">{v}</text>"#
        );
        // PDF literal strings do not carry UTF-8. A predefined CJK CMap keeps
        // Chinese metric names searchable without replacing them with '?'.
        let font = if label.is_ascii() { "F1" } else { "F2" };
        let mut encoded = String::new();
        for n in label.encode_utf16() {
            if font == "F1" {
                let _ = write!(encoded, "{n:02X}");
            } else {
                let _ = write!(encoded, "{n:04X}");
            }
        }
        let _ = writeln!(
            self.pdf,
            "0.1 0.2 0.25 rg BT /{font} 12 Tf {x:.2} {:.2} Td <{encoded}> Tj ET",
            440. - y
        );
    }
    fn finish(self, pdf: bool) -> String {
        if !pdf {
            return format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 760 440" stroke="rgb(14,112,130)" stroke-width="1.5">{}</svg>"#,
                self.svg
            );
        }
        let mut doc = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        let stream = format!("0.05 0.43 0.5 RG 1.4 w\n{}", self.pdf);
        let objects=[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 760 440] /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> /Contents 4 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{}endstream",stream.len(),stream),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            "<< /Type /Font /Subtype /Type0 /BaseFont /STSong-Light /Encoding /UniGB-UCS2-H /DescendantFonts [7 0 R] >>".into(),
            "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /STSong-Light /CIDSystemInfo << /Registry (Adobe) /Ordering (GB1) /Supplement 4 >> /FontDescriptor 8 0 R /DW 1000 >>".into(),
            "<< /Type /FontDescriptor /FontName /STSong-Light /FontBBox [-25 -254 1000 880] /Flags 6 /Ascent 880 /Descent -120 /CapHeight 700 /ItalicAngle 0 /StemV 80 >>".into()
        ];
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(doc.len());
            let _ = writeln!(doc, "{} 0 obj\n{obj}\nendobj", i + 1);
        }
        let xref = doc.len();
        doc.push_str("xref\n0 9\n0000000000 65535 f \n");
        for n in offsets {
            let _ = writeln!(doc, "{n:010} 00000 n ");
        }
        let _ = writeln!(
            doc,
            "trailer\n<< /Size 9 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        );
        STANDARD.encode(doc.as_bytes())
    }
}
fn index(values: &mut Vec<String>, v: String) -> f64 {
    if let Some(i) = values.iter().position(|s| *s == v) {
        i as f64
    } else {
        values.push(v);
        (values.len() - 1) as f64
    }
}
fn chart(data: &Value, p: &Value, series: bool, pdf: bool) -> Result<String> {
    let mode = p["mode"].as_str().unwrap_or("errorBars");
    let heat = mode == "heat";
    let mut points = vec![];
    let mut xs = vec![];
    let mut ys = vec![];
    if series {
        for pt in data["points"].as_array().into_iter().flatten() {
            if let (Some(x), Some(y)) = (pt[0].as_f64(), pt[1].as_f64()) {
                points.push((x, y, 0., pt[2].as_u64().unwrap_or(0), y))
            }
        }
    } else {
        let mut seen = std::collections::HashSet::new();
        for (i, group) in data["groups"].as_array().into_iter().flatten().enumerate() {
            let Some(mean) = group["mean"].as_f64() else {
                continue;
            };
            let (x, y, d) = match mode {
                "heat" => {
                    let (x, y) = (required(p, "x")?, required(p, "y")?);
                    let pair = (text(&group["params"][x]), text(&group["params"][y]));
                    if x == y || !seen.insert(pair.clone()) {
                        return Err(invalid("Heatmap requires distinct coordinates"));
                    }
                    (index(&mut xs, pair.0), index(&mut ys, pair.1), 0.)
                }
                "scatter" => {
                    let Ok(x) = text(&group["params"][required(p, "x")?]).parse::<f64>() else {
                        continue;
                    };
                    if !x.is_finite() {
                        continue;
                    }
                    (x, mean, 0.)
                }
                _ => ((i + 1) as f64, mean, group["sd"].as_f64().unwrap_or(0.)),
            };
            points.push((x, y, d, 0, mean))
        }
    }
    if points.is_empty() {
        return Err(invalid("No plottable observations"));
    }
    let range = |lo: f64, hi: f64| {
        if hi <= lo {
            (lo - 0.5, hi + 0.5)
        } else {
            (lo, hi)
        }
    };
    let (xmin, xmax) = range(
        points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
        points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
    );
    let (ymin, ymax) = range(
        points
            .iter()
            .map(|p| p.1 - p.2)
            .fold(f64::INFINITY, f64::min),
        points
            .iter()
            .map(|p| p.1 + p.2)
            .fold(f64::NEG_INFINITY, f64::max),
    );
    let (lo, hi) = range(
        points.iter().map(|p| p.4).fold(f64::INFINITY, f64::min),
        points.iter().map(|p| p.4).fold(f64::NEG_INFINITY, f64::max),
    );
    let px = |x: f64| 100. + (x - xmin) * 610. / (xmax - xmin);
    let py = |y: f64| 350. - (y - ymin) * 280. / (ymax - ymin);
    let mut c = Canvas::default();
    c.label(
        79.,
        28.,
        if series {
            required(p, "y")?
        } else {
            match mode {
                "errorBars" => "Group means +/- 1 sample SD",
                "heat" => "Group means by parameter",
                _ => "Group means",
            }
        },
    );
    c.label(365., 425., p["x"].as_str().unwrap_or("Group"));
    c.line(80., 48., 80., 374.);
    c.line(80., 374., 732., 374.);
    if heat {
        for (i, x) in xs.iter().enumerate() {
            c.label(px(i as f64) - 9., 397., x)
        }
        for (i, y) in ys.iter().enumerate() {
            c.label(10., py(i as f64) + 4., y)
        }
    } else {
        for i in 0..=4 {
            let x = xmin + (xmax - xmin) * i as f64 / 4.;
            let y = ymin + (ymax - ymin) * i as f64 / 4.;
            c.label(px(x) - 10., 397., &format!("{x:.3}"));
            c.label(8., py(y) + 5., &format!("{y:.3}"));
        }
    }
    let mut last = None;
    for (x, y, sd, seg, v) in points {
        let (a, b) = (px(x), py(y));
        if series {
            if let Some((xx, yy, prev)) = last {
                if seg == prev {
                    c.line(xx, yy, a, b)
                }
            }
            last = Some((a, b, seg));
            c.mark(a, b, 1.3, 0.9)
        } else if heat {
            c.mark(a, b, 18., 0.15 + 0.6 * (v - lo) / (hi - lo));
            c.label(a - 15., b + 4., &format!("{v:.2}"))
        } else {
            if sd > 0. {
                let (t, u) = (py(y + sd), py(y - sd));
                c.line(a, t, a, u);
                c.line(a - 5., t, a + 5., t);
                c.line(a - 5., u, a + 5., u)
            }
            c.mark(a, b, 4., 0.98)
        }
    }
    Ok(c.finish(pdf))
}
