use super::bundle::{self, Check};
use super::*;
struct Inventory {
    project: Value,
    files: BTreeMap<String, u64>,
    papers: Vec<Value>,
    note_digests: BTreeMap<String, String>,
    missing: Vec<Value>,
    warnings: Vec<Value>,
}
impl Inventory {
    fn messages(&self) -> Vec<String> {
        self.warnings
            .iter()
            .map(|w| format!("{}: {}", text(w, "code"), text(w, "path")))
            .collect()
    }
    fn issue(&mut self, kind: &str, key: &str, path: &str) {
        self.missing
            .push(json!({"kind":kind,"ref":key,"recorded_path":path}))
    }
    fn warn(&mut self, code: &str, path: &str) {
        self.warnings.push(json!({"code":code,"path":path}))
    }
    fn add(&mut self, root: &Path, relative: &str, kind: &str, key: &str) -> Option<u64> {
        let file = root.join(relative);
        if ensure(root, &file).is_err() || bundle::portable(relative).is_err() {
            self.warn("path_rejected", relative)
        } else if let Ok(meta) = file.metadata() {
            if meta.is_file() {
                self.files
                    .insert(format!("workspace/{relative}"), meta.len());
                return Some(meta.len());
            }
        }
        self.issue(kind, key, relative);
        None
    }
    fn notes(
        &mut self,
        root: &Path,
        pid: &str,
        db: &Connection,
        check: Check,
    ) -> Result<(Vec<String>, papers::Selection)> {
        let mut stmt = db
            .prepare("SELECT id,file_path FROM notes ORDER BY id")
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(sql)?;
        for row in rows {
            check()?;
            let (id, path) = row.map_err(sql)?;
            safe_id(&id)?;
            if !path.starts_with(&format!("projects/{pid}/notes/")) || !path.ends_with(".md") {
                self.warn("path_rejected", &path);
                self.issue("note_md", &id, &path)
            } else {
                self.add(root, &path, "note_md", &id);
            }
            let base = format!("projects/{pid}/attachments/{id}");
            let folder = root.join(&base);
            if ensure(root, &folder).is_err() {
                self.warn("symlink_skipped", &base);
                continue;
            }
            if !folder.is_dir() {
                self.warn("attachment_dir_missing", &format!("workspace/{base}"));
                continue;
            }
            let (files, skipped) = bundle::walk(&folder, check, true)?;
            for (name, bytes) in files {
                self.files.insert(format!("workspace/{base}/{name}"), bytes);
            }
            for name in skipped {
                self.warn("symlink_skipped", &format!("workspace/{base}/{name}"))
            }
        }
        let selection = papers::Selection::collect(db, root, pid, &self.files, check)?;
        let mut linked = db
            .prepare(
                "SELECT paper_id FROM project_papers WHERE project_id=?1
             UNION SELECT dst_id FROM entity_relations WHERE dst_type='paper'
               AND NOT EXISTS (SELECT 1 FROM project_papers WHERE project_id=?1)
               AND NOT EXISTS (SELECT 1 FROM paper_sources WHERE paper_id=dst_id)
             ORDER BY 1",
            )
            .map_err(sql)?;
        let result = linked
            .query_map([pid], |r| r.get(0))
            .map_err(sql)?
            .collect::<std::result::Result<_, _>>()
            .map_err(sql)?;
        Ok((result, selection))
    }
    fn papers(
        &mut self,
        global: &DbHandle,
        ids: &[String],
        managed: &HashSet<String>,
        root: &Path,
        check: Check,
    ) -> Result<()> {
        for id in ids {
            check()?;
            safe_id(id)?;
            let row = locked(global, |db| {
                db.query_row("SELECT zotero_key,metadata,file_path,file_hash,file_size,file_state,zotero_library_id FROM papers WHERE id=?",[id],|row|{
 let raw=row.get::<_,String>(1)?;
 Ok(json!({"id":id,"zotero_key":row.get::<_,String>(0)?,"metadata":serde_json::from_str::<Value>(&raw).unwrap_or(json!({})),"recorded":row.get::<_,Option<String>>(2)?,"file_hash":row.get::<_,Option<String>>(3)?.unwrap_or_default(),"file_size":row.get::<_,Option<u64>>(4)?.unwrap_or_default(),"state":row.get::<_,String>(5)?,"zotero_library_id":row.get::<_,String>(6)?}))
 }).optional().map_err(sql)
            })?;
            let path = format!("library/papers/{id}/source.pdf");
            let mut p = row.unwrap_or_else(
                || json!({"id":id,"zotero_key":"","metadata":{},"file_hash":"","file_size":0}),
            );
            // A project source, even one with no primary, overrides the global
            // PDF. Never include another project's fallback bytes or digest.
            if managed.contains(id) {
                p["file_size"] = json!(0);
                p["file_hash"] = json!("");
                p["source_pdf"] = json!("");
                p["missing"] = json!(false);
                p.as_object_mut().unwrap().remove("recorded");
                p.as_object_mut().unwrap().remove("state");
                self.papers.push(p);
                continue;
            }
            let recorded = text(&p, "recorded");
            let bytes = if p["state"] == "ok" && (recorded.is_empty() || recorded == path) {
                self.add(root, &path, "paper_pdf", id)
            } else {
                if !recorded.is_empty() && recorded != path {
                    self.warn("path_rejected", recorded)
                }
                self.issue("paper_pdf", id, &path);
                None
            };
            p["missing"] = json!(bytes.is_none());
            p["source_pdf"] = json!("");
            if let Some(bytes) = bytes {
                p["file_size"] = json!(bytes);
                p["source_pdf"] = json!(format!("workspace/{path}"))
            }
            p.as_object_mut().unwrap().remove("recorded");
            p.as_object_mut().unwrap().remove("state");
            self.papers.push(p);
        }
        Ok(())
    }
}
fn base(name: &str, pid: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            out.push(ch)
        } else if !out.ends_with('-') {
            out.push('-')
        }
    }
    let short = out
        .trim_matches(['_', '-'])
        .chars()
        .take(80)
        .collect::<String>();
    let name = short.trim_matches(['_', '-']);
    if name.is_empty() {
        format!("project-{}", pid.chars().take(8).collect::<String>())
    } else if bundle::portable(name).is_err() {
        format!("_{name}")
    } else {
        name.to_owned()
    }
}
fn destination(root: &Path, v: &Value, name: &str, pid: &str) -> Result<(String, PathBuf)> {
    let dest = if v.get("destDir").is_some() {
        PathBuf::from(required(v, "destDir")?)
    } else {
        root.join("exports")
    };
    absolute(&dest)?;
    if v.get("destDir").is_none() {
        fs::create_dir_all(&dest).map_err(io)?;
    }
    if !dest.is_dir() {
        return Err(invalid("请选择已有的导出目录").detail("field", "destDir"));
    }
    let real = dest.canonicalize().map_err(io)?;
    for sub in ["projects", "library"] {
        let folder = root.join(sub);
        if dest.starts_with(&folder)
            || folder.exists() && real.starts_with(folder.canonicalize().map_err(io)?)
        {
            return Err(invalid("不能写入工作区数据目录"));
        }
    }
    let ext = match required(v, "format")? {
        "folder" => "",
        "zip" => ".zip",
        "tar.gz" => ".tar.gz",
        _ => return Err(invalid("format")),
    };
    let stem = base(name, pid);
    let mut probe = tempfile::NamedTempFile::new_in(&dest).map_err(io)?;
    probe.write_all(b"probe").map_err(io)?;
    probe.close().map_err(io)?;
    for index in 1..=100 {
        let candidate = if index == 1 {
            stem.clone()
        } else {
            format!("{stem}-{index}")
        };
        let target = dest.join(format!("{candidate}{ext}"));
        if fs::symlink_metadata(&target).is_err() {
            return Ok((candidate, target));
        }
    }
    Err(conflict("无法选择空闲的项目包名称"))
}
fn inventory(
    core: &Core,
    workspace: &WorkspaceId,
    pid: &str,
    staged: Option<&Path>,
    check: Check,
) -> Result<Inventory> {
    safe_id(pid)?;
    let root = core.root(workspace)?;
    let global = core.global(workspace)?;
    let project = locked(&global, |db| {
        db.query_row("SELECT id,name,summary,goals,status,created_at FROM projects WHERE id=?",[pid],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"summary":r.get::<_,String>(2)?,"goals":r.get::<_,String>(3)?,"status":r.get::<_,String>(4)?,"created_at":r.get::<_,String>(5)?}))).optional().map_err(sql)?.ok_or_else(||not_found("project"))
    })?;
    let mut inventory = Inventory {
        project,
        files: BTreeMap::new(),
        papers: vec![],
        note_digests: BTreeMap::new(),
        warnings: vec![],
        missing: vec![],
    };
    core.session
        .open_project(workspace, pid)
        .map_err(|e| to_app_error(&e))?;
    let local = core
        .session
        .project_handle(workspace, pid)
        .map_err(|e| to_app_error(&e))?;
    let db_rel = format!("workspace/projects/{pid}/project.db");
    let (ids, selection) = if let Some(dir) = staged {
        let snapshot = dir.join(&db_rel);
        fs::create_dir_all(snapshot.parent().ok_or_else(integrity)?).map_err(io)?;
        locked(&local, |db| {
            db.execute("VACUUM INTO ?", [snapshot.to_string_lossy().as_ref()])
                .map_err(sql)?;
            Ok(())
        })?;
        backup::sanitize_copy(&snapshot, DatabaseKind::Project)?;
        let copy = storage::open_for_write(&snapshot, DatabaseKind::Project)
            .map_err(|e| to_app_error(&e))?;
        let (ids, selection) = inventory.notes(&root, pid, &copy, check)?;
        selection.prune(&copy, pid)?;
        drop(copy);
        backup::verify_database(&snapshot, DatabaseKind::Project)?;
        inventory
            .files
            .insert(db_rel, snapshot.metadata().map_err(io)?.len());
        (ids, selection)
    } else {
        inventory
            .files
            .insert(db_rel, local.path().metadata().map_err(io)?.len());
        locked(&local, |db| inventory.notes(&root, pid, db, check))?
    };
    for (name, (bytes, hash)) in selection.objects {
        check()?;
        let path = root.join(name.strip_prefix("workspace/").ok_or_else(integrity)?);
        ensure(&root, &path)?;
        if !path.is_file() || path.metadata().map_err(io)?.len() != bytes {
            return Err(integrity());
        }
        // The job hashes each file while copying it. A standalone plan still
        // verifies the source before declaring the attachments available.
        if staged.is_none()
            && bundle::stream(
                fs::File::open(&path).map_err(io)?,
                std::io::sink(),
                bytes,
                check,
            )?
            .1 != hash
        {
            return Err(integrity());
        }
        inventory.files.insert(name, bytes);
    }
    inventory.note_digests = selection.notes;
    inventory.papers(&global, &ids, &selection.sources, &root, check)?;
    inventory.files.insert(
        "meta/project.json".into(),
        encode(&inventory.project)?.len() as u64,
    );
    inventory.files.insert(
        "meta/papers.json".into(),
        encode(&json!(inventory.papers))?.len() as u64,
    );
    Ok(inventory)
}
pub(super) fn plan(core: &Core, workspace: &WorkspaceId, v: &Value) -> Result {
    let pid = required(v, "projectId")?;
    let data = inventory(core, workspace, pid, None, &|| core.check(workspace))?;
    let (_, path) = destination(&core.root(workspace)?, v, text(&data.project, "name"), pid)?;
    let bytes = data.files.values().copied().sum::<u64>();
    let space = free(
        path.parent().ok_or_else(integrity)?,
        bytes.saturating_mul(105) / 100,
    )?;
    let files = data
        .files
        .iter()
        .map(|(path, bytes)| json!({"relativePath":path,"bytes":bytes,"sha256":null}))
        .collect::<Vec<_>>();
    let missing = data
        .missing
        .iter()
        .map(|x| format!("{}: {}", text(x, "kind"), text(x, "ref")))
        .collect::<Vec<_>>();
    Ok(
        json!({"planId":id(),"projectId":pid,"projectName":data.project["name"],"format":v["format"],"destination":path,"freeBytes":space,"requiredBytes":bytes,"files":files,"missing":missing,"warnings":data.messages()}),
    )
}
fn audit_export(
    core: &Core,
    ctx: &JobRunContext,
    p: &Plan,
    pid: &str,
    summary: String,
) -> Result<()> {
    let project = core
        .session
        .project_handle(&p.workspace, pid)
        .map_err(|e| to_app_error(&e))?;
    let actor = match ctx.payload().get("actor").and_then(Value::as_str) {
        Some("mcp") => "mcp",
        _ => "user",
    };
    let data = json!({"summary":summary,"entity_type":"project","entity_id":pid,"actor":actor});
    locked(&project, |db| {
        db.execute(
            "INSERT INTO activities(id,event_type,entity_type,entity_id,payload,actor,created_at)
             VALUES(?,'project.exported','project',?,?,?,?)",
            params![id(), pid, data.to_string(), actor, now()],
        )
        .map_err(sql)?;
        Ok(())
    })?;
    let event = json!({"projectId":pid,"entityType":"project","entityId":pid,"op":"updated"});
    if let Ok(event) = AppEvent::new("entity.changed", event.as_object().unwrap().clone()) {
        core.events.emit(&event)
    }
    Ok(())
}

pub(super) fn run(core: &Core, ctx: &JobRunContext, p: &Plan) -> Result {
    let check = || {
        ctx.check()?;
        core.check(&p.workspace)
    };
    let root = core.root(&p.workspace)?;
    let pid = required(&p.view, "projectId")?;
    let dest = PathBuf::from(required(&p.view, "destination")?);
    let parent = dest.parent().ok_or_else(integrity)?;
    absolute(&dest)?;
    let format = required(&p.view, "format")?;
    let name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(integrity)?;
    let stem = match format {
        "zip" => name.trim_end_matches(".zip"),
        "tar.gz" => name.trim_end_matches(".tar.gz"),
        _ => name,
    };
    let staging = tempfile::Builder::new()
        .prefix(".export-")
        .tempdir_in(parent)
        .map_err(io)?;
    let dir = staging.path().join("content");
    ctx.stage("创建数据库快照", 8.)?;
    let mut data = inventory(core, &p.workspace, pid, Some(&dir), &check)?;
    let mut files = vec![];
    let mut objects = BTreeMap::new();
    let object_prefix = format!("workspace/projects/{pid}/attachments/papers/");
    let mut notes = 0;
    let mut attachments = 0;
    let mut papers = 0;
    let mut bytes = 0u64;
    let paths = std::mem::take(&mut data.files);
    let count = paths.len();
    for (i, (path, size)) in paths.into_iter().enumerate() {
        check()?;
        if i % 16 == 0 {
            ctx.stage("复制项目文件", 15. + 55. * i as f32 / count as f32)?
        }
        let target = dir.join(&path);
        let (n, sha) = if path.starts_with("meta/") {
            let raw = if path == "meta/project.json" {
                encode(&data.project)?
            } else {
                encode(&json!(data.papers))?
            };
            fs::create_dir_all(dir.join("meta")).map_err(io)?;
            fs::write(&target, &raw).map_err(io)?;
            (raw.len() as u64, hex_digest(&raw))
        } else if path == format!("workspace/projects/{pid}/project.db") {
            backup::sha256_file(&target)?
        } else {
            let source = root.join(path.strip_prefix("workspace/").ok_or_else(integrity)?);
            ensure(&root, &source)?;
            bundle::copy(&source, &target, &check)?
        };
        if n != size
            || data
                .note_digests
                .get(&path)
                .is_some_and(|expected| expected != &sha)
        {
            return Err(conflict("项目文件在导出过程中已变更"));
        }
        if path.starts_with(&object_prefix) {
            objects.insert(path.clone(), (n, sha.clone()));
        }
        if path.contains("/notes/") {
            notes += 1
        }
        if path.contains("/attachments/") {
            attachments += 1
        }
        if path.starts_with("workspace/library/papers/") {
            papers += 1;
            if let Some(paper) = data.papers.iter().find(|x| x["source_pdf"] == path) {
                let expected = text(paper, "file_hash").trim_start_matches("sha256:");
                if expected.len() == 64 && !expected.eq_ignore_ascii_case(&sha) {
                    data.warn("hash_mismatch", &path)
                }
            }
        }
        files.push(json!({"path":path,"bytes":n,"sha256":sha}));
        bytes += n;
    }
    {
        let root = dir.join("workspace");
        let db = storage::open_read_only(
            &root.join(format!("projects/{pid}/project.db")),
            DatabaseKind::Project,
        )
        .map_err(|e| to_app_error(&e))?;
        backup::verify_attachments(&root, pid, &db, |logical, _| {
            objects
                .get(&format!("workspace/{logical}"))
                .cloned()
                .ok_or_else(integrity)
        })
        .map_err(|_| integrity())?;
    }
    let manifest_papers=data.papers.iter().map(|x|json!({"id":x["id"],"zotero_key":x["zotero_key"],"source_pdf":x["source_pdf"],"file_hash":x["file_hash"],"missing":x["missing"]})).collect::<Vec<_>>();
    let manifest = json!({"manifest_version":"1","app":{"name":"ResearchOS","version":env!("CARGO_PKG_VERSION"),"schema_global":storage::TARGET_GLOBAL,"schema_project":storage::TARGET_PROJECT},
 "exported_at":chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs,false),"format":format,"project":{"id":pid,"name":data.project["name"],"status":data.project["status"]},
 "counts":{"notes":notes,"papers":papers,"attachments":attachments,"files":count,"bytes":bytes},"checksum":{"algorithm":"sha256"},"files":files,"papers":manifest_papers,"missing":data.missing,"warnings":data.warnings});
    let raw = encode(&manifest)?;
    fs::write(dir.join("manifest.json"), &raw).map_err(io)?;
    ctx.stage("封装项目包", 75.)?;
    let (source, bytes, sha) = if format == "folder" {
        (dir, bytes + raw.len() as u64, hex_digest(&raw))
    } else {
        let path = staging.path().join("archive");
        bundle::pack(&dir, stem, format, &path, &check)?;
        let size = path.metadata().map_err(io)?.len();
        let (_, hash) = bundle::stream(
            fs::File::open(&path).map_err(io)?,
            std::io::sink(),
            size,
            &check,
        )?;
        (path, size, hash)
    };
    ctx.stage("发布项目包", 98.)?;
    check()?;
    absolute(&dest)?;
    if dest.exists() {
        return Err(conflict("导出目标已存在"));
    }
    if format == "folder" {
        fs::rename(&source, &dest).map_err(io)?
    } else {
        tempfile::TempPath::try_from_path(source)
            .map_err(io)?
            .persist_noclobber(&dest)
            .map_err(io)?
    }
    // Publication has succeeded. A bookkeeping error must not make a completed export retryable.
    let summary = format!("导出为 {format}（{count} 个文件，{bytes} 字节）");
    let mut warnings = data.messages();
    if audit_export(core, ctx, p, pid, summary).is_err() {
        warnings.push("项目包已保存，记录导出活动失败".into());
    }
    Ok(
        json!({"projectId":pid,"format":format,"path":dest,"bytes":bytes,"sha256":sha,"papersIncluded":papers,"fileCount":count,"warnings":warnings}),
    )
}
