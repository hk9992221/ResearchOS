//! Live attachment indexing and full rebuilds use the same versioned locators.
use super::{
    chunk::{chunk_id, hash_text, join_chunk_text},
    common::*,
    extract::{self, PaperSource},
    model::{paper_fulltext_doc_id, Chunk, IndexDoc, Locator},
    reading::translations,
    store::{self, Partition},
};

pub(super) fn versions(c: &Connection, project: &str) -> Result<Vec<(String, String)>> {
    rows(c,"SELECT a.paper_id,a.current_revision FROM paper_attachments a JOIN project_papers p ON p.paper_id=a.paper_id
    WHERE p.project_id=? AND a.removed_at IS NULL AND a.kind IN('document','translation')",[project],|r|Ok((r.get(0)?,r.get(1)?)))
}

impl Literature<'_> {
    pub(super) fn index_revision(&self, project: &str, paper: &str, id: &str) {
        let run = || -> Result<()> {
            let Some(doc) = self.revision_doc(project, paper, id)? else {
                return Ok(());
            };
            self.project_handle(project)?
                .with(|c| {
                    store::apply_doc(
                        c,
                        Partition::Project,
                        &doc,
                        if doc.no_text { "no_text" } else { "ok" },
                        &now_iso(),
                    )
                })
                .map_err(db)
        };
        // Publication succeeded. A later rebuild can retry a missing or unreadable text layer.
        if let Err(e) = run() {
            eprintln!("附件 {id} 索引失败：{}", e.message())
        }
    }
    pub(super) fn revision_doc(
        &self,
        project: &str,
        paper: &str,
        id: &str,
    ) -> Result<Option<IndexDoc>> {
        let file = self.attachment(project, paper, id)?;
        if file["removed"] == true || file["current"] != true || file["kind"] == "file" {
            return Ok(None);
        }
        let info = self.get_paper(project, paper)?;
        let updated_at = text(&file, "createdAt").to_string();
        if file["kind"] == "pdf" {
            let source = PaperSource {
                id: paper.into(),
                metadata: info["metadata"].to_string(),
                file_path: Some(text(&file, "path").to_string()),
                file_hash: Some(text(&file, "hash").to_string()),
                updated_at,
            };
            let mut parsed = extract::project_pdf_doc(&self.root()?, project, &source, Some(id));
            if let Some(problem) = parsed.problems.pop() {
                return Err(bad(problem.error));
            }
            return Ok(parsed.docs.pop());
        }
        let zh = (file["kind"] == "translation").then_some(id);
        let doc = if zh.is_some() {
            text(&file, "parentRevision")
        } else {
            id
        };
        let view = self.reading(project, paper, doc, zh)?;
        let translated = translations(&view);
        let doc_id = format!("{}:{id}", paper_fulltext_doc_id(paper));
        let mut chunks = Vec::new();
        for b in array(&view["document"], "blocks") {
            let block_id = text(b, "id");
            let body = if zh.is_some() {
                translated.get(block_id).copied().unwrap_or("")
            } else {
                text(b, "text")
            };
            if body.trim().is_empty() {
                continue;
            }
            let ordinal = chunks.len() as u32;
            let locator = Locator {
                revision_id: Some(text(&view["document"], "sourceRevision").to_string()),
                document_id: Some(doc.into()),
                translation_id: zh.map(str::to_owned),
                block_id: Some(block_id.into()),
                page_no: b["regions"][0]["pageNo"]
                    .as_u64()
                    .and_then(|n| n.try_into().ok()),
                ..Default::default()
            };
            chunks.push(Chunk {
                ordinal,
                doc_id: doc_id.clone(),
                chunk_id: chunk_id(&doc_id, ordinal),
                text: body.into(),
                content_hash: hash_text(body),
                locator,
            });
        }
        let title = text(&info, "title").to_string();
        Ok(Some(IndexDoc {
            doc_id,
            project_id: project.into(),
            source: "paper_fulltext",
            entity_type: "paper",
            entity_id: paper.into(),
            lang: extract::detect_lang(&join_chunk_text(&chunks)),
            updated_at,
            content_hash: hash_text(&format!("{}\u{0}{title}", text(&file, "hash"))),
            title,
            parser_version: "reading-v1",
            no_text: chunks.is_empty(),
            chunks,
        }))
    }
}
