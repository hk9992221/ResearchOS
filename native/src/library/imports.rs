use super::{
    common::*,
    folders,
    transfer::{self, Progress},
    zotero::{self, Reader},
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::Path,
};

pub(super) struct Selection {
    parent: Option<String>,
    items: Vec<String>,
    collections: Vec<String>,
    preserve: bool,
    sub: bool,
    choices: HashMap<String, String>,
}
fn choice(choices: &mut HashMap<String, String>, item: &str, key: &str) -> Result<()> {
    choices.insert(zotero::key(item)?.to_owned(), zotero::key(key)?.to_owned());
    Ok(())
}
pub(super) fn validate(l: &Literature, p: &str, m: &Args, allow_mcp: bool) -> Result<Selection> {
    let kind = required_string(m, "kind")?;
    if kind == "mcp" && !allow_mcp {
        return Err(AppError::new(ErrorCode::Forbidden, "仅限 MCP 导入任务"));
    }
    if kind != "mcp" || m.contains_key("libraryId") {
        zotero::personal(&required_string(m, "libraryId")?)?;
    }
    let parent = optional_string(m, "folderId")?;
    if let Some(parent) = &parent {
        l.project_handle(p)?
            .with_app(|c| folders::require(c, parent))?;
    }
    let mut choices = HashMap::new();
    let array = |name: &str| {
        m.get(name)
            .map(|v| super::string_array(v, name))
            .transpose()
            .map(Option::unwrap_or_default)
    };
    let (items, collections) = match kind.as_str() {
        "items" => {
            reject_unknown(
                m,
                &["kind", "folderId", "itemKeys", "libraryId"],
                "selection",
            )?;
            (array("itemKeys")?, vec![])
        }
        "collection" => {
            reject_unknown(
                m,
                &[
                    "kind",
                    "folderId",
                    "collectionKey",
                    "includeSubcollections",
                    "libraryId",
                ],
                "selection",
            )?;
            (vec![], vec![required_string(m, "collectionKey")?])
        }
        "mcp" => {
            reject_unknown(
                m,
                &[
                    "kind",
                    "libraryId",
                    "folderId",
                    "itemKeys",
                    "collectionKeys",
                    "attachmentChoices",
                    "preserveFolders",
                    "includeSubcollections",
                    "copyPdfs",
                ],
                "selection",
            )?;
            if !flag(m, "copyPdfs", true)? {
                return Err(bad("导入必须复制 PDF"));
            }
            if let Some(v) = m.get("attachmentChoices") {
                if let Some(list) = v.as_array() {
                    for v in list {
                        let pair = obj(v, "attachmentChoices")?;
                        // MCP preserves the original keys inside attachment_choices.
                        let (item, attachment) = if pair.contains_key("item_key") {
                            ("item_key", "attachment_key")
                        } else {
                            ("itemKey", "attachmentKey")
                        };
                        reject_unknown(pair, &[item, attachment], "attachmentChoices")?;
                        choice(
                            &mut choices,
                            &required_string(pair, item)?,
                            &required_string(pair, attachment)?,
                        )?;
                    }
                } else {
                    for (item, attachment) in obj(v, "attachmentChoices")? {
                        choice(
                            &mut choices,
                            item,
                            attachment
                                .as_str()
                                .ok_or_else(|| bad("附件选择必须是字符串"))?,
                        )?;
                    }
                }
            }
            (array("itemKeys")?, array("collectionKeys")?)
        }
        _ => return Err(invalid("未知的导入方式", "selection")),
    };
    if items.is_empty() && collections.is_empty() {
        return Err(bad("请先选择条目或分类"));
    }
    for k in items.iter().chain(&collections) {
        zotero::key(k)?;
    }
    Ok(Selection {
        parent,
        items,
        collections,
        preserve: flag(m, "preserveFolders", true)?,
        sub: flag(m, "includeSubcollections", false)?,
        choices,
    })
}
fn outcome(
    lib: &str,
    k: &str,
    id: Option<&str>,
    status: &str,
    warnings: &[Value],
    error: Option<&str>,
) -> Value {
    json!({"libraryId":lib,"key":k,"paperId":id,"status":status,"warnings":warnings,"error":error})
}
fn report(outcomes: Vec<Value>, count: usize, first: Option<String>) -> Value {
    let n = |status: &str| {
        outcomes
            .iter()
            .filter(|item| item["status"] == status)
            .count()
    };
    let mut result = json!({"state":"succeeded","progress":100,"outcomes":outcomes,"imported":n("imported"),"reused":n("reused"),"failed":n("failed"),"skipped":n("skipped")+n("needs_attachment"),"warnings":[],"error":null});
    if let Some(id) = first {
        result["rootFolderId"] = json!(id);
        result["folderCount"] = json!(count)
    }
    result
}
fn existing(l: &Literature, lib: &str, k: &str) -> Result<Option<Value>> {
    let sql = if lib == "local" {
        "SELECT id FROM papers WHERE file_hash=? ORDER BY (zotero_library_id='local') DESC,imported_at,id LIMIT 1"
    } else {
        "SELECT id FROM papers WHERE zotero_library_id IN ('0','1','') AND zotero_key=? ORDER BY (zotero_library_id='0') DESC,imported_at,id LIMIT 1"
    };
    let id = l.global()?.with_app(|c| {
        c.query_row(sql, [k], |r| r.get::<_, String>(0))
            .optional()
            .map_err(db)
    })?;
    id.map(|id| l.require_paper(&id)).transpose()
}
pub(super) fn attach(
    l: &Literature,
    p: &str,
    id: &str,
    folders: &[String],
    fresh: bool,
    actor: &str,
) -> Result<(bool, bool)> {
    let result = l.link(p, id, folders, actor);
    if fresh && result.is_err() {
        let removed = l
            .global()?
            .with_app(|c| c.execute("DELETE FROM papers WHERE id=?", [id]).map_err(db))?;
        if removed > 0 {
            let file = l.root()?.join(format!("library/papers/{id}/source.pdf"));
            if file.is_file() {
                fs::remove_file(file).map_err(db)?;
            }
        }
    }
    result
}
struct Source<'a> {
    library: &'a str,
    key: &'a str,
    attachment: Option<&'a str>,
    file: Option<&'a Path>,
    metadata: &'a Value,
    old: Option<&'a Value>,
    warnings: &'a [Value],
}
fn save(l: &Literature, p: &str, folders: &[String], actor: &str, src: Source) -> Result {
    let Source {
        library,
        key,
        attachment,
        file,
        metadata,
        old,
        warnings,
    } = src;
    let id = old
        .map(|row| text(row, "id").to_string())
        .unwrap_or_else(new_id);
    let fresh = old.is_none();
    let fingerprint = file.map(transfer::fingerprint).transpose()?;
    if library == "local" && fingerprint.as_ref().is_some_and(|(hash, _)| hash != key) {
        return Err(conflict("本地 PDF 已变更"));
    }
    if fresh {
        if file.is_none() {
            return Err(external("无法解析 PDF 附件"));
        }
        let now = now_iso();
        l.global()?.with_app(|c|{
            c.execute("INSERT INTO papers(id,zotero_library_id,zotero_key,metadata,imported_at,updated_at) VALUES(?,?,?,?,?,?)",
            params![id,library,key,metadata.to_string(),now,now]).map_err(db)?;
            Ok(())
        })?;
    }
    let (linked, filed) = attach(l, p, &id, folders, fresh, actor)?;
    if fresh {
        transfer::index(l, &id)?
    }
    let mut attached = false;
    if let (Some(path), Some((hash, _))) = (file, fingerprint) {
        let files = l.attachments(p, &id, false)?;
        let primary = files.iter().find(|f| f["primary"] == true);
        // Existing readable editions can only be replaced by a confirmed sync.
        if primary.is_none() || primary.is_some_and(|f| f["missing"] == true && f["hash"] == hash) {
            l.import_pdf(
                p,
                &id,
                path,
                super::attachments::PdfSource {
                    hash: &hash,
                    key: attachment,
                    previous: primary,
                },
            )?;
            attached = true;
        }
    }
    Ok(outcome(
        library,
        key,
        Some(&id),
        if fresh {
            "imported"
        } else if linked || filed || attached {
            "reused"
        } else {
            "skipped"
        },
        warnings,
        None,
    ))
}
pub(super) fn zotero(
    l: &Literature,
    p: &str,
    r: &Reader,
    selection: &Selection,
    mark: Option<&Progress>,
    actor: &str,
) -> Result {
    r.require()?;
    let parent = &selection.parent;
    let mut folders = Vec::new();
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    let mut seen = HashSet::new();
    let mut memberships = HashMap::<String, Vec<String>>::new();
    if !selection.collections.is_empty() {
        let collections = r.collections()?;
        let by_key: HashMap<_, _> = collections.iter().map(|v| (text(v, "key"), v)).collect();
        let selected: HashSet<_> = selection.collections.iter().map(String::as_str).collect();
        // Expand ancestors before descendants, even when the user selected a child first.
        let mut roots = Vec::new();
        for key in &selection.collections {
            let mut current = by_key
                .get(key.as_str())
                .ok_or_else(|| absent("所选 Zotero 分类已不存在"))?;
            let mut trail = HashSet::new();
            let mut nested = false;
            while selection.preserve {
                let parent = text(current, "parentKey");
                if parent.is_empty() || !trail.insert(parent) {
                    break;
                }
                if selected.contains(parent) {
                    nested = true;
                    break;
                }
                if !selection.sub {
                    break;
                }
                let Some(ancestor) = by_key.get(parent) else {
                    break;
                };
                current = ancestor;
            }
            if !nested {
                roots.push(key)
            }
        }
        let mut visited = HashSet::new();
        // A final pass covers malformed cycles with no root.
        for root in roots.into_iter().chain(&selection.collections) {
            let mut todo = VecDeque::from([(root.clone(), None::<String>)]);
            while let Some((key, ancestor)) = todo.pop_front() {
                if !visited.insert(key.clone()) {
                    continue;
                }
                let current = by_key
                    .get(key.as_str())
                    .ok_or_else(|| absent("所选 Zotero 分类已不存在"))?;
                if selection.preserve {
                    folders.push((key.clone(), ancestor, text(current, "name").to_string()));
                }
                for child in collections.iter().filter(|v| v["parentKey"] == key) {
                    let child = text(child, "key");
                    if selection.sub || selection.preserve && selected.contains(child) {
                        todo.push_back((child.into(), Some(key.clone())))
                    }
                }
                let mut offset = 0;
                loop {
                    if let Some(progress) = mark {
                        progress(0, 1, &key)?;
                    }
                    let (page, total) = r.page(&key, "", offset, 100)?;
                    if page.is_empty() {
                        break;
                    }
                    offset += page.len();
                    for item in page {
                        let id = text(&item, "key").to_string();
                        if selection.preserve {
                            memberships.entry(id.clone()).or_default().push(key.clone());
                        }
                        if seen.insert(id) {
                            entries.push(item)
                        }
                    }
                    if offset >= total {
                        break;
                    }
                }
            }
        }
    }
    for k in &selection.items {
        if !seen.insert(k.clone()) {
            continue;
        }
        if let Some(progress) = mark {
            progress(0, 1, k)?;
        }
        match r.item(k) {
            Ok(item) => entries.push(item),
            Err(e) => errors.push(json!({"key":k,"message":e.message()})),
        }
    }
    let mut created = HashMap::<String, String>::new();
    if mark.is_some() && !folders.is_empty() {
        l.write(p, |c| {
            for (key, ancestor, name) in &folders {
                let parent = ancestor
                    .as_ref()
                    .and_then(|a| created.get(a))
                    .or(parent.as_ref());
                let folder = folders::ensure(c, parent.map(String::as_str), name, true)?;
                created.insert(key.clone(), folder);
            }
            Ok(())
        })?;
    }
    let mut out = Vec::new();
    for (i, meta) in entries.iter().enumerate() {
        let k = text(meta, "key");
        if let Some(progress) = mark {
            progress(i, entries.len(), k)?;
        }
        let process = || -> Result {
            let old = existing(l, "0", k)?;
            let attachments = r.attachments(k)?;
            let attachment = if let Some(chosen) = selection.choices.get(k) {
                Some(
                    attachments
                        .iter()
                        .find(|a| a.key == *chosen)
                        .ok_or_else(|| absent("指定的 PDF 附件不存在"))?,
                )
            } else {
                (attachments.len() == 1).then(|| &attachments[0])
            };
            let path = attachment.and_then(|a| a.path.as_deref());
            let scoped = old
                .as_ref()
                .and_then(|row| l.get_paper(p, text(row, "id")).ok());
            let file = scoped.as_ref().and_then(|row| transfer::local(l, row).ok());
            let mut warnings = Vec::new();
            if scoped.is_some() && file.is_none() {
                warnings.push(json!("local_file_missing"))
            }
            if attachment.is_some() && path.is_none() {
                warnings.push(json!("attachment_unresolved"))
            }
            if let (Some(row), Some(path)) = (&scoped, path) {
                if transfer::fingerprint(path).is_ok_and(|(hash, _)| hash != text(row, "fileHash"))
                {
                    warnings.push(json!("source_hash_differs"))
                }
            }
            if mark.is_none() {
                return Ok(
                    json!({"libraryId":"0","key":k,"title":meta["title"],"creators":zotero::creators(meta),"year":zotero::year(meta),"alreadyImported":scoped.is_some(),"pdfFound":file.is_some()||!attachments.is_empty(),"attachmentKey":attachment.map(|a|&a.key),"warnings":warnings}),
                );
            }
            if attachment.is_none() {
                warnings.push(json!(if attachments.is_empty() {
                    "no_pdf_attachment"
                } else {
                    "multiple_pdf_attachments"
                }));
                if file.is_none() {
                    return Ok(outcome(
                        "0",
                        k,
                        None,
                        if attachments.is_empty() {
                            "skipped"
                        } else {
                            "needs_attachment"
                        },
                        &warnings,
                        None,
                    ));
                }
            }
            let ids = memberships
                .get(k)
                .map(|keys| {
                    keys.iter()
                        .filter_map(|key| created.get(key))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|| parent.iter().cloned().collect());
            save(
                l,
                p,
                &ids,
                actor,
                Source {
                    library: "0",
                    key: k,
                    attachment: attachment.map(|a| a.key.as_str()),
                    file: path,
                    metadata: meta,
                    old: old.as_ref(),
                    warnings: &warnings,
                },
            )
        };
        match process() {
            Ok(item) => out.push(item),
            Err(e) => errors.push(json!({"key":k,"message":e.message()})),
        }
    }
    if mark.is_none() {
        let mut preview = json!({"importable":out.iter().filter(|v|v["pdfFound"]==true&&v["alreadyImported"]==false).count(),"alreadyPresent":out.iter().filter(|v|v["alreadyImported"]==true).count(),"missingPdf":out.iter().filter(|v|v["pdfFound"]==false).count(),"entries":out,"errors":errors});
        if !folders.is_empty() {
            preview["folderCount"] = json!(folders.len());
        }
        return Ok(preview);
    }
    for e in errors {
        out.push(outcome(
            "0",
            text(&e, "key"),
            None,
            "failed",
            &[],
            Some(text(&e, "message")),
        ))
    }
    Ok(report(
        out,
        folders.len(),
        folders
            .first()
            .and_then(|(k, _, _)| created.get(k).cloned()),
    ))
}
pub(super) fn directory(
    l: &Literature,
    p: &str,
    root: &Path,
    parent: Option<String>,
    mark: &Progress,
    actor: &str,
) -> Result {
    let managed = l.root()?.canonicalize().map_err(db)?.join("library/papers");
    if root.starts_with(&managed) {
        return Err(bad("不能导入工作区管理的 PDF 目录"));
    }
    let mut queue = VecDeque::from([(root.to_path_buf(), parent)]);
    let mut first = None;
    let mut count = 0;
    let mut files = Vec::new();
    let mut out = Vec::new();
    while let Some((dir, parent)) = queue.pop_front() {
        mark(0, 1, "扫描目录")?;
        if dir.canonicalize().map_err(db)? != dir || dir.starts_with(&managed) {
            continue;
        }
        let name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| bad("目录名无效"))?;
        let entries = fs::read_dir(&dir).map_err(db)?;
        let folder = l.write(p, |c| folders::ensure(c, parent.as_deref(), name, true))?;
        if first.is_none() {
            first = Some(folder.clone())
        }
        count += 1;
        for entry in entries {
            let entry = entry.map_err(db)?;
            let kind = entry.file_type().map_err(db)?;
            let path = entry.path();
            if kind.is_dir() {
                queue.push_back((path, Some(folder.clone())))
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("pdf"))
            {
                files.push((path, folder.clone()))
            }
        }
    }
    for (i, (file, folder)) in files.iter().enumerate() {
        let name = file.strip_prefix(root).map_err(db)?.to_string_lossy();
        mark(i, files.len(), &name)?;
        let run = || -> Result {
            if file.canonicalize().map_err(db)? != *file {
                return Err(bad("只支持普通 PDF 文件"));
            }
            let (hash, _) = transfer::fingerprint(file)?;
            let old = existing(l, "local", &hash)?;
            let metadata = json!({"title":file.file_stem().unwrap_or_default().to_string_lossy(),"itemType":"document"});
            save(
                l,
                p,
                std::slice::from_ref(folder),
                actor,
                Source {
                    library: "local",
                    key: &hash,
                    attachment: None,
                    file: Some(file),
                    metadata: &metadata,
                    old: old.as_ref(),
                    warnings: &[],
                },
            )
        };
        let mut item = run()
            .unwrap_or_else(|e| outcome("local", &name, None, "failed", &[], Some(e.message())));
        item["key"] = json!(name);
        out.push(item);
    }
    Ok(report(out, count, first))
}

pub(super) fn watch_file(l: &Literature, p: &str, file: &Path) -> Result<()> {
    if file.canonicalize().map_err(db)? != file {
        return Err(bad("不接受链接文件"));
    }
    let (hash, _) = transfer::fingerprint(file)?;
    let old = existing(l, "local", &hash)?;
    let folder = l.write(p, |c| folders::ensure(c, None, "Inbox", true))?;
    let meta = json!({"title":file.file_stem().unwrap_or_default().to_string_lossy(),"itemType":"document"});
    save(
        l,
        p,
        &[folder],
        "user",
        Source {
            library: "local",
            key: &hash,
            attachment: None,
            file: Some(file),
            metadata: &meta,
            old: old.as_ref(),
            warnings: &[],
        },
    )?;
    Ok(())
}
