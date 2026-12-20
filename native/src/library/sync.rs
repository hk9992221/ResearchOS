//! A confirmation applies only to hashes captured in this workspace generation.
use super::{
    common::*,
    transfer::{self, Progress},
    zotero::{self, Reader},
};
use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Reports(HashMap<(WorkspaceId, String), (Instant, Vec<Value>)>);
const TTL: Duration = Duration::from_secs(1800);
fn scope(l: &Literature, p: &str, m: &Args, check_file: bool) -> Result<Vec<Value>> {
    let explicit = m.contains_key("paperIds");
    let mut papers = if explicit {
        ids(m, "paperIds")?
    } else {
        Vec::new()
    };
    if !p.is_empty() {
        let handle = l.project_handle(p)?;
        if papers.is_empty() {
            papers=handle.with_app(|c|rows(c,"SELECT paper_id FROM project_papers WHERE project_id=? ORDER BY linked_at,paper_id",[p],|r|r.get::<_,String>(0)))?;
        } else {
            handle.with_app(|c| {
                for id in &papers {
                    linked(c, p, id).map_err(|_| conflict("文献尚未关联到该项目"))?;
                }
                Ok(())
            })?;
        }
    } else if papers.is_empty() {
        return Err(bad("请选择项目或文献"));
    }
    let mut result = Vec::new();
    for id in papers {
        let row = match if p.is_empty() && check_file {
            l.diagnostic_paper(None, &id)
        } else if p.is_empty() {
            l.require_paper(&id)
        } else {
            l.get_paper(p, &id)
        } {
            Err(e) if !explicit && e.code() == ErrorCode::NotFound => continue,
            other => other?,
        };
        if row["zoteroLibraryId"] != "local" {
            result.push(row)
        }
    }
    Ok(result)
}
fn source(reader: &Reader, row: &Value) -> Result<PathBuf> {
    zotero::personal(text(row, "zoteroLibraryId"))?;
    let list = reader.attachments(text(row, "zoteroKey"))?;
    let key = text(row, "attachmentKey");
    let chosen = if key.is_empty() && list.len() == 1 {
        list.first()
    } else {
        list.iter().find(|a| a.key == key)
    };
    chosen
        .ok_or_else(|| absent("无唯一匹配的 PDF 附件"))?
        .path
        .clone()
        .ok_or_else(|| external("无法解析 Zotero 附件"))
}
pub(super) fn check(h: &LibraryHandlers, l: &Literature, p: &str, m: &Args) -> Result {
    let r = Reader::open(h)?;
    r.require()?;
    let mut items = Vec::new();
    for row in scope(l, p, m, true)? {
        let local = transfer::local(l, &row).and_then(|path| transfer::fingerprint(&path));
        let remote = source(&r, &row).and_then(|path| transfer::fingerprint(&path));
        let metadata = if row["metadata"].is_object() {
            row["metadata"].clone()
        } else {
            serde_json::from_str(text(&row, "metadata")).unwrap_or_default()
        };
        let mut warnings = Vec::new();
        let missing = remote
            .as_ref()
            .is_err_and(|e| e.code() == ErrorCode::NotFound);
        if remote.is_err() {
            warnings.push(if missing {
                "no_pdf_attachment"
            } else {
                "source_unavailable"
            })
        }
        if local.is_err() {
            warnings.push("local_file_missing")
        }
        items.push(json!({"paperId":row["id"],"title":metadata["title"],"zoteroKey":row["zoteroKey"],
            "revisionId":row["revisionId"],"localHash":local.as_ref().ok().map(|v|&v.0),"localSize":local.as_ref().ok().map(|v|v.1),
            "sourceHash":remote.as_ref().ok().map(|v|&v.0),"sourceSize":remote.as_ref().ok().map(|v|v.1),
            "error":remote.as_ref().err().filter(|_|!missing).map(|e|e.message()),"missing":missing||local.is_err(),
            "changed":local.is_err()||remote.is_err()||local.as_ref().ok()!=remote.as_ref().ok(),"warnings":warnings}));
    }
    let mut store = h.reports.lock().map_err(db)?;
    store
        .0
        .retain(|(w, _), (t, _)| w == l.workspace && t.elapsed() < TTL);
    store.0.insert(
        (l.workspace.clone(), p.into()),
        (Instant::now(), items.clone()),
    );
    Ok(json!({"checked":items.len(),"items":items,"source":r.mode(),"checkedAt":now_iso()}))
}
fn notify(l: &Literature, id: &str, event: &str, label: &str, actor: &str) {
    if let Ok(projects) = l.session.projects(l.workspace, true) {
        for project in projects {
            let p = &project.project_id;
            if let Ok(handle) = l.project_handle(p) {
                let _ = handle.with_app(|c| {
                    if linked(c, p, id).is_ok() {
                        activity_as(c, event, id, label, actor)?;
                    }
                    Ok(())
                });
            }
        }
    }
}
pub(super) fn apply(h: &LibraryHandlers, l: &Literature, p: &str, m: &Args, actor: &str) -> Result {
    l.require_active(p)?;
    let decisions = values(m, "decisions")?
        .iter()
        .map(|v| {
            let d = obj(v, "decision")?;
            reject_unknown(d, &["paperId", "action", "expectedNewHash"], "decision")?;
            let action = required_string(d, "action")?;
            if !matches!(action.as_str(), "overwrite" | "skip") {
                return Err(bad("未知的同步决定"));
            }
            let approved = d
                .get("expectedNewHash")
                .map(|_| required_string(d, "expectedNewHash"))
                .transpose()?;
            Ok((required_id(d, "paperId")?, action, approved))
        })
        .collect::<Result<Vec<_>>>()?;
    let _guard = h.transfer_lock.lock().map_err(db)?;
    let items = h
        .reports
        .lock()
        .map_err(db)?
        .0
        .get(&(l.workspace.clone(), p.into()))
        .filter(|(t, _)| t.elapsed() < TTL)
        .map(|(_, v)| v.clone())
        .ok_or_else(|| conflict("请先检查同步差异"))?;
    let r = Reader::open(h)?;
    r.require()?;
    let (mut applied, mut skipped, mut conflicts, mut failures) = (0, 0, Vec::new(), Vec::new());
    for (id, action, approved) in decisions {
        if action == "skip" {
            skipped += 1;
            continue;
        }
        let replace = || -> Result<()> {
            let item = items
                .iter()
                .find(|v| v["paperId"] == id)
                .ok_or_else(|| absent("同步报告中没有该文献"))?;
            let expected = item["sourceHash"]
                .as_str()
                .ok_or_else(|| external("上游 PDF 不可用"))?;
            if approved.as_deref().is_some_and(|hash| hash != expected) {
                return Err(conflict("来源文件已变化，请重新确认"));
            }
            let old_hash = item["localHash"]
                .as_str()
                .ok_or_else(|| absent("缺少本地副本，请重新导入"))?;
            l.require_active(p)?;
            l.project_handle(p)?.with_app(|c| linked(c, p, &id))?;
            let primary = l
                .attachments(p, &id, false)?
                .into_iter()
                .find(|a| a["primary"] == true)
                .ok_or_else(|| conflict("未设置主 PDF"))?;
            let revision = text(&primary, "revisionId");
            let row = l.get_paper(p, &id)?;
            let local = transfer::local(l, &row).and_then(|path| transfer::fingerprint(&path));
            if item["revisionId"].as_str().unwrap_or(&id) != revision
                || row["revisionId"] != revision
                || !local.is_ok_and(|(hash, _)| hash == old_hash)
            {
                return Err(conflict("工作区副本已变更"));
            }
            let src = source(&r, &row)?;
            l.import_pdf(
                p,
                &id,
                &src,
                super::attachments::PdfSource {
                    hash: expected,
                    key: row["attachmentKey"].as_str(),
                    previous: Some(&primary),
                },
            )?;
            l.write(p, |c| {
                activity_as(
                    c,
                    "paper.overwrite_confirmed",
                    &id,
                    "确认覆盖 PDF 副本",
                    actor,
                )
            })
        };
        match replace() {
            Ok(()) => applied += 1,
            Err(e) if e.code() == ErrorCode::Conflict => conflicts.push(id),
            Err(e) => failures.push(json!({"paperId":id,"error":e.message()})),
        }
    }
    Ok(json!({"applied":applied,"skipped":skipped,"conflicted":conflicts,"failures":failures}))
}
pub(super) fn refresh(
    l: &Literature,
    p: &str,
    m: &Args,
    reader: &Reader,
    progress: &Progress,
    actor: &str,
) -> Result {
    let papers = scope(l, p, m, false)?;
    let (mut updated, mut missing, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for (i, row) in papers.iter().enumerate() {
        let id = text(row, "id");
        progress(i, papers.len(), id)?;
        let run = || -> Result<bool> {
            zotero::personal(text(row, "zoteroLibraryId"))?;
            let meta = match reader.item(text(row, "zoteroKey")) {
                Ok(v) => Some(v.to_string()),
                Err(e) if e.code() == ErrorCode::NotFound => None,
                Err(e) => return Err(e),
            };
            if !p.is_empty() {
                l.require_active(p)?;
            }
            l.global()?.with_app(|c|{
                c.execute("UPDATE papers SET metadata=COALESCE(?,metadata),source_state=?,updated_at=? WHERE id=?",params![meta,if meta.is_some(){"ok"}else{"missing"},now_iso(),id]).map_err(db)?;
                Ok(())
            })?;
            if meta.is_some() {
                notify(l, id, "paper.metadata_updated", "更新文献元数据", actor);
                transfer::index(l, id)?;
            }
            Ok(meta.is_some())
        };
        match run() {
            Ok(true) => updated.push(id),
            Ok(false) => missing.push(id),
            Err(e) => failed.push(json!({"paperId":id,"error":e.message()})),
        }
    }
    Ok(json!({"updated":updated,"missing":missing,"failed":failed,"refreshedAt":now_iso()}))
}
