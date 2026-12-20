use super::*;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Component,
};
fn io(e: std::io::Error) -> AppError {
    match e.kind() {
        ErrorKind::AlreadyExists => conflict("目标文件已存在").detail("reason", "export.exists"),
        ErrorKind::InvalidInput | ErrorKind::NotFound => invalid("导出路径不可用"),
        _ => AppError::new(ErrorCode::ExternalUnavailable, e.to_string()),
    }
}
fn escape(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn html(r: &Value, front: bool) -> String {
    let title = escape(s(r, "title"));
    let mut out = format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{title}</title>
<style>body{{margin:auto;padding:3rem 6vw;max-width:48rem;color:#17313d;font:16px/1.7 system-ui}}h2{{margin-top:2em;border-bottom:1px solid #ccd9de}}header,footer{{color:#526776}}li{{margin-bottom:.6em}}pre{{white-space:pre-wrap}}@media print{{h2{{break-after:avoid}}}}</style></head><body>
<header><h1>{title}</h1>"#
    );
    if front {
        out.push_str(if r["status"] == "confirmed" {
            "已确认"
        } else {
            "草稿"
        });
        if r["meta"]["generation"]["mode"] == "ai" {
            out.push_str(" · AI 初稿")
        }
    }
    out.push_str("</header><article>");
    let mut list = false;
    let mut code = false;
    for line in s(r, "contentMd").lines() {
        let text = line.trim();
        if list && !text.starts_with("- ") {
            list = false;
            out.push_str("</ul>")
        }
        if text.starts_with("\x60\x60\x60") {
            out.push_str(if code { "</code></pre>" } else { "<pre><code>" });
            code = !code;
            continue;
        }
        if code {
            out.push_str(&escape(line));
            out.push('\n');
            continue;
        }
        if text.is_empty() || text.starts_with("# Weekly Research Report") {
            continue;
        }
        let (tag, text) = if let Some(t) = text.strip_prefix("- ") {
            if !list {
                out.push_str("<ul>");
                list = true
            }
            ("li", t)
        } else if let Some(t) = text.strip_prefix("## ") {
            ("h2", t)
        } else if let Some(t) = text.strip_prefix("### ") {
            ("h3", t)
        } else if let Some(t) = text.strip_prefix("# ") {
            ("h1", t)
        } else {
            ("p", text)
        };
        out.push_str(&format!("<{tag}>{}</{tag}>\n", escape(text)));
    }
    if list {
        out.push_str("</ul>")
    }
    if code {
        out.push_str("</code></pre>")
    }
    out.push_str(&format!(
        "</article><footer>ResearchOS · {}</footer></body></html>\n",
        now()
    ));
    out
}
fn markdown(r: &Value, front: bool, name: &str, pid: &str) -> String {
    let mut out = String::new();
    if front {
        let gen = &r["meta"]["generation"];
        out=format!("---\nproject: {}\nproject_id: {}\nperiod_start: {}\nperiod_end: {}\nstatus: {}\ngenerated_by: {}\n",json!(name),json!(pid),r["periodStart"],r["periodEnd"],r["status"],json!(gen["mode"].as_str().unwrap_or("manual")));
        if gen["prompt_version"].is_string() {
            out.push_str(&format!("prompt_version: {}\n", gen["prompt_version"]))
        }
        out.push_str(&format!("exported_at: {}\n---\n\n", json!(now())));
    }
    out.push_str(s(r, "contentMd"));
    if !out.ends_with('\n') {
        out.push('\n')
    }
    out
}
pub(super) fn save(root: &Path, r: &Value, v: &Value, name: &str, pid: &str) -> Result {
    let format = choice(req(v, "format")?, &["md", "html"])?;
    let front = v
        .get("frontMatter")
        .map_or(Ok(true), |_| flag(v, "frontMatter"))?;
    let overwrite = flag(v, "overwrite")?;
    let dest = opt(v, "destDir")?;
    let mut slug = name
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        slug = format!("project-{}", pid.chars().take(8).collect::<String>())
    }
    let dir = if dest.is_empty() {
        root.join("exports").join(slug)
    } else {
        Path::new(dest).to_owned()
    };
    if !dir.is_absolute() || dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(invalid("需要绝对目录"));
    }
    let start = kanban::date(req(r, "periodStart")?)?;
    let end = kanban::date(req(r, "periodEnd")?)?;
    let path = dir.join(format!("{start}_{end}_weekly-report.{format}"));
    let base = dir
        .ancestors()
        .filter(|x| x.is_absolute())
        .last()
        .ok_or_else(|| invalid("destDir"))?;
    crate::storage::workspace::ensure_inside(base, &path).map_err(|e| to_app_error(&e))?;
    let projects = root.join("projects").canonicalize().map_err(io)?;
    let ancestor = dir
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| invalid("destDir"))?;
    if ancestor.canonicalize().map_err(io)?.starts_with(&projects) {
        return Err(invalid("不能导出到项目数据目录"));
    }
    if !dest.is_empty() && !dir.is_dir() && !dir.parent().is_some_and(Path::is_dir) {
        return Err(invalid("导出父目录不存在"));
    }
    fs::create_dir_all(&dir).map_err(io)?;
    let body = if format == "md" {
        markdown(r, front, name, pid)
    } else {
        html(r, front)
    };
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    tmp.write_all(body.as_bytes()).map_err(io)?;
    tmp.as_file().sync_all().map_err(io)?;
    if overwrite {
        tmp.persist(&path)
    } else {
        tmp.persist_noclobber(&path)
    }
    .map_err(|e| io(e.error))?;
    Ok(json!({"path":path,"bytes":body.len(),"format":format,"status":r["status"]}))
}
