use super::*;
use crate::library::{literature::Literature, pdf, resource::WorkspaceFiles};
fn paper(v: &Value) -> Value {
    let metadata = parse(v["metadata"].as_str().map(str::to_owned));
    let title = v["title"]
        .as_str()
        .or(metadata["title"].as_str())
        .unwrap_or_default();
    let authors = v["authors"]
        .as_str()
        .or(metadata["authors"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            metadata["creators"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| {
                    let first = a["firstName"].as_str().unwrap_or("");
                    let last = a["lastName"].as_str().unwrap_or("");
                    match (first.is_empty(), last.is_empty()) {
                        (_, true) => a["name"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(first)
                            .to_owned(),
                        (true, false) => last.to_owned(),
                        _ => format!("{last}, {first}"),
                    }
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        });
    let year = v["year"]
        .as_i64()
        .or(metadata["year"].as_i64())
        .or_else(|| {
            metadata["date"]
                .as_str()?
                .split(|c: char| !c.is_ascii_digit())
                .find(|s| s.len() >= 4)?
                .get(..4)?
                .parse()
                .ok()
        });
    let broken = v["broken"]
        .as_bool()
        .unwrap_or(v["fileState"] != "ok" || !v["filePath"].is_string());
    let mut result = json!({"paper_id":v["id"],"title":title,"authors":authors,"year":year,"doi":v.get("doi").or(metadata.get("DOI")).or(metadata.get("doi")).filter(|v|*v!=""),
        "zotero_key":v["zoteroKey"],"library_id":v["zoteroLibraryId"],"file":{"path":v["filePath"],"exists":!broken && v["filePath"].is_string(),"hash":v["fileHash"],"bytes":v["fileSize"]},
        "imported_at":v["importedAt"],"created_at":v["importedAt"],"updated_at":v["updatedAt"],"linked_at":v["linkedAt"],"note_id":v["noteId"],
        "file_state":v["fileState"],"source_state":v["sourceState"],"broken":broken});
    for k in ["folderIds", "readingStatus", "tags", "versions"] {
        if let Some(value) = v.get(k) {
            result[snake(k)] = value.clone()
        }
    }
    result
}
fn global_paper(h: &Host, g: &WorkspaceId, id: &str) -> Result {
    let library = Literature {
        session: &h.session,
        workspace: g,
    };
    let mut v = library.require_paper(id)?;
    let root = h
        .session
        .root()
        .ok_or_else(|| missing("Workspace closed"))?;
    v["broken"] = json!(v["filePath"]
        .as_str()
        .map_or(true, |path| WorkspaceFiles::resolve(&root, path).is_err()));
    Ok(v)
}
fn papers(h: &Host, g: &WorkspaceId, p: &Value, call: &Invoke) -> Result {
    let start = p["cursor"]
        .as_str()
        .map(|s| s.parse::<u64>().map_err(|_| invalid("Invalid cursor")))
        .transpose()?
        .unwrap_or(0);
    let limit = p["limit"].as_u64().unwrap_or(50);
    if start > i32::MAX as u64 {
        return Err(invalid("Invalid cursor"));
    }
    let (items, total) = if p["projectId"].as_str().is_some_and(|s| !s.is_empty()) {
        let mut args = drop_keys(p, &["cursor", "importedAfter"]);
        args["offset"] = json!(start);
        args["limit"] = json!(limit);
        let v = call("literature.papers.list", args)?;
        (
            v["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(paper)
                .collect::<Vec<_>>(),
            v["total"].as_u64().unwrap_or(0),
        )
    } else {
        if drop_keys(p, &["projectId", "q", "importedAfter", "limit", "cursor"]) != json!({}) {
            return Err(invalid("Project required for these filters"));
        }
        let db = h.db(g)?;
        let (items, total) = with(&db, |c| {
            let mut q=c.prepare("SELECT id,count(*) OVER() FROM papers WHERE instr(lower(metadata),lower(?1))>0 AND (?2 IS NULL OR imported_at>=?2) ORDER BY imported_at DESC,id LIMIT ?3 OFFSET ?4")?;
            let mut it = q.query(params![
                p["q"].as_str().unwrap_or("").trim(),
                p["importedAfter"].as_str(),
                limit,
                start
            ])?;
            let mut keys = Vec::new();
            let mut count = 0u64;
            while let Some(r) = it.next()? {
                keys.push(r.get::<_, String>(0)?);
                count = r.get(1)?
            }
            Ok((keys, count))
        })?;
        (
            items
                .iter()
                .map(|id| global_paper(h, g, id).map(|v| paper(&v)))
                .collect::<Result<Vec<_>>>()?,
            total,
        )
    };
    let next = start + items.len() as u64;
    Ok(json!({"items":items,"total":total,"next_cursor":(total>next).then(||next.to_string())}))
}
fn detail(h: &Host, g: &WorkspaceId, id: &str) -> Result {
    let mut result = paper(&global_paper(h, g, id)?);
    let l = Literature {
        session: &h.session,
        workspace: g,
    };
    let mut projects = Vec::new();
    let mut notes = Vec::new();
    for project in h.session.projects(g, true).map_err(|e| to_app_error(&e))? {
        let pid = project.project_id;
        h.session
            .open_project(g, &pid)
            .map_err(|e| to_app_error(&e))?;
        let db = h
            .session
            .project_handle(g, &pid)
            .map_err(|e| to_app_error(&e))?;
        let linked = with(&db, |conn| {
            let linked = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_papers WHERE project_id=? AND paper_id=?)",
                params![pid, id],
                |row| row.get::<_, bool>(0),
            )?;
            if linked {
                let mut q=conn.prepare("SELECT id,title FROM notes WHERE kind='paper_note' AND paper_id=? AND deleted_at IS NULL ORDER BY id")?;
                let rows=q.query_map([id],|row|Ok(json!({"project_id":pid,"note_id":row.get::<_,String>(0)?,"title":row.get::<_,String>(1)?})))?;
                for row in rows {
                    notes.push(row?)
                }
            }
            Ok(linked)
        })?;
        if linked {
            let info = l.project_info(&pid)?;
            projects.push(json!({"project_id":pid,"name":info.name,"status":if info.archived{"archived"}else{"active"}}))
        }
    }
    result["projects"] = Value::Array(projects);
    result["notes"] = Value::Array(notes);
    Ok(result)
}
fn file_hash(path: &std::path::Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut hash = Sha256::new();
    let mut file = std::fs::File::open(path).map_err(internal)?;
    let mut buffer = [0u8; 32768];
    loop {
        let count = file.read(&mut buffer).map_err(internal)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count])
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
/// Lowercase and collapse whitespace while preserving code-point offsets into
/// the original reader text. Newlines between display lines consume no offset.
struct PageText {
    raw: Vec<char>,
    normalized: String,
    positions: Vec<(usize, usize, usize)>,
}
impl PageText {
    fn new(lines: &[String]) -> Self {
        use crate::library::chunk::is_cjk;
        let mut raw = Vec::new();
        let mut collapsed = Vec::<(char, usize, usize)>::new();
        for line in lines {
            for ch in line.chars().map(Some).chain(std::iter::once(None)) {
                let start = raw.len();
                if let Some(ch) = ch {
                    raw.push(ch)
                }
                let ch = ch.unwrap_or(' ');
                if ch.is_whitespace() {
                    if let Some((' ', _, end)) = collapsed.last_mut() {
                        *end = raw.len()
                    } else {
                        collapsed.push((' ', start, raw.len()))
                    }
                } else {
                    collapsed.push((ch, start, raw.len()))
                }
            }
        }
        let mut normalized = String::new();
        let mut positions = Vec::new();
        for (i, &(ch, start, end)) in collapsed.iter().enumerate() {
            if ch == ' '
                && i > 0
                && is_cjk(collapsed[i - 1].0)
                && collapsed.get(i + 1).is_some_and(|v| is_cjk(v.0))
            {
                continue;
            }
            for c in ch.to_lowercase() {
                positions.push((normalized.len(), start, end));
                normalized.push(c)
            }
        }
        Self {
            raw,
            normalized,
            positions,
        }
    }
    fn hits(&self, pattern: &regex::Regex) -> Vec<Value> {
        let mut items = Vec::new();
        let mut previous = None;
        for found in pattern.find_iter(&self.normalized) {
            let first = self.positions.partition_point(|m| m.0 < found.start());
            let last = self.positions.partition_point(|m| m.0 < found.end());
            if first >= last {
                continue;
            }
            let (start, end) = (self.positions[first].1, self.positions[last - 1].2);
            if start >= end || previous == Some((start, end)) {
                continue;
            }
            previous = Some((start, end));
            let quote = self.raw[start..end].iter().collect::<String>();
            let context = self.raw[start.saturating_sub(30)..self.raw.len().min(end + 45)]
                .iter()
                .collect::<String>();
            let context = context.split_whitespace().collect::<Vec<_>>().join(" ");
            items.push(json!({"char_start":start,"char_end":end,"quote":quote,"context":context}))
        }
        items
    }
}
fn pdf_text(h: &Host, g: &WorkspaceId, n: &str, p: &Value, call: &Invoke) -> Result {
    let target = take(p, &["paperId", "projectId"]);
    let record = call("literature.papers.get", target.clone())?;
    if record["fileState"] != "ok" || !record["fileHash"].is_string() {
        return Err(missing("Paper has no available PDF"));
    }
    let root = h
        .session
        .root()
        .ok_or_else(|| missing("Workspace closed"))?;
    let file = WorkspaceFiles::resolve(&root, required(&record, "filePath")?)?;
    if file.size > 256 * 1024 * 1024 {
        return Err(AppError::new(ErrorCode::LimitExceeded, "PDF too large"));
    }
    let data = std::fs::read(&file.absolute).map_err(internal)?;
    let hash = crate::storage::sha256::hex_digest(&data);
    if record["fileHash"] != hash || p.get("expectedFileHash").is_some_and(|v| *v != hash) {
        return Err(conflict("Paper file has changed"));
    }
    let find = n == "paper_pdf_find";
    let start = p[if find { "startPage" } else { "pageNo" }]
        .as_u64()
        .unwrap_or(1);
    let start = u32::try_from(start)
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid("Invalid page"))?;
    let count = if find {
        p["maxPages"].as_u64().unwrap_or(25).clamp(1, 100) as u32
    } else {
        1
    };
    let (page_count, pages) = pdf::reader_pages(&data, start, count)
        .map_err(|e| AppError::new(ErrorCode::ExternalUnavailable, e))?;
    h.session
        .ensure_generation(g)
        .map_err(|e| to_app_error(&e))?;
    let latest = call("literature.papers.get", target.clone())?;
    let current = WorkspaceFiles::resolve(&root, required(&latest, "filePath")?)?;
    if latest["fileHash"] != hash || file_hash(&current.absolute)? != hash {
        return Err(conflict("Paper file has changed"));
    }
    if find {
        let query = PageText::new(&[required(p, "q")?.to_string()]);
        let needle = query.normalized.trim();
        if needle.is_empty() {
            return Err(invalid("Empty query"));
        }
        let pattern = regex::Regex::new(&regex::escape(needle).replace(' ', " *"))
            .map_err(|e| invalid(e.to_string()))?;
        let pages=pages.into_iter().map(|page|{
            let Some(lines)=page.lines else{return json!({"page_no":page.number,"status":"failed","hits":[]})};
            let text=PageText::new(&lines);
            json!({"page_no":page.number,"status":if text.normalized.trim().is_empty(){"empty"}else{"readable"},"hits":text.hits(&pattern)})
        }).collect::<Vec<_>>();
        let next = start.saturating_add(count);
        return Ok(
            json!({"paper_id":p["paperId"],"file_hash":hash,"page_count":page_count,"pages":pages,"next_page":(next<=page_count).then_some(next)}),
        );
    }
    let lines = pages
        .first()
        .and_then(|page| page.lines.as_ref())
        .ok_or_else(|| invalid("PDF page unavailable"))?;
    let raw = PageText::new(lines).raw;
    let first = p["charStart"].as_u64().unwrap_or(0) as usize;
    let end = p["charEnd"].as_u64().unwrap_or(0) as usize;
    if first >= end || end > raw.len() || p["quote"] != raw[first..end].iter().collect::<String>() {
        return Err(conflict("Selected text no longer matches the PDF"));
    }
    let mut args = target;
    let mut annotation = take(p, &["pageNo", "quote", "color", "noteId", "evidenceId"]);
    annotation["rects"] = json!([]);
    annotation["locator"] = json!({"fileHash":hash,"charStart":first,"charEnd":end,"pageNo":start});
    args["annotation"] = annotation;
    Ok(json!({"annotation":call("literature.annotations.create",args)?}))
}

fn view(v: &Value) -> Value {
    if v.is_null() {
        return Value::Null;
    }
    let note = &v["note"];
    let body = v.get("bodyMd").unwrap_or(&v["markdown"]);
    let mut view = json!({"note_id":note["id"],"paper_id":note["paperId"],"title":note["title"],"fields":v["fields"],
        "body_hash":v["bodyHash"],"created_at":note["createdAt"],"updated_at":note["updatedAt"]});
    if let Some(text) = body
        .as_str()
        .filter(|s| crate::knowledge::html::source(s).is_some())
    {
        view["body_md"] = json!(crate::knowledge::html::preview(text));
        view["content_format"] = json!("html");
        view["is_projection"] = json!(true);
    } else {
        view["body_md"] = body.clone();
    }
    view
}
fn markdown_save(p: &Value, old: &Value) -> Result<()> {
    if old
        .get("bodyMd")
        .unwrap_or(&old["markdown"])
        .as_str()
        .and_then(crate::knowledge::html::source)
        .is_some()
    {
        return Err(conflict(
            "Use note_save_body to edit or convert an HTML page",
        ));
    }
    documents::check_markdown(p["bodyMd"].as_str().unwrap_or(""))
}
fn paper_note(n: &str, p: &Value, call: &Invoke) -> Result {
    if n == "paper_note_get" || n == "paper_note_create" {
        let out = call(
            if n == "paper_note_get" {
                "literature.paperNote.get"
            } else {
                "literature.paperNote.create"
            },
            p.clone(),
        )?;
        return Ok(json!({"note":view(&out)}));
    }
    let note = call("notes.get", take(p, &["projectId", "noteId"]))?;
    if note["kind"] != "paper_note" {
        return Err(invalid("A paper note is required"));
    }
    if p.get("expectedUpdatedAt")
        .is_some_and(|s| *s != note["updatedAt"])
    {
        return Err(conflict("Paper note has changed"));
    }
    let key = json!({"projectId":p["projectId"],"paperId":note["paperId"]});
    let old = call("literature.paperNote.get", key.clone())?;
    if old["note"]["id"] != p["noteId"]
        || p.get("expectedUpdatedAt")
            .is_some_and(|s| *s != old["note"]["updatedAt"])
    {
        return Err(conflict("Paper note has changed"));
    }
    let mut args = key.clone();
    if n == "paper_note_update" {
        args["fields"] = if let Some(fields) = p.get("fields") {
            let mut result = json!({});
            for key in [
                "summary",
                "problem",
                "method",
                "contribution",
                "limitations",
                "understanding",
            ] {
                result[key] = json!(fields[key].as_str().unwrap_or(""))
            }
            result
        } else {
            old["fields"].clone()
        };
        if let Some(title) = p.get("title") {
            args["title"] = title.clone()
        }
        args["expectedUpdatedAt"] = note["updatedAt"].clone();
        let v = call("literature.paperNote.saveFields", args)?;
        Ok(json!({"note":view(&v)}))
    } else {
        markdown_save(p, &old)?;
        args["baseHash"] = old["bodyHash"].clone();
        args["markdown"] = p["bodyMd"].clone();
        let saved = call("literature.paperNote.saveBody", args)?;
        let v = call("literature.paperNote.get", key)?;
        Ok(json!({"note":view(&v),"body_hash":saved["fileHash"]}))
    }
}
fn filtered(p: &Value, top: &[&str]) -> Value {
    let mut args = take(p, top);
    let filters = drop_keys(p, top);
    if args.get("paperIds").is_none() || filters != json!({}) {
        args["filters"] = filters
    }
    args
}
fn matrix(n: &str, p: &Value, call: &Invoke) -> Result {
    match n {
        "literature_matrix_configure" => call("literature.matrix.configure", p.clone()),
        "literature_matrix_get" => call(
            "literature.matrix.get",
            filtered(p, &["projectId", "paperIds"]),
        ),
        "literature_matrix_suggest" => call("literature.matrix.suggest", p.clone()),
        "literature_matrix_extract" => call("literature.matrix.extract", p.clone()),
        "literature_matrix_save" => Ok(json!({"cell":call("literature.matrix.save",p.clone())?})),
        "literature_matrix_freeze" => {
            let matrix = call(
                "literature.matrix.get",
                json!({"projectId":p["projectId"],"paperIds":[p["paperId"]]}),
            )?;
            let error = || conflict("Confirm the cell before using this source");
            let column = matrix["columns"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|v| v["id"] == p["columnId"])
                .ok_or_else(error)?;
            let cell = matrix["rows"][0]["cells"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|v| {
                    v["columnId"] == p["columnId"]
                        && v["confirmed"] == true
                        && v["missing"] != true
                        && v["value"] != ""
                })
                .ok_or_else(error)?;
            let id = format!("{}_{}", required(p, "paperId")?, required(p, "columnId")?);
            Ok(
                json!({"source":{"kind":"matrix","id":id,"paperId":p["paperId"],"columnId":p["columnId"],"excerpt":cell["value"],"version":cell["revision"]},"cell":cell,"column":column}),
            )
        }
        _ => Err(missing("Unknown matrix action")),
    }
}
pub(super) fn execute(h: &Host, g: &WorkspaceId, n: &str, p: &Value, call: &Invoke) -> Result {
    let pid = &p["projectId"];
    let paper_id = &p["paperId"];
    let project = || take(p, &["projectId"]);
    match n {
        "paper_list" => papers(h, g, p, call),
        "paper_get" => detail(h, g, required(p, "paperId")?),
        "paper_reconcile" => {
            let id = required(p, "paperId")?;
            let v = Literature {
                session: &h.session,
                workspace: g,
            }
            .diagnostic_paper(pid.as_str(), id)?;
            let file = h
                .session
                .root()
                .and_then(|root| WorkspaceFiles::resolve(&root, v["filePath"].as_str()?).ok());
            let hash = file.as_ref().and_then(|f| file_hash(&f.absolute).ok());
            Ok(
                json!({"report":{"paperId":paper_id,"fileExists":hash.is_some(),"hashMatches":hash.as_ref().is_some_and(|hash|v["fileHash"]==*hash),"actualHash":hash,"storedHash":v["fileHash"],"sourceState":v["sourceState"]}}),
            )
        }
        "paper_link" => {
            let old = call("literature.papers.get", p.clone());
            let v = call("literature.papers.link", p.clone())?;
            Ok(json!({"linked":true,"added":old.is_err(),"broken":v["broken"]}))
        }
        "paper_unlink" => Ok(remap(
            &call("literature.papers.unlink", p.clone())?,
            &[("detachedNoteIds", "detached_notes")],
        )),
        "paper_pdf_find" | "paper_annotation_create" => pdf_text(h, g, n, p, call),
        "paper_annotation_list" => {
            call("literature.papers.get", p.clone())?;
            Ok(json!({"annotations":call("literature.annotations.list",p.clone())?}))
        }
        "paper_annotation_update" => {
            Ok(json!({"annotation":call("literature.annotations.update",p.clone())?}))
        }
        "paper_annotation_delete" => call("literature.annotations.delete", p.clone()),
        "paper_import" => {
            let mut selection = drop_keys(p, &["projectId"]);
            selection["kind"] = json!("mcp");
            job(&call(
                "literature.import.start",
                json!({"projectId":pid,"selection":selection}),
            )?)
        }
        "paper_import_bibliography" => {
            let entries = call("literature.library.parseBib", take(p, &["format", "text"]))?;
            if !entries
                .as_array()
                .is_some_and(|e| (1..=2000).contains(&e.len()))
            {
                return Err(invalid("Expected 1–2000 bibliographic entries"));
            }
            let mut args = take(p, &["projectId", "folderId"]);
            args["entries"] = entries;
            call("literature.library.importEntries", args)
        }
        "paper_folder_list" => {
            let rows = call("literature.folders.list", p.clone())?;
            let folders = rows
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| remap(&output(row), &[("id", "folder_id")]))
                .collect::<Vec<_>>();
            Ok(json!({"folders":folders}))
        }
        "paper_folder_create" | "paper_folder_update" => {
            let mut args = remap(p, &[("folderId", "id")]);
            let cmd = if n == "paper_folder_create" {
                if args.get("parentId").is_none() {
                    args["parentId"] = Value::Null
                }
                "literature.folders.create"
            } else {
                if !(args.get("name").is_some() || args.get("parentId").is_some()) {
                    return Err(invalid("Folder name or parent required"));
                }
                "literature.folders.update"
            };
            let v = call(cmd, args)?;
            Ok(json!({"folder":remap(&output(&v),&[("id","folder_id")])}))
        }
        "paper_folder_delete" => call("literature.folders.delete", remap(p, &[("folderId", "id")])),
        "paper_folder_file" => call("literature.folders.file", p.clone()),
        "paper_folder_import" => {
            let v = call("literature.folders.import", p.clone())?;
            if v.is_null() {
                return Err(AppError::new(
                    ErrorCode::Interrupted,
                    "Folder selection cancelled",
                ));
            }
            job(&v)
        }
        "paper_refresh_metadata" => job(&call("literature.sync.refreshMetadata", p.clone())?),
        "paper_sync_apply" => {
            let v = call(
                "literature.sync.apply",
                json!({"projectId":pid,"decisions":[{"paperId":paper_id,"action":"overwrite","expectedNewHash":p["expectedNewHash"]}]}),
            )?;
            if v["applied"] != 1
                || v["conflicted"].as_array().is_some_and(|v| !v.is_empty())
                || v["failures"].as_array().is_some_and(|v| !v.is_empty())
            {
                return Err(conflict("Paper changed after approval"));
            }
            Ok(v)
        }
        "paper_organization" if p["view"] == "duplicates" => {
            let rows = call("literature.library.duplicates", project())?;
            let groups = rows
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| {
                    let papers = v["papers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|row| json!({"paper_id":row["id"],"title":row["title"]}))
                        .collect::<Vec<_>>();
                    json!({"reason":v["reason"],"papers":papers})
                })
                .collect::<Vec<_>>();
            Ok(json!({"groups":groups}))
        }
        "paper_organization" => Ok(output(&call("literature.library.organization", project())?)),
        "paper_organize" => call(
            "literature.library.organize",
            patch(p, &["projectId", "paperIds"]),
        ),
        "paper_versions" if (p["action"] == "merge") != p["paperIds"].is_array() => Err(invalid(
            "paper_ids must be supplied only when merging versions",
        )),
        "paper_versions" if p["action"] == "merge" => call(
            "literature.library.merge",
            json!({"projectId":pid,"primaryId":p["primaryId"],"otherIds":p["paperIds"]}),
        ),
        "paper_versions" => call(
            "literature.library.unmerge",
            json!({"projectId":pid,"paperId":p["primaryId"]}),
        ),
        "paper_smart_create" => call(
            "literature.library.saveSmart",
            filtered(p, &["projectId", "name"]),
        ),
        "paper_save_bibtex" | "paper_export_bibtex" => {
            let v = call(
                "literature.papers.bibtex",
                filtered(p, &["projectId", "paperIds"]),
            )?;
            if n == "paper_export_bibtex" {
                return Ok(remap(&output(&v), &[("content", "bibtex")]));
            }
            let saved = v["count"] != 0
                && call(
                    "app.saveTextFile",
                    json!({"title":"保存 BibTeX","defaultPath":"references.bib","filters":[{"name":"BibTeX","extensions":["bib"]}],"content":v["content"]}),
                )?["canceled"]
                    == false;
            Ok(json!({"saved":saved,"count":v["count"],"incomplete":v["incomplete"]}))
        }
        "paper_note_get" | "paper_note_create" | "paper_note_update" | "paper_note_save_body" => {
            paper_note(n, p, call)
        }
        "literature_overview_get" | "literature_overview_update" => {
            if n == "literature_overview_update" {
                let old = call("literature.overview.get", project())?;
                markdown_save(p, &old)?;
                let mut save = remap(p, &[("bodyMd", "markdown"), ("expectedHash", "baseHash")]);
                if save.get("baseHash").is_none() {
                    save["baseHash"] = json!(old["bodyHash"].as_str().unwrap_or_default());
                }
                call("literature.overview.save", save)?;
            }
            Ok(json!({"overview":view(&call("literature.overview.get",project())?)}))
        }
        "literature_overview_comparison" => {
            let mut args = filtered(p, &["projectId", "paperIds", "offset", "limit"]);
            if p.get("offset").is_none() {
                args["offset"] = json!(0)
            }
            if p.get("limit").is_none() {
                args["limit"] = json!(50)
            }
            call("literature.overview.comparison", args)
        }
        "literature_subscription_create" => call("literature.library.subscribe", p.clone()),
        "literature_subscription_delete" => call(
            "literature.library.unsubscribe",
            remap(p, &[("subscriptionId", "id")]),
        ),
        "literature_subscription_list" => {
            Ok(json!({"subscriptions":call("literature.library.subscriptions",p.clone())?}))
        }
        "literature_subscription_refresh" => Ok(
            json!({"subscription":call("literature.library.refreshFeed",remap(p,&[("subscriptionId","id")]))?}),
        ),
        "literature_subscription_results" => {
            Ok(json!({"results":call("literature.library.subscriptionResults",p.clone())?}))
        }
        "literature_subscription_seen" => call("literature.library.subscriptionSeen", p.clone()),
        "literature_subscription_state" => call("literature.library.subscriptionState", p.clone()),
        _ => matrix(n, p, call),
    }
}

pub(super) fn sync_view(v: Value) -> Result {
    let rows = v["items"]
        .as_array()
        .ok_or_else(|| internal("Invalid sync report"))?;
    let items=rows.iter().map(|item|json!({
        "paper_id":item["paperId"],"state":if item["missing"]==true{"missing"}else if !item["error"].is_null(){"error"}else if item["changed"]==true{"changed"}else{"unchanged"},
        "changed":item["changed"],"old_hash":item["localHash"],"new_hash":item["sourceHash"],
        "upstream_path":null,"local_size":item["localSize"],"source_size":item["sourceSize"],"warnings":item["warnings"]
    })).collect::<Vec<_>>();
    let errors = rows
        .iter()
        .filter(|r| !r["error"].is_null())
        .map(|r| json!({"paper_id":r["paperId"],"message":r["error"]}))
        .collect::<Vec<_>>();
    Ok(
        json!({"items":items,"checked":v["checked"],"source":v["source"],"checked_at":v["checkedAt"],"errors":errors}),
    )
}
pub(super) fn report_view(v: &Value) -> Value {
    if let Some(updated) = v["updated"].as_array() {
        return json!({"updated":updated.len(),"missing":v["missing"],"failed":v["failed"],"refreshed_at":v["refreshedAt"]});
    }
    let Some(items) = v["outcomes"].as_array() else {
        return v.clone();
    };
    let mut result = json!({"imported":[],"reused":[],"skipped":[],"unsatisfied":[],"failed":[],
        "counts":{"imported":v["imported"],"linked":v["reused"],"skipped":v["skipped"],"failed":v["failed"]}});
    for (key, out) in [
        ("rootFolderId", "root_folder_id"),
        ("folderCount", "folder_count"),
    ] {
        if let Some(value) = v.get(key).filter(|v| !v.is_null()) {
            result[out] = value.clone()
        }
    }
    for row in items {
        let status = row["status"].as_str().unwrap_or("");
        let key = &row["key"];
        let mut push = |field: &str, entry: Value| {
            if let Some(rows) = result[field].as_array_mut() {
                rows.push(entry)
            }
        };
        match status {
            "imported" | "reused" => push(status, json!({"key":key,"paper_id":row["paperId"]})),
            "skipped" | "needs_attachment" => {
                push("skipped", json!({"key":key,"status":status}));
                if status == "needs_attachment" {
                    push("unsatisfied", json!({"key":key}));
                }
            }
            "failed" => push("failed", json!({"key":key,"error":row["error"]})),
            _ => {}
        }
    }
    result
}
pub(super) fn folder_impact(p: &Value, call: &Invoke) -> Result {
    call(
        "literature.folders.list",
        json!({"projectId":p["projectId"],"previewDeleteId":p["folderId"]}),
    )
}
