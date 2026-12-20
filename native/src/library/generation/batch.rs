//! The desktop hands over project/revision identifiers only. The same checks
//! run on the final confirmed selection, independent of the preview in React.
use super::super::{managed_path, pdf};
use super::*;
use std::collections::HashSet;

fn read_pdf(l: &Literature, source: &Value) -> Result<Vec<u8>> {
    let size = source["size"].as_u64().unwrap_or(0);
    if source["missing"] == true || size == 0 || size > MAX_PDF {
        return Err(bad("PDF 不存在或大小超限"));
    }
    let path = managed_path(&l.root()?, text(source, "path"))?;
    let mut data = Vec::with_capacity(size as usize);
    std::fs::File::open(path)
        .map_err(db)?
        .take(size + 1)
        .read_to_end(&mut data)
        .map_err(db)?;
    if data.len() as u64 != size
        || crate::storage::sha256::hex_digest(&data) != text(source, "hash")
    {
        return Err(conflict("源 PDF 已改变"));
    }
    Ok(data)
}

fn measure(l: &Literature, source: &Value) -> std::result::Result<u32, &'static str> {
    if source["kind"] != "pdf" || source["removed"] == true || source["missing"] == true {
        return Err("missing");
    }
    let size = source["size"].as_u64().unwrap_or(0);
    if size == 0 {
        return Err("invalid");
    }
    if size > MAX_PDF {
        return Err("size");
    }
    let bytes = read_pdf(l, source).map_err(|_| "changed")?;
    pdf::upload::pages(&bytes)
}

fn check_pdf(l: &Literature, source: &Value, mode: Mode) -> Result<()> {
    let size = source["size"].as_u64().unwrap_or(0);
    if size > mode.limit().0 {
        return Err(bad(format!(
            "PDF 超过 {} MB 限制",
            mode.limit().0 / 1024 / 1024
        )));
    }
    let pages = measure(l, source).map_err(|reason| {
        bad(match reason {
            "encrypted" => "无法在不输入密码的情况下打开 PDF",
            "missing" => "源 PDF 不可用",
            "changed" => "源 PDF 已改变",
            _ => "PDF 损坏或无法确认页数",
        })
    })?;
    if !mode.accepts(size, pages) {
        return Err(bad(format!(
            "PDF 共 {pages} 页，当前接口最多支持 {} 页",
            mode.limit().1
        )));
    }
    Ok(())
}

fn preview(l: &Literature, project: &str, paper: &str, revision: Option<&str>) -> Result {
    let files = l.attachments(project, paper, false)?;
    let file = if let Some(id) = revision {
        l.attachment(project, paper, id)?
    } else {
        let Some(main) = files.iter().find(|v| v["primary"] == true) else {
            return Ok(json!({"paperId":paper,"lite":false,"precision":false,"issue":"missing"}));
        };
        main.clone()
    };
    let id = text(&file, "revisionId");
    let size = file["size"].as_u64().unwrap_or(0);
    let result = measure(l, &file);
    let pages = result.unwrap_or_default();
    let mut value = json!({"paperId":paper,"revisionId":id,"size":size,"pages":pages,"name":file["name"],
        "lite":Mode::Lite.accepts(size,pages),"precision":Mode::Precision.accepts(size,pages),
        "job":status(l,project,paper,id)?});
    if let Err(reason) = result {
        value["issue"] = json!(reason);
    } else if pages > Mode::Precision.limit().1 {
        value["issue"] = json!("pages");
    } else if size > Mode::Lite.limit().0 {
        value["liteIssue"] = json!("size");
    } else if pages > Mode::Lite.limit().1 {
        value["liteIssue"] = json!("pages");
    }
    let child = |kind: &str, parent: &str| {
        files
            .iter()
            .find(|v| v["kind"] == kind && v["parentRevision"] == parent && v["missing"] != true)
    };
    if let Some(doc) = child("document", id) {
        value["documentId"] = doc["revisionId"].clone();
        if let Some(tr) = child("translation", text(doc, "revisionId")) {
            value["translationId"] = tr["revisionId"].clone();
        }
    }
    Ok(value)
}

impl LibraryHandlers {
    pub(super) fn reading_list(&self, l: &Literature, ch: &str, m: &Args) -> Result {
        let check = ch.ends_with(".check");
        let start = ch.ends_with(".batch");
        let project = required_id(m, "projectId")?;
        let mut options = m.clone();
        let items = options
            .remove("items")
            .and_then(|v| {
                if let Value::Array(a) = v {
                    Some(a)
                } else {
                    None
                }
            })
            .filter(|v| (1..=200).contains(&v.len()))
            .ok_or_else(|| bad("请选择 1 至 200 个文件"))?;
        if start {
            reject_unknown(
                &options,
                &[
                    "projectId",
                    "mode",
                    "confirmed",
                    "translate",
                    "reparse",
                    "glossary",
                    "model",
                ],
                ch,
            )?;
            if !options.contains_key("mode") {
                return Err(bad("请选择 MinerU 接口"));
            }
            l.require_active(&project)?;
        } else {
            reject_unknown(&options, &["projectId"], ch)?;
        }
        let mut rows = Vec::new();
        let mut requests = Vec::new();
        let mut seen = HashSet::new();
        for item in items {
            let row = item.as_object().ok_or_else(|| bad("文件参数无效"))?;
            if start {
                reject_unknown(row, &["paperId", "revisionId", "documentId"], ch)?;
            } else {
                reject_unknown(row, &["paperId", "revisionId"], ch)?;
            }
            let paper = required_id(row, "paperId")?;
            let revision = if check && !row.contains_key("revisionId") {
                None
            } else {
                Some(required_id(row, "revisionId")?)
            };
            if !seen.insert((paper.clone(), revision.clone())) {
                return Err(bad("重复的 PDF 版本"));
            }
            if start {
                let mut merged = options.clone();
                merged.extend(row.clone());
                requests.push(Params::parse(&merged)?);
            } else if check {
                rows.push(
                    preview(l, &project, &paper, revision.as_deref()).unwrap_or_else(|_| {
                        json!({
                            "paperId":paper,"lite":false,"precision":false,"issue":"missing"
                        })
                    }),
                );
            } else {
                let job = status(l, &project, &paper, revision.as_deref().unwrap_or_default())
                    .unwrap_or(Value::Null);
                rows.push(json!({"paperId":paper,"revisionId":revision,"job":job}));
            }
        }
        if start {
            let mut pending = Vec::new();
            // Check first without the state lock. A bad file must not suppress
            // valid siblings or delay cancellation of already-running jobs.
            let validated = requests.iter().map(|p| verified(l, p)).collect::<Vec<_>>();
            let mut workers = self.generation.running.lock().map_err(db)?;
            for (p, verified) in requests.into_iter().zip(validated) {
                let mut row = json!({"paperId":p.paper_id,"revisionId":p.revision_id});
                match self.prepare_reading(l, p, verified) {
                    Ok((job, work)) => {
                        row["job"] = job;
                        pending.extend(work);
                    }
                    Err(e) => {
                        row["error"] = json!(match e.code() {
                            ErrorCode::InvalidArgument
                            | ErrorCode::Conflict
                            | ErrorCode::NotFound => e.message(),
                            _ => "无法启动阅读任务",
                        })
                    }
                }
                rows.push(row);
            }
            if !pending.is_empty() {
                self.launch_readings(l, pending, &mut workers, false)?;
            }
        }
        Ok(Value::Array(rows))
    }
}

// Avoid holding the publication lock during disk reads. An existing reading
// edition can be translated offline from MinerU, without a valid source file.
pub(super) fn verified(l: &Literature, p: &Params) -> Result<String> {
    l.require_active(&p.project_id)?;
    if !p.reparse
        && (p.document_id.is_some()
            || p.child(l, "document", &p.revision_id)?
                .is_some_and(|v| v["missing"] != true))
    {
        return Ok(String::new());
    }
    let source = p.file(l, &p.revision_id)?;
    check_pdf(l, &source, p.mode)?;
    Ok(text(&source, "hash").into())
}

pub(super) fn upload_data(l: &Literature, p: &Params, hash: &str) -> Result<Vec<u8>> {
    let source = p.file(l, &p.revision_id)?;
    if source["hash"] != hash || source["removed"] == true || source["kind"] != "pdf" {
        return Err(conflict("源 PDF 已改变"));
    }
    read_pdf(l, &source)
}
