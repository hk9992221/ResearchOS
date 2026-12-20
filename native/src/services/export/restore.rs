//! Validate a complete container twice. Only the second verified extraction
//! participates in a staged project import and the global registry transaction.
use super::bundle::{self, Check, Contents};
use super::*;
struct Verified {
    meta: Value,
    papers: Vec<Value>,
    view: Value,
    signature: String,
}
fn read(contents: &Contents, name: &str, max: u64) -> Result {
    if !contents
        .files
        .get(name)
        .is_some_and(|(size, _)| *size <= max)
    {
        return Err(integrity());
    }
    serde_json::from_slice(&fs::read(contents.root.join(name)).map_err(io)?)
        .map_err(|_| integrity())
}
fn validate(
    core: &Core,
    workspace: &WorkspaceId,
    source: &Path,
    contents: &Contents,
) -> Result<Verified> {
    let manifest = read(contents, "manifest.json", 8 << 20)?;
    let meta = read(contents, "meta/project.json", 4 << 20)?;
    let papers = read(contents, "meta/papers.json", 16 << 20)?
        .as_array()
        .cloned()
        .ok_or_else(integrity)?;
    let pid = required(&meta, "id")?;
    let name = required(&meta, "name")?;
    safe_id(pid)?;
    if manifest["manifest_version"] != "1"
        || manifest["checksum"]["algorithm"] != "sha256"
        || manifest["project"]["id"] != pid
        || manifest["project"]["name"] != name
        || !matches!(text(&meta, "status"), "active" | "archived")
    {
        return Err(integrity());
    }
    let schema = manifest["app"]["schema_project"]
        .as_i64()
        .filter(|x| *x >= 0)
        .ok_or_else(integrity)?;
    if schema > storage::TARGET_PROJECT {
        return Err(AppError::new(
            ErrorCode::SchemaTooNew,
            "项目版本高于当前应用",
        ));
    }
    let global = core.global(workspace)?;
    let (id_conflict, name_conflict) = locked(&global, |db| {
        db.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?),EXISTS(SELECT 1 FROM projects WHERE name=?)",params![pid,name],|row|Ok((row.get::<_,bool>(0)?,row.get::<_,bool>(1)?))).map_err(sql)
    })?;
    let mut paths = HashSet::new();
    let mut files = vec![];
    let mut issues = vec![];
    let db = format!("workspace/projects/{pid}/project.db");
    let notes = format!("workspace/projects/{pid}/notes/");
    let attachments = format!("workspace/projects/{pid}/attachments/");
    let mut note_count = 0;
    let mut paper_count = 0;
    let mut attachment_count = 0;
    let mut total = 0u64;
    let mut paper_paths = HashSet::new();
    let mut paper_ids = HashSet::new();
    for paper in &papers {
        let id = required(paper, "id")?;
        safe_id(id)?;
        if !paper_ids.insert(id) {
            return Err(integrity());
        }
        let expected = format!("workspace/library/papers/{id}/source.pdf");
        if !text(paper, "source_pdf").is_empty() && paper["source_pdf"] != expected {
            return Err(integrity());
        }
        paper_paths.insert(expected);
    }
    for file in manifest["files"].as_array().ok_or_else(integrity)? {
        let path = required(file, "path")?;
        bundle::portable(path)?;
        if !paths.insert(path) {
            return Err(integrity());
        }
        if path.starts_with(&notes) && path.ends_with(".md") {
            note_count += 1
        } else if path.starts_with(&attachments) {
            attachment_count += 1
        } else if paper_paths.contains(path) {
            paper_count += 1
        } else if path != db && !matches!(path, "meta/project.json" | "meta/papers.json") {
            return Err(integrity());
        }
        let bytes = file["bytes"].as_u64().ok_or_else(integrity)?;
        total = total.checked_add(bytes).ok_or_else(integrity)?;
        let sha = required(file, "sha256")?.trim_start_matches("sha256:");
        if sha.len() != 64 || !sha.bytes().all(|x| x.is_ascii_hexdigit()) {
            return Err(integrity());
        }
        let (actual, hash, reason) = match contents.files.get(path) {
            None => (0, "", "missing"),
            Some((n, h)) => (
                *n,
                h.as_str(),
                if *n != bytes {
                    "size_mismatch"
                } else if !sha.eq_ignore_ascii_case(h) {
                    "hash_mismatch"
                } else {
                    ""
                },
            ),
        };
        if !reason.is_empty() {
            issues.push(json!({"relativePath":path,"reason":reason}))
        }
        files.push(json!({"relativePath":path,"bytes":actual,"sha256":hash,"matchesManifest":reason.is_empty()}));
    }
    if !paths.contains(db.as_str())
        || !paths.contains("meta/project.json")
        || !paths.contains("meta/papers.json")
        || contents
            .files
            .keys()
            .any(|k| k != "manifest.json" && !paths.contains(k.as_str()))
    {
        return Err(integrity());
    }
    if issues.is_empty() {
        let path = contents.root.join(&db);
        let preflight =
            storage::preflight(&path, DatabaseKind::Project).map_err(|e| to_app_error(&e))?;
        if preflight.version != schema {
            return Err(integrity());
        }
        let project =
            storage::open_read_only(&path, DatabaseKind::Project).map_err(|e| to_app_error(&e))?;
        papers::validate_bundle(&project, pid, contents, &papers)?;
    }
    let warnings = manifest["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| format!("{}: {}", text(w, "code"), text(w, "path")))
        .collect::<Vec<_>>();
    let mut view = json!({"planId":id(),"container":contents.format,"sourcePath":source,"projectId":pid,"projectName":name,"schemaVersion":schema,"schemaGlobal":manifest["app"]["schema_global"],"exportedAt":manifest["exported_at"],"expiresAt":format_timestamp(now_ms()+IMPORT_TTL),"fileCount":files.len(),"totalBytes":total,"files":files,"counts":{"notes":note_count,"papers":paper_count,"attachments":attachment_count,"files":files.len(),"bytes":total},"issues":issues,"idConflict":id_conflict,"nameConflict":name_conflict,"warnings":warnings,"canImport":issues.is_empty()});
    let signature = contents
        .files
        .get("manifest.json")
        .ok_or_else(integrity)?
        .1
        .clone();
    view["manifestHash"] = json!(signature);
    Ok(Verified {
        meta,
        papers,
        view,
        signature,
    })
}
pub(super) fn check(
    core: &Core,
    workspace: &WorkspaceId,
    request: &Value,
    check: Check,
) -> Result<Plan> {
    let source = PathBuf::from(required(request, "sourcePath")?);
    let temp = tempfile::tempdir().map_err(io)?;
    let contents = bundle::unpack(&source, temp.path(), check)?;
    check()?;
    let verified = validate(core, workspace, &source, &contents)?;
    Ok(Plan {
        workspace: workspace.clone(),
        view: verified.view,
        request: request.clone(),
        signature: verified.signature,
        expires: now_ms() + IMPORT_TTL,
    })
}
fn unique_name(global: &Connection, name: &str) -> Result<String> {
    for n in 1..=100 {
        let candidate = if n == 1 {
            name.into()
        } else {
            format!("{name}（导入 {n}）")
        };
        if !global
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE name=?)",
                [&candidate],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)?
        {
            return Ok(candidate);
        }
    }
    Err(conflict("无法确定空闲项目名"))
}
fn library(p: &Value) -> String {
    if let Some(id) = p["zotero_library_id"].as_str() {
        return id.into();
    }
    for key in ["libraryID", "library_id", "libraryId", "zotero_library_id"] {
        let value = &p["metadata"][key];
        if let Some(id) = value.as_str() {
            return id.into();
        }
        if value.is_number() {
            return value.to_string();
        }
    }
    "0".into()
}
fn remap(db: &Connection, old: &str, new: &str) -> Result<()> {
    if old == new {
        return Ok(());
    }
    db.execute(
        "UPDATE OR IGNORE project_papers SET paper_id=? WHERE paper_id=?",
        [new, old],
    )
    .map_err(sql)?;
    db.execute("DELETE FROM project_papers WHERE paper_id=?", [old])
        .map_err(sql)?;
    for q in [
        "UPDATE paper_sources SET paper_id=? WHERE paper_id=?",
        "UPDATE paper_attachments SET paper_id=? WHERE paper_id=?",
        "UPDATE paper_anchors SET paper_id=? WHERE paper_id=?",
        "UPDATE paper_annotations SET paper_id=? WHERE paper_id=?",
        "UPDATE notes SET paper_id=? WHERE paper_id=?",
        "UPDATE OR IGNORE entity_relations SET dst_id=? WHERE dst_type='paper' AND dst_id=?",
        "UPDATE evidence SET source_id=? WHERE source_type='paper' AND source_id=?",
    ] {
        db.execute(q, [new, old]).map_err(sql)?;
    }
    db.execute(
        "DELETE FROM entity_relations WHERE dst_type='paper' AND dst_id=?",
        [old],
    )
    .map_err(sql)?;
    Ok(())
}
struct Publication {
    project: Option<(PathBuf, PathBuf)>,
    papers: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    committed: bool,
}
impl Drop for Publication {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Some((published, staged)) = &self.project {
            let _ = fs::rename(published, staged);
        }
        for path in self.papers.iter().rev() {
            let _ = fs::remove_file(path);
        }
        for dir in self.dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
}
impl Publication {
    fn install_paper(
        &mut self,
        db: &Connection,
        project: &Connection,
        root: &Path,
        raw: &Path,
        p: &Value,
        check: Check,
    ) -> Result<String> {
        let old = required(p, "id")?;
        safe_id(old)?;
        let key = text(p, "zotero_key");
        let library = library(p);
        let existing=db.query_row("SELECT id FROM papers WHERE id=?1 OR (?2<>'' AND zotero_library_id=?3 AND zotero_key=?2) ORDER BY (id=?1) DESC LIMIT 1",params![old,key,library],|r|r.get::<_,String>(0)).optional().map_err(sql)?;
        let final_id = existing.as_deref().unwrap_or(old);
        safe_id(final_id)?;
        remap(project, old, final_id)?;
        let managed: bool = project
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM paper_sources WHERE paper_id=?)",
                [final_id],
                |row| row.get(0),
            )
            .map_err(sql)?;
        let relative = format!("library/papers/{final_id}/source.pdf");
        let target = root.join(&relative);
        ensure(root, &target)?;
        let src = raw.join(format!("workspace/library/papers/{old}/source.pdf"));
        let mut copied = false;
        if !managed && !target.exists() && p["missing"] != true && src.is_file() {
            let dir = target.parent().ok_or_else(integrity)?;
            if !dir.exists() {
                fs::create_dir_all(dir).map_err(io)?;
                self.dirs.push(dir.to_owned())
            }
            let mut part = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
            let size = src.metadata().map_err(io)?.len();
            bundle::stream(fs::File::open(&src).map_err(io)?, &mut part, size, check)?;
            part.persist_noclobber(&target).map_err(|e| io(e.error))?;
            self.papers.push(target.clone());
            copied = true;
        }
        let available = !managed && target.is_file();
        let (bytes, hash) = if available {
            backup::sha256_file(&target)?
        } else {
            (0, String::new())
        };
        if existing.is_none() {
            let key = if key.is_empty() {
                format!("import-{old}")
            } else {
                key.into()
            };
            let metadata = if p["metadata"].is_object() {
                p["metadata"].to_string()
            } else {
                "{}".into()
            };
            let at = now();
            db.execute("INSERT INTO papers(id,zotero_library_id,zotero_key,metadata,file_path,file_hash,file_size,file_state,imported_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",params![final_id,library,key,metadata,available.then_some(&relative),available.then_some(&hash),available.then_some(bytes),if available{"ok"}else{"missing"},at,at]).map_err(sql)?;
        } else if copied {
            db.execute("UPDATE papers SET file_path=?,file_hash=?,file_size=?,file_state='ok',updated_at=? WHERE id=?",params![relative,hash,bytes,now(),final_id]).map_err(sql)?;
        }
        Ok(final_id.to_owned())
    }
}
fn rewrite(db: &Connection, old: &str, pid: &str) -> Result<i64> {
    let prefix = format!("projects/{old}/");
    let mut stmt = db.prepare("SELECT file_path FROM notes").map_err(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
    for value in rows {
        let path = value.map_err(sql)?;
        bundle::portable(&path)?;
        if !path.starts_with(&format!("{prefix}notes/")) || !path.ends_with(".md") {
            return Err(integrity());
        }
    }
    drop(stmt);
    if pid != old {
        db.execute(
            "UPDATE project_papers SET project_id=? WHERE project_id=?",
            [pid, old],
        )
        .map_err(sql)?;
        db.execute(
            "UPDATE notes SET file_path=? || substr(file_path,?)",
            params![format!("projects/{pid}/"), prefix.len() + 1],
        )
        .map_err(sql)?;
        for statement in [
            "UPDATE index_docs SET project_id=? WHERE project_id=?",
            "UPDATE index_dirty SET project_id=? WHERE project_id=?",
            "UPDATE paper_annotations SET project_id=? WHERE project_id=?",
        ] {
            db.execute(statement, [pid, old]).map_err(sql)?;
        }
    }
    let mut broken = 0;
    let mut stmt = db
        .prepare("SELECT id,ref_kind,path FROM external_refs")
        .map_err(sql)?;
    let refs = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(sql)?;
    for item in refs {
        let (id, kind, path) = item.map_err(sql)?;
        let target = Path::new(&path);
        let local = target.is_absolute() && !path.starts_with("\\\\") && !path.starts_with("//");
        let exists = local
            && match kind.as_str() {
                "directory" => target.is_dir(),
                "file" => target.is_file(),
                "git_repository" => target.join(".git").exists(),
                _ => false,
            };
        if !exists {
            broken += 1
        }
        db.execute(
            "UPDATE external_refs SET status=?,last_checked_at=? WHERE id=?",
            params![if exists { "ok" } else { "broken" }, now(), id],
        )
        .map_err(sql)?;
    }
    Ok(broken)
}

pub(super) fn run(core: &Core, ctx: &JobRunContext, plan: &Plan, args: &Value) -> Result {
    let check = || {
        ctx.check()?;
        core.check(&plan.workspace)
    };
    let workspace = core.root(&plan.workspace)?;
    let source = PathBuf::from(required(&plan.view, "sourcePath")?);
    let old = required(&plan.view, "projectId")?;
    let copy = flag(args, "newIdentity")?;
    let pid = if copy { id() } else { old.into() };
    safe_id(&pid)?;
    let parent = workspace.join("projects");
    ensure(&workspace, &parent)?;
    fs::create_dir_all(&parent).map_err(io)?;
    free(
        &parent,
        plan.view["totalBytes"]
            .as_u64()
            .ok_or_else(integrity)?
            .saturating_mul(2),
    )?;
    let temp = tempfile::Builder::new()
        .prefix(".import-")
        .tempdir_in(&parent)
        .map_err(io)?;
    let raw = temp.path().join("raw");
    fs::create_dir(&raw).map_err(io)?;
    ctx.stage("解包并重新核验清单", 6.)?;
    let contents = bundle::unpack(&source, &raw, &check)?;
    let verified = validate(core, &plan.workspace, &source, &contents)?;
    if verified.view["canImport"] != true
        || verified.signature != plan.signature
        || verified.view["idConflict"] != plan.view["idConflict"]
        || verified.view["nameConflict"] != plan.view["nameConflict"]
        || verified.meta["id"] != old
    {
        return Err(integrity());
    }
    let path = contents.root.join(format!("workspace/projects/{old}"));
    let database = path.join("project.db");
    ctx.stage("检查项目数据库", 45.)?;
    let kind = DatabaseKind::Project;
    let preflight = storage::preflight(&database, kind).map_err(|e| to_app_error(&e))?;
    let migrations = preflight.plan().map_err(|e| to_app_error(&e))?;
    if !migrations.is_empty() {
        let db = storage::open_for_write(&database, kind).map_err(|e| to_app_error(&e))?;
        let snapshots = temp.path().join("before-upgrade");
        fs::create_dir(&snapshots).map_err(io)?;
        storage::upgrade::upgrade_database(
            &db,
            &database,
            kind,
            &migrations,
            Some(&snapshots),
            None,
        )
        .map_err(|e| to_app_error(&e))?;
    }
    backup::verify_database(&database, kind)?;
    backup::sanitize_copy(&database, kind)?;
    for dir in ["notes", "attachments"] {
        fs::create_dir_all(path.join(dir)).map_err(io)?
    }
    let published = parent.join(&pid);
    ensure(&workspace, &published)?;
    if published.exists() {
        return Err(conflict("项目目录已存在"));
    }
    ctx.stage("登记项目和关联文献", 65.)?;
    let meta = &verified.meta;
    let status = required(meta, "status")?;
    let desired = args["name"]
        .as_str()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .unwrap_or(required(meta, "name")?);
    let global = core.global(&plan.workspace)?;
    let mut publication = Publication {
        project: None,
        papers: vec![],
        dirs: vec![],
        committed: false,
    };
    let (name, broken) = locked(&global, |g| {
        check()?;
        let global = g.unchecked_transaction().map_err(sql)?;
        let name = unique_name(&global, desired)?;
        if global
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)",
                [&pid],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)?
        {
            return Err(conflict("项目 ID 已存在"));
        }
        let staged = storage::open_for_write(&database, kind).map_err(|e| to_app_error(&e))?;
        let project = staged.unchecked_transaction().map_err(sql)?;
        let broken = rewrite(&project, old, &pid)?;
        let mut changed = BTreeMap::new();
        for paper in &verified.papers {
            check()?;
            let resolved = publication.install_paper(
                &global,
                &project,
                &workspace,
                &contents.root,
                paper,
                &check,
            )?;
            let from = required(paper, "id")?;
            if from != resolved {
                changed.insert(from.to_owned(), resolved);
            }
        }
        papers::remap_links(&project, &path, &pid, &changed, &check)?;
        papers::clear_fulltext(&project)?;
        backup::verify_paper_references(&pid, &project).map_err(|_| integrity())?;
        let at = now();
        let actor = if args["actor"] == "mcp" {
            "mcp"
        } else {
            "user"
        };
        let data = json!({"summary":"从项目包导入项目","entity_type":"project","entity_id":pid,"actor":actor});
        project.execute("INSERT INTO activities(id,event_type,entity_type,entity_id,payload,actor,created_at) VALUES(?,'entity.created','project',?,?,?,?)",params![id(),pid,data.to_string(),actor,at]).map_err(sql)?;
        project.commit().map_err(sql)?;
        staged
            .execute_batch("PRAGMA journal_mode=DELETE")
            .map_err(sql)?;
        drop(staged);
        backup::verify_database(&database, kind)?;
        let created = meta["created_at"]
            .as_str()
            .filter(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
            .unwrap_or(&at);
        global.execute("INSERT INTO projects(id,name,summary,goals,status,archived_at,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?)",params![pid,name,text(meta,"summary"),text(meta,"goals"),status,(status=="archived").then_some(&at),created,at]).map_err(sql)?;
        check()?;
        ensure(&workspace, &published)?;
        if published.exists() {
            return Err(conflict("项目目录已存在"));
        }
        fs::rename(&path, &published).map_err(io)?;
        publication.project = Some((published.clone(), path.clone()));
        check()?;
        global.commit().map_err(sql)?;
        publication.committed = true;
        Ok((name, broken))
    })?;
    let event = json!({"projectId":pid,"entityType":"project","entityId":pid,"op":"created"});
    if let Ok(e) = AppEvent::new("entity.changed", event.as_object().unwrap().clone()) {
        core.events.emit(&e)
    }
    let counts = &verified.view["counts"];
    Ok(
        json!({"projectId":pid,"projectName":name,"mode":if copy{"new_identity"}else{"restore_exact"},"path":published,
 "restoredFiles":counts["files"],"migratedSchema":!migrations.is_empty(),"schemaFrom":preflight.version,"schemaTo":kind.target(),"notes":counts["notes"],"attachments":counts["attachments"],"papers":verified.papers.len(),"brokenRefs":broken,"warnings":verified.view["warnings"]}),
    )
}
