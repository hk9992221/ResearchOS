//! Structured reading versions and text anchors refer to immutable project revisions.
use super::common::*;
use std::collections::{HashMap, HashSet};

fn malformed() -> AppError {
    bad("无效的阅读版本或选区")
}
fn check(valid: bool) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err(malformed())
    }
}
fn key(s: &str) -> bool {
    !s.is_empty() && s.encode_utf16().count() <= 128
}
fn bounded(v: &Value, n: usize) -> bool {
    v.as_str().is_some_and(|s| s.encode_utf16().count() <= n)
}
fn image(v: &Value) -> bool {
    let Some(s) = v.as_str() else { return false };
    let Some((mime, data)) = s.split_once(',') else {
        return false;
    };
    s.len() <= 16_000_000
        && matches!(
            mime,
            "data:image/png;base64" | "data:image/jpeg;base64" | "data:image/webp;base64"
        )
        && !data.is_empty()
        && data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

pub(crate) fn validate_document(data: &Value, source_revision: &str) -> Result<()> {
    check(
        data["version"] == 1
            && key(source_revision)
            && data["sourceRevision"] == source_revision
            && bounded(&data["parser"], 256),
    )?;
    let blocks = array(data, "blocks");
    check((1..=100000).contains(&blocks.len()))?;
    let mut seen = HashSet::new();
    for b in blocks {
        let id = text(b, "id");
        check(
            key(id)
                && seen.insert(id)
                && matches!(
                    text(b, "kind"),
                    "heading" | "text" | "figure" | "table" | "formula" | "reference"
                )
                && bounded(&b["text"], 1_000_000)
                && b.get("image").is_none_or(image)
                && b.get("level")
                    .is_none_or(|v| matches!(v.as_u64(), Some(1..=6))),
        )?;
        let regions = b["regions"].as_array().ok_or_else(malformed)?;
        check(regions.len() <= 1000)?;
        for r in regions {
            check(
                r["pageNo"].as_u64().is_some_and(|n| n > 0)
                    && r.get("rotation")
                        .is_none_or(|v| matches!(v.as_u64(), Some(0..=359)))
                    && r.get("rect").is_none_or(|rect| {
                        ["x", "y", "width", "height"]
                            .iter()
                            .all(|&k| rect[k].as_f64().is_some_and(|n| (0.0..=1.0).contains(&n)))
                    }),
            )?;
        }
    }
    Ok(())
}
pub(crate) fn validate_translation(
    data: &Value,
    document_id: &str,
    document: &Value,
) -> Result<()> {
    check(
        data["version"] == 1
            && key(document_id)
            && data["documentId"] == document_id
            && data["language"] == "zh-CN"
            && data["model"].is_string()
            && data.get("glossary").is_none_or(Value::is_string),
    )?;
    let entries = data["entries"].as_array().ok_or_else(malformed)?;
    let mut ids: HashSet<_> = array(document, "blocks")
        .iter()
        .map(|b| text(b, "id"))
        .collect();
    check(
        entries.len() <= ids.len()
            && entries.iter().all(|e| {
                ids.remove(text(e, "blockId"))
                    && key(text(e, "sourceHash"))
                    && bounded(&e["text"], 1_000_000)
                    && matches!(text(e, "status"), "done" | "failed")
            }),
    )
}

pub(super) fn translations(view: &Value) -> HashMap<&str, &str> {
    array(&view["translation"], "entries")
        .iter()
        .filter(|e| e["status"] == "done")
        .map(|e| (text(e, "blockId"), text(e, "text")))
        .collect()
}

// Browser ranges are UTF-16 code units. Never trust a quote or page supplied by a plugin.
fn selected(view: &Value, loc: &Value, quote: &str) -> Result<Value> {
    let blocks = array(&view["document"], "blocks");
    let m = obj(loc, "locator")?;
    reject_unknown(
        m,
        &[
            "documentId",
            "translationId",
            "blockId",
            "endBlockId",
            "language",
            "charStart",
            "charEnd",
            "pageNo",
        ],
        "locator",
    )?;
    let block = text(loc, "blockId");
    let end = optional_string(m, "endBlockId")?;
    let first = blocks
        .iter()
        .position(|b| b["id"] == block)
        .ok_or_else(malformed)?;
    let last = blocks
        .iter()
        .position(|b| b["id"] == end.as_deref().unwrap_or(block))
        .ok_or_else(malformed)?;
    let start = loc["charStart"].as_u64().ok_or_else(malformed)? as usize;
    let stop = loc["charEnd"].as_u64().ok_or_else(malformed)? as usize;
    let zh = view.get("translation").is_some();
    check(
        last >= first
            && !quote.trim().is_empty()
            && quote.encode_utf16().count() <= 20000
            && loc["language"] == if zh { "zh-CN" } else { "source" },
    )?;
    let translated = translations(view);
    let mut units = Vec::new();
    for (i, b) in blocks.iter().enumerate().take(last + 1).skip(first) {
        let s = if zh {
            translated.get(text(b, "id")).copied().unwrap_or("")
        } else if matches!(text(b, "kind"), "formula" | "table") {
            ""
        } else {
            text(b, "text")
        };
        if s.is_empty() {
            check(i != first && i != last)?;
            continue;
        }
        let part: Vec<_> = s.encode_utf16().collect();
        let a = if i == first { start } else { 0 };
        let z = if i == last { stop } else { part.len() };
        if i != first {
            units.push(10)
        }
        units.extend_from_slice(part.get(a..z).ok_or_else(malformed)?);
        check(units.len() <= 20000)?;
    }
    check(units.into_iter().eq(quote.encode_utf16()))?;
    let mut position = json!({"documentId":loc["documentId"],"blockId":block,"language":loc["language"],"charStart":start,"charEnd":stop});
    if zh {
        position["translationId"] = loc["translationId"].clone()
    }
    if first != last {
        position["endBlockId"] = json!(end)
    }
    if let Some(n) = blocks[first]["regions"][0]["pageNo"].as_u64() {
        position["pageNo"] = json!(n)
    }
    Ok(position)
}

impl Literature<'_> {
    fn read_json(&self, p: &str, paper: &str, id: &str, file: &Value) -> Result<Value> {
        check(
            file["size"]
                .as_u64()
                .is_some_and(|n| n <= 192 * 1024 * 1024),
        )?;
        let path = self.attachment_path(p, paper, id)?;
        serde_json::from_slice(&std::fs::read(path).map_err(db)?).map_err(|_| malformed())
    }
    pub(super) fn reading(
        &self,
        p: &str,
        paper: &str,
        doc: &str,
        translation: Option<&str>,
    ) -> Result<Value> {
        let d = self.attachment(p, paper, doc)?;
        check(d["kind"] == "document")?;
        let source = text(&d, "parentRevision");
        check(self.attachment(p, paper, source)?["kind"] == "pdf")?;
        let document = self.read_json(p, paper, doc, &d)?;
        validate_document(&document, source)?;
        let mut view = Value::Object(Map::new());
        if let Some(id) = translation {
            let t = self.attachment(p, paper, id)?;
            check(t["kind"] == "translation" && t["parentRevision"] == doc)?;
            let version = self.read_json(p, paper, id, &t)?;
            validate_translation(&version, doc, &document)?;
            view["translation"] = version;
        }
        view["document"] = document;
        Ok(view)
    }
    pub(super) fn reading_command(&self, ch: &str, m: &Args) -> Result {
        let p = &required_id(m, "projectId")?;
        let paper = &required_id(m, "paperId")?;
        match ch {
            "literature.reading.load" => {
                reject_unknown(
                    m,
                    &["projectId", "paperId", "documentId", "translationId"],
                    ch,
                )?;
                self.reading(
                    p,
                    paper,
                    &required_id(m, "documentId")?,
                    optional_string(m, "translationId")?.as_deref(),
                )
            }
            "literature.reading.anchors" => {
                reject_unknown(m, &["projectId", "paperId"], ch)?;
                self.project_handle(p)?.with_app(|c| {
                    linked(c, p, paper)?;
                    rows(
                        c,
                        "SELECT id,locator,quote,created_at FROM paper_anchors
                         WHERE paper_id=? ORDER BY created_at DESC",
                        [paper],
                        |r| {
                            let raw = r.get::<_, String>(1)?;
                            Ok(json!({
                                "id":r.get::<_,String>(0)?,
                                "locator":serde_json::from_str::<Value>(&raw).unwrap_or_default(),
                                "quote":r.get::<_,String>(2)?,
                                "createdAt":r.get::<_,String>(3)?
                            }))
                        },
                    )
                    .map(Value::Array)
                })
            }
            "literature.reading.mark" => {
                reject_unknown(m, &["projectId", "paperId", "locator", "quote"], ch)?;
                self.require_active(p)?;
                let loc = arg(m, "locator")?;
                let fields = obj(loc, "locator")?;
                let doc = required_id(fields, "documentId")?;
                let translation = optional_string(fields, "translationId")?;
                let view = self.reading(p, paper, &doc, translation.as_deref())?;
                let quote = arg(m, "quote")?.as_str().ok_or_else(malformed)?;
                let position = selected(&view, loc, quote)?;
                let data = position.to_string();
                self.write(p,|c| {
                    linked(c,p,paper)?;
                    let existing=c.query_row(
                        "SELECT id,created_at FROM paper_anchors WHERE paper_id=? AND locator=? AND quote=?",
                        params![paper,data,quote], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))
                    ).optional().map_err(db)?;
                    let (id,time)=if let Some(pair)=existing {pair} else {
                        let id=new_id();
                        let time=now_iso();
                        let revision=translation.as_deref().unwrap_or(&doc);
                        c.execute(
                            "INSERT INTO paper_anchors(id,paper_id,revision_id,locator,quote,created_at)
                             VALUES(?,?,?,?,?,?)",params![id,paper,revision,data,quote,time]
                        ).map_err(db)?;
                        (id,time)
                    };
                    Ok(json!({"id":id,"createdAt":time,"locator":position,"quote":quote}))
                })
            }
            _ => Err(bad("未知阅读请求")),
        }
    }
}
