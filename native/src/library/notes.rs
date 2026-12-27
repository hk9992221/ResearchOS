//! The knowledge domain owns Markdown, frontmatter, disk hashes and history.
use super::{
    common::*,
    extract,
    literature::{annotation_row, decode_fields},
    store::{self, Partition},
};
use crate::storage::clock::{format_timestamp, now_ms, parse_timestamp};
use crate::{
    contracts::{CommandOutcome, Payload},
    dispatch::DomainHandler,
    knowledge::KnowledgeHandler,
};

fn annotation(l: &Literature, p: &str, ch: &str, m: &Args, ctx: &RequestContext) -> Result {
    let id = required_id(m, "annotationId")?;
    let deleting = ch == "literature.annotations.delete";
    let mut keys = vec!["projectId", "annotationId"];
    if !deleting {
        keys.extend(["quote", "color", "noteId", "evidenceId", "comment"])
    }
    // These two fields are supplied only by a verified MCP write. Check the
    // selection and its revision in the same transaction as the mutation.
    let selection = if matches!(
        ctx.mcp_principal(),
        Some((
            _,
            "paper_annotation_update" | "paper_annotation_delete",
            false
        ))
    ) {
        keys.extend(["paperId", "expectedUpdatedAt"]);
        Some((
            required_id(m, "paperId")?,
            required_string(m, "expectedUpdatedAt")?,
        ))
    } else {
        None
    };
    reject_unknown(m, &keys, ch)?;
    for (k, kind) in [("noteId", "note"), ("evidenceId", "evidence")] {
        if let Some(value) = optional_string(m, k)? {
            l.validate_link(p, kind, &value)?
        }
    }
    l.write(p,|c|{
        let read=||c.query_row("SELECT id,paper_id,project_id,note_id,evidence_id,page_no,rects,quote,color,locator,created_at,updated_at,comment FROM paper_annotations WHERE id=? AND project_id=?",params![id,p],annotation_row).optional().map_err(db)?.ok_or_else(||absent("批注不存在"));
        let current=read()?;
        linked(c,p,text(&current,"paperId"))?;
        if let Some((paper,stamp))=&selection{
            if current["paperId"]!=*paper{return Err(absent("该文献没有此批注"))}
            if current["updatedAt"]!=*stamp{return Err(conflict("批注已更新"))}
        }
        if deleting{
            c.execute("DELETE FROM paper_annotations WHERE id=? AND project_id=?",params![id,p]).map_err(db)?;
            return Ok(json!({"deleted":true}))
        }
        let patch=|k:&str|if m.contains_key(k){optional_string(m,k)}else{Ok(current[k].as_str().map(str::to_owned))};
        let quote=patch("quote")?.ok_or_else(||bad("引用不可为空值"))?;
        if quote.chars().count()>20000{return Err(AppError::new(ErrorCode::LimitExceeded,"引用文本过长"))}
        if !text(&current["locator"],"fileHash").is_empty()&&current["quote"]!=quote{return Err(invalid("原文引用不可修改","quote"))}
        let previous=parse_timestamp(text(&current,"updatedAt")).unwrap_or_default();
        let next=format_timestamp(now_ms().max(previous.saturating_add(1)));
        let comment = super::reading::comment(m)?.unwrap_or_else(|| text(&current,"comment"));
        c.execute("UPDATE paper_annotations SET quote=?,color=?,note_id=?,evidence_id=?,updated_at=?,comment=? WHERE id=? AND project_id=?",
            params![quote,patch("color")?,patch("noteId")?,patch("evidenceId")?,next,comment,id,p]).map_err(db)?;
        read()
    })
}
fn index(l: &Literature, p: &str, value: &Value) -> Result<()> {
    let row = &value["note"];
    let id = text(row, "id");
    let body = format!(
        "{}\n{}",
        value["fields"],
        crate::knowledge::html::text(text(value, "bodyMd"))
    );
    let doc = extract::markdown_doc(
        &format!("note:{id}"),
        p,
        "paper_note",
        "note",
        id,
        text(row, "title"),
        &body,
        text(row, "updatedAt"),
    );
    l.project_handle(p)?
        .with(|c| store::apply_doc(c, Partition::Project, &doc, "ok", &now_iso()))
        .map_err(db)
}
pub(super) fn dispatch(h: &LibraryHandlers, ctx: &RequestContext, ch: &str, m: &Args) -> Result {
    let l = h.literature(super::workspace(ctx)?);
    let p = &required_id(m, "projectId")?;
    if ch.starts_with("literature.annotations.") {
        return annotation(&l, p, ch, m, ctx);
    }
    let notes = KnowledgeHandler::new(h.session.clone(), h.services.events.clone());
    let call =
        |channel: &str, value: Value| match notes.handle(ctx, channel, Payload::Value(value))? {
            CommandOutcome::Data(value) => Ok(value),
            CommandOutcome::Empty => Err(db("笔记操作未返回结果")),
        };
    if ch.starts_with("literature.overview.") {
        let old=l.project_handle(p)?.with_app(|c|c.query_row("SELECT id FROM notes WHERE kind='overview' AND deleted_at IS NULL ORDER BY created_at,id LIMIT 1",[],|r|r.get::<_,String>(0)).optional().map_err(db))?;
        if ch == "literature.overview.get" {
            reject_unknown(m, &["projectId"], ch)?;
            let Some(id) = old else {
                return Ok(Value::Null);
            };
            let target = json!({"projectId":p,"noteId":id});
            let note = call("notes.get", target.clone())?;
            let body = call("notes.body.get", target)?;
            let pattern = regex::Regex::new(r"ros://note/([a-f0-9-]{36})").map_err(db)?;
            let ids = l.project_handle(p)?.with_app(|c| {
                let mut result = Vec::new();
                let links = crate::knowledge::html::references(text(&body, "markdown"));
                for hit in pattern.captures_iter(&links) {
                    if c.query_row("SELECT 1 FROM notes WHERE id=?", [&hit[1]], |_| Ok(()))
                        .optional()
                        .map_err(db)?
                        .is_some()
                    {
                        result.push(hit[1].to_owned())
                    }
                }
                Ok(result)
            })?;
            return Ok(
                json!({"note":note,"markdown":body["markdown"],"bodyHash":body["hash"],"referencedNoteIds":ids}),
            );
        }
        reject_unknown(m, &["projectId", "markdown", "baseHash"], ch)?;
        l.require_active(p)?;
        let md = required_string(m, "markdown")?;
        let base = optional_string(m, "baseHash")?;
        if let Some(id) = old {
            let note = call("notes.get", json!({"projectId":p,"noteId":id}))?;
            let saved = call(
                "notes.saveBody",
                json!({"projectId":p,"noteId":id,"markdown":md,"baseHash":base.as_deref().unwrap_or(text(&note,"fileHash"))}),
            )?;
            return Ok(json!({"fileHash":saved["fileHash"],"savedAt":saved["savedAt"]}));
        }
        if base.is_some_and(|hash| !hash.is_empty()) {
            return Err(conflict("综述不存在，基准已失效"));
        }
        let note = call(
            "notes.create",
            json!({"projectId":p,"kind":"overview","bodyMd":md,"title":"文献综述"}),
        )?;
        return Ok(json!({"fileHash":note["fileHash"],"savedAt":note["updatedAt"]}));
    }
    l.require_active(p)?;
    let paper = required_id(m, "paperId")?;
    let old = l.paper_note(p, &paper)?;
    if !old["note"]["deletedAt"].is_null() {
        return Err(AppError::new(ErrorCode::EntityDeleted, "论文笔记已删除")
            .detail("noteId", old["note"]["id"].clone()));
    }
    let mut saved = None;
    match ch {
        "literature.paperNote.create" => {
            reject_unknown(m, &["projectId", "paperId"], ch)?;
            if !old.is_null() {
                return Err(conflict("该论文已有笔记").detail("noteId", old["note"]["id"].clone()));
            }
            let view = l.get_paper(p, &paper)?;
            let title = text(&view, "title").chars().take(196).collect::<String>();
            let title = if title.is_empty() {
                "文献笔记".to_string()
            } else {
                format!("《{title}》笔记")
            };
            let note = call(
                "notes.create",
                json!({"projectId":p,"kind":"paper_note","paperId":paper,"title":title}),
            )?;
            let id = text(&note, "id");
            let result=l.write(p,|c|{
                linked(c,p,&paper)?;
                c.execute("UPDATE notes SET meta_json=? WHERE id=?",params![json!({"paper_note":decode_fields("{}")}).to_string(),id]).map_err(db)?;
                c.execute("INSERT INTO entity_relations(id,src_type,src_id,relation,dst_type,dst_id,created_at) VALUES(?,'note',?,'references','paper',?,?) ON CONFLICT DO NOTHING",params![new_id(),id,paper,now_iso()]).map_err(db)?;
                Ok(())
            });
            if let Err(e) = result {
                let _ = call("notes.delete", json!({"projectId":p,"noteId":id}));
                return Err(e);
            }
        }
        "literature.paperNote.saveFields" => {
            reject_unknown(
                m,
                &[
                    "projectId",
                    "paperId",
                    "fields",
                    "title",
                    "expectedUpdatedAt",
                ],
                ch,
            )?;
            if old.is_null() {
                return Err(absent("论文笔记不存在"));
            }
            let fields = obj(arg(m, "fields")?, "fields")?;
            let keys = [
                "summary",
                "problem",
                "method",
                "contribution",
                "limitations",
                "understanding",
            ];
            reject_unknown(fields, &keys, "fields")?;
            for k in keys {
                required_string(fields, k)?;
            }
            let id = text(&old["note"], "id");
            let mut stamp = text(&old["note"], "updatedAt").to_string();
            if optional_string(m, "expectedUpdatedAt")?.is_some_and(|s| s != stamp) {
                return Err(conflict("论文笔记已变更").detail("currentUpdatedAt", stamp));
            }
            if let Some(title) = optional_string(m, "title")? {
                let new = call(
                    "notes.updateMeta",
                    json!({"projectId":p,"noteId":id,"expectedUpdatedAt":stamp,"patch":{"title":title}}),
                )?;
                stamp = text(&new, "updatedAt").into();
            }
            l.write(p,|c|{
                let next=format_timestamp(now_ms().max(parse_timestamp(&stamp).unwrap_or_default().saturating_add(1)));
                let count=c.execute("UPDATE notes SET meta_json=json_set(COALESCE(meta_json,'{}'),'$.paper_note',json(?)),updated_at=? WHERE id=? AND updated_at=? AND deleted_at IS NULL",params![Value::Object(fields.clone()).to_string(),next,id,stamp]).map_err(db)?;
                if count==0{return Err(conflict("论文笔记已变更"))}
                c.execute("INSERT INTO activities(id,event_type,entity_type,entity_id,payload,actor,created_at) VALUES(?,'note.updated','note',?,?,?,?)",params![new_id(),id,json!({"entity_type":"note","entity_id":id,"summary":"更新文献笔记字段","actor":ctx.actor()}).to_string(),ctx.actor(),next]).map_err(db)?;
                Ok(())
            })?;
        }
        "literature.paperNote.saveBody" => {
            reject_unknown(m, &["projectId", "paperId", "markdown", "baseHash"], ch)?;
            if old.is_null() {
                return Err(absent("论文笔记不存在"));
            }
            let result = call(
                "notes.saveBody",
                json!({"projectId":p,"noteId":old["note"]["id"],"markdown":required_string(m,"markdown")?,"baseHash":required_string(m,"baseHash")?}),
            )?;
            saved = Some(json!({"fileHash":result["fileHash"],"savedAt":result["savedAt"]}));
        }
        _ => return Err(bad("未注册的文献笔记操作")),
    }
    let result = l.paper_note(p, &paper)?;
    index(&l, p, &result)?;
    Ok(saved.unwrap_or(result))
}
