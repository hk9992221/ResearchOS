//! Project-owned, immutable paper objects. IPC accepts ids only, paths come from the host.
use super::{common::*, literature::object_path, transfer::stream_object};
use crate::shell::host::FileRequest;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const SELECT:&str = "SELECT a.id,a.paper_id,a.name,a.kind,r.id,r.file_hash,r.file_size,r.parent_revision,r.created_at,
 COALESCE(a.id=s.primary_id AND a.current_revision=r.id,0),COALESCE(r.id=s.original_revision,0),
 a.current_revision=r.id,a.removed_at IS NOT NULL
 FROM paper_attachments a JOIN paper_attachment_revisions r ON r.attachment_id=a.id
 JOIN paper_sources s ON s.paper_id=a.paper_id WHERE a.paper_id=?1";
fn valid_name(s: &str) -> Result<&str> {
    let n = s.trim();
    if n.is_empty()
        || n.chars().count() > 240
        || n.ends_with('.')
        || n.chars()
            .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
    {
        return Err(bad("附件名称无效"));
    }
    Ok(n)
}

fn descriptor(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_,String>(0)?,
        "paperId": r.get::<_,String>(1)?,
        "name": r.get::<_,String>(2)?,
        "kind": r.get::<_,String>(3)?,
        "revisionId": r.get::<_,String>(4)?,
        "hash": r.get::<_,String>(5)?,
        "size": r.get::<_,u64>(6)?,
        "parentRevision": r.get::<_,Option<String>>(7)?,
        "createdAt": r.get::<_,String>(8)?,
        "primary": r.get::<_,bool>(9)?,
        "original": r.get::<_,bool>(10)?,
        "current": r.get::<_,bool>(11)?,
        "removed": r.get::<_,bool>(12)?
    }))
}

pub(crate) fn managed_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let root = root.canonicalize().map_err(db)?;
    let full = root.join(relative);
    if !full.starts_with(&root)
        || full.canonicalize().map_err(|_| absent("附件不存在"))? != full
        || !full.symlink_metadata().map_err(db)?.is_file()
    {
        return Err(bad("附件路径无效"));
    }
    Ok(full)
}

fn describe(root: &Path, project: &str, mut file: Value) -> Result<Value> {
    let relative = object_path(project, text(&file, "hash"), text(&file, "kind"))?;
    let present = managed_path(root, &relative).is_ok_and(|full| {
        full.metadata()
            .is_ok_and(|m| Some(m.len()) == file["size"].as_u64())
    });
    file["missing"] = json!(!present);
    file["path"] = json!(relative);
    Ok(file)
}

enum Input<'a> {
    File(&'a Path),
    Json(&'a Value),
}
struct Object {
    hash: String,
    size: u64,
}
fn publish(root: &Path, project: &str, kind: &str, input: Input<'_>) -> Result<Object> {
    let root = root.canonicalize().map_err(db)?;
    let mut dir = root.clone();
    if !super::ids::is_valid_id(project) {
        return Err(bad("项目标识无效"));
    }
    for part in ["projects", project, "attachments", "papers"] {
        dir.push(part);
        if !dir.exists() && matches!(part, "attachments" | "papers") {
            if let Err(e) = fs::create_dir(&dir) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(db(e));
                }
            }
        }
        if !dir.is_dir() || dir.canonicalize().map_err(db)? != dir {
            return Err(bad("附件目录无效"));
        }
    }
    let mut staged = NamedTempFile::new_in(&dir).map_err(db)?;
    let (hash, size) = match input {
        Input::File(source) => {
            if !source.symlink_metadata().map_err(db)?.is_file() {
                return Err(bad("只支持常规文件"));
            }
            stream_object(source, Some(staged.as_file_mut()), kind == "pdf")?
        }
        Input::Json(value) => {
            let bytes = serde_json::to_vec(value).map_err(db)?;
            if bytes.len() > 192 * 1024 * 1024 {
                return Err(bad("阅读附件过大"));
            }
            staged.write_all(&bytes).map_err(db)?;
            (
                crate::storage::sha256::hex_digest(&bytes),
                bytes.len() as u64,
            )
        }
    };
    staged.as_file().sync_all().map_err(db)?;
    let relative = object_path(project, &hash, kind)?;
    if let Err(e) = staged.persist_noclobber(root.join(&relative)) {
        if e.error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(db(e));
        }
        let existing = managed_path(&root, &relative)?;
        if stream_object(&existing, None, false)?.0 != hash {
            return Err(conflict("已存附件损坏"));
        }
    }
    Ok(Object { hash, size })
}

pub(super) struct PdfSource<'a> {
    pub hash: &'a str,
    pub key: Option<&'a str>,
    pub previous: Option<&'a Value>,
}
struct Revision<'a> {
    project: &'a str,
    paper: &'a str,
    kind: &'a str,
    name: &'a str,
    parent: Option<&'a str>,
    replace: Option<&'a str>,
}
impl Literature<'_> {
    fn records(
        &self,
        project: &str,
        paper: &str,
        revision: Option<&str>,
        history: bool,
    ) -> Result<Vec<Value>> {
        let root = self.root()?;
        let handle = self.project_handle(project)?;
        let files = handle.with_app(|c| {
            linked(c, project, paper)?;
            let sql = format!(
                "{SELECT} AND (?2 IS NULL OR r.id=?2)
                AND (?3 OR (a.current_revision=r.id AND a.removed_at IS NULL))
                ORDER BY r.created_at DESC,r.rowid DESC"
            );
            rows(c, &sql, params![paper, revision, history], descriptor)
        })?;
        files
            .into_iter()
            .map(|r| describe(&root, project, r))
            .collect()
    }
    pub(super) fn attachments(
        &self,
        project: &str,
        paper: &str,
        history: bool,
    ) -> Result<Vec<Value>> {
        self.pin_legacy(project, paper)?;
        self.records(project, paper, None, history)
    }
    pub(super) fn attachment(&self, project: &str, paper: &str, revision: &str) -> Result<Value> {
        self.records(project, paper, Some(revision), true)?
            .pop()
            .ok_or_else(|| absent("此文献没有该附件版本"))
    }
    pub(super) fn attachment_path(
        &self,
        project: &str,
        paper: &str,
        revision: &str,
    ) -> Result<PathBuf> {
        let item = self.attachment(project, paper, revision)?;
        let full = managed_path(&self.root()?, text(&item, "path"))?;
        if item["missing"] == true || stream_object(&full, None, false)?.0 != text(&item, "hash") {
            return Err(conflict("附件缺失或已变更"));
        }
        Ok(full)
    }

    pub(super) fn pin_legacy(&self, project: &str, paper: &str) -> Result<()> {
        let info = self.project_info(project)?;
        let need = self.project_handle(project)?.with_app(|c| {
            linked(c, project, paper)?;
            c.query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM paper_sources WHERE paper_id=?)",
                [paper],
                |r| r.get::<_, bool>(0),
            )
            .map_err(db)
        })?;
        if !need || info.archived {
            return Ok(());
        }
        let row = self.require_paper(paper)?;
        let path = format!("library/papers/{paper}/source.pdf");
        if text(&row, "filePath") != path {
            return Ok(());
        }
        let root = self.root()?;
        if !root.join(&path).exists() {
            return Ok(());
        }
        let source = managed_path(&root, &path)?;
        let obj = publish(&root, project, "pdf", Input::File(&source))?;
        if row["fileHash"]
            .as_str()
            .is_some_and(|h| !h.is_empty() && h != obj.hash)
        {
            return Err(conflict("原始 PDF 已变更"));
        }
        // Legacy annotations have no revision. The paper id serves as their stable version.
        let saved = self.write(project,|c| {
            linked(c,project,paper)?;
            let inserted = c.execute(
                "INSERT OR IGNORE INTO paper_sources(paper_id,primary_id,original_revision)
                 VALUES(?1,?1,?1)",[paper]
            ).map_err(db)?;
            if inserted==0 { return Ok(false) }
            let now=now_iso();
            c.execute(
                "INSERT INTO paper_attachments(id,paper_id,name,kind,current_revision,created_at)
                 VALUES(?1,?1,'source.pdf','pdf',?1,?2)", params![paper,now]
            ).map_err(db)?;
            c.execute(
                "INSERT INTO paper_attachment_revisions(id,attachment_id,file_hash,file_size,created_at)
                 VALUES(?1,?1,?2,?3,?4)", params![paper,obj.hash,obj.size,now]
            ).map_err(db)?;
            Ok(true)
        })?;
        if saved {
            self.index_revision(project, paper, paper)
        }
        Ok(())
    }

    pub(super) fn add_attachment(
        &self,
        project: &str,
        paper: &str,
        path: &Path,
        replace: Option<&str>,
    ) -> Result<Value> {
        self.pin_legacy(project, paper)?;
        let name = valid_name(path.file_name().and_then(|x| x.to_str()).unwrap_or(""))?;
        let kind = if name.to_ascii_lowercase().ends_with(".pdf") {
            "pdf"
        } else {
            "file"
        };
        self.save_revision(
            Revision {
                project,
                paper,
                name,
                kind,
                parent: None,
                replace,
            },
            Input::File(path),
            None,
        )
    }
    pub(super) fn import_pdf(
        &self,
        project: &str,
        paper: &str,
        path: &Path,
        source: PdfSource<'_>,
    ) -> Result<Value> {
        let name = valid_name(
            path.file_name()
                .and_then(|x| x.to_str())
                .unwrap_or("source.pdf"),
        )?;
        self.save_revision(
            Revision {
                project,
                paper,
                name,
                kind: "pdf",
                parent: None,
                replace: source.previous.map(|row| text(row, "id")),
            },
            Input::File(path),
            Some(source),
        )
    }
    pub(super) fn derive(
        &self,
        project: &str,
        paper: &str,
        kind: &str,
        input: &Value,
        parent: &str,
        replace: Option<&str>,
    ) -> Result<Value> {
        let name = match kind {
            "document" => {
                super::reading::validate_document(input, parent)?;
                "document.json"
            }
            "translation" => {
                let view = self.reading(project, paper, parent, None)?;
                super::reading::validate_translation(input, parent, &view["document"])?;
                "translation.zh-CN.json"
            }
            _ => return Err(bad("无效的阅读版类型")),
        };
        self.save_revision(
            Revision {
                project,
                paper,
                name,
                kind,
                parent: Some(parent),
                replace,
            },
            Input::Json(input),
            None,
        )
    }
    fn save_revision(
        &self,
        revision: Revision<'_>,
        input: Input<'_>,
        expected: Option<PdfSource<'_>>,
    ) -> Result<Value> {
        let Revision {
            project,
            paper,
            name,
            kind,
            parent,
            replace,
        } = revision;
        self.require_active(project)?;
        self.project_handle(project)?
            .with_app(|c| linked(c, project, paper))?;
        let obj = publish(&self.root()?, project, kind, input)?;
        if expected.as_ref().is_some_and(|s| s.hash != obj.hash) {
            return Err(conflict("文件已改变，请重新选择"));
        }
        let id = replace.map(str::to_owned).unwrap_or_else(new_id);
        let rev = new_id();
        self.write(project, |c| {
            linked(c,project,paper)?;
            if let Some(source) = parent {
                let wanted = if kind=="document" {"pdf"} else {"document"};
                let available=c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM paper_attachment_revisions r
                     JOIN paper_attachments a ON r.attachment_id=a.id
                     WHERE a.paper_id=? AND r.id=? AND a.kind=? AND a.removed_at IS NULL)",
                    params![paper,source,wanted], |r|r.get::<_,bool>(0)
                ).map_err(db)?;
                if !available {return Err(conflict("源附件不可用"))}
            }
            let now=now_iso();
            c.execute("INSERT OR IGNORE INTO paper_sources(paper_id) VALUES(?)",[paper]).map_err(db)?;
            // Compare the confirmed revision again inside the publishing transaction.
            if let Some(source)=expected {
                let previous = source.previous.map(|v|text(v,"revisionId"));
                let updated = c.execute(
                    "UPDATE paper_sources SET attachment_key=?1,synced_at=?2 WHERE paper_id=?3
                     AND ((?4 IS NULL AND primary_id IS NULL) OR (primary_id=?5 AND EXISTS(
                       SELECT 1 FROM paper_attachments a WHERE a.id=primary_id
                       AND a.current_revision=?4 AND a.removed_at IS NULL)))",
                    params![source.key,now,paper,previous,id]
                ).map_err(db)?;
                if updated!=1 {return Err(conflict("文献已变更，请重新确认"))}
            }
            if replace.is_some() {
                let changed = c.execute(
                    "UPDATE paper_attachments SET current_revision=?
                     WHERE id=? AND paper_id=? AND kind=? AND removed_at IS NULL",
                    params![rev,id,paper,kind]
                ).map_err(db)?;
                if changed!=1 {return Err(bad("不能替换该附件"))}
            } else {
                c.execute(
                    "INSERT INTO paper_attachments(id,paper_id,name,kind,current_revision,created_at)
                     VALUES(?,?,?,?,?,?)", params![id,paper,name,kind,rev,now]
                ).map_err(db)?;
            }
            c.execute(
                "INSERT INTO paper_attachment_revisions
                 (id,attachment_id,file_hash,file_size,parent_revision,created_at) VALUES(?,?,?,?,?,?)",
                params![rev,id,obj.hash,obj.size,parent,now]
            ).map_err(db)?;
            if kind=="pdf" {
                c.execute("UPDATE paper_sources SET primary_id=coalesce(primary_id,?1) WHERE paper_id=?2",
                    params![id,paper]).map_err(db)?;
            }
            Ok(())
        })?;
        self.index_revision(project, paper, &rev);
        self.attachment(project, paper, &rev)
    }
    pub(super) fn change_attachment(
        &self,
        p: &str,
        paper: &str,
        id: &str,
        action: &str,
        name: Option<&str>,
    ) -> Result<()> {
        self.write(p,|c|{
            linked(c,p,paper)?;
            let changed = match action {
                "primary"=>c.execute(
                    "UPDATE paper_sources SET primary_id=?1 WHERE paper_id=?2 AND EXISTS(
                     SELECT 1 FROM paper_attachments WHERE id=?1 AND paper_id=?2
                     AND kind='pdf' AND removed_at IS NULL)", params![id,paper]
                ).map_err(db)?,
                "rename"=>c.execute(
                    "UPDATE paper_attachments SET name=? WHERE id=? AND paper_id=? AND removed_at IS NULL",
                    params![valid_name(name.unwrap_or(""))?,id,paper]
                ).map_err(db)?,
                "remove"=>{
                    let n=c.execute(
                        "UPDATE paper_attachments SET removed_at=? WHERE id=? AND paper_id=? AND removed_at IS NULL",
                        params![now_iso(),id,paper]
                    ).map_err(db)?;
                    c.execute("UPDATE paper_sources SET primary_id=NULL WHERE paper_id=? AND primary_id=?",
                        params![paper,id]).map_err(db)?;
                    n
                }
                _=>return Err(bad("未知的附件操作"))
            };
            if changed!=1 {return Err(absent("找不到该附件"))}
            Ok(())
        })
    }
}

impl LibraryHandlers {
    pub(super) fn migrate_papers(&self, w: &WorkspaceId) {
        let l = self.literature(w);
        let Ok(projects) = self.session.projects(w, false) else {
            return;
        };
        for info in projects {
            let p = &info.project_id;
            let Ok(papers) = l.project_handle(p).and_then(|h| {
                h.with_app(|c| {
                    rows(
                        c,
                        "SELECT paper_id FROM project_papers WHERE project_id=?
                 AND paper_id NOT IN(SELECT paper_id FROM paper_sources)",
                        [p],
                        |r| r.get::<_, String>(0),
                    )
                })
            }) else {
                continue;
            };
            for paper in papers {
                if self.session.ensure_generation(w).is_err() {
                    return;
                }
                if l.pin_legacy(p, &paper).is_err() {
                    eprintln!("无法迁移项目 {p} 的文献 {paper}")
                }
            }
        }
    }
    fn choose_attachment(&self, name: Option<&str>) -> Result<Option<PathBuf>> {
        let save = name.is_some();
        let req = FileRequest {
            title: Some(if save { "另存附件" } else { "添加附件" }.into()),
            default_path: name.map(str::to_owned),
            filters: vec![],
            multi: false,
            content: None,
        };
        let host = self
            .host
            .as_ref()
            .ok_or_else(|| external("当前环境不支持文件选择"))?;
        Ok(host.select_file(&req, save)?.into_iter().next())
    }
    pub(super) fn attachment_command(&self, w: &WorkspaceId, ch: &str, m: &Args) -> Result {
        let l = self.literature(w);
        let p = &required_id(m, "projectId")?;
        let paper = &required_id(m, "paperId")?;
        match ch {
            "literature.attachments.list" => {
                reject_unknown(m, &["projectId", "paperId", "history"], ch)?;
                Ok(Value::Array(l.attachments(
                    p,
                    paper,
                    flag(m, "history", false)?,
                )?))
            }
            "literature.attachments.add" => {
                reject_unknown(m, &["projectId", "paperId", "replace"], ch)?;
                l.require_active(p)?;
                l.project_handle(p)?.with_app(|c| linked(c, p, paper))?;
                let Some(path) = self.choose_attachment(None)? else {
                    return Ok(Value::Null);
                };
                l.add_attachment(p, paper, &path, optional_string(m, "replace")?.as_deref())
            }
            "literature.attachments.update" => {
                reject_unknown(m, &["projectId", "paperId", "action", "name", "id"], ch)?;
                let id = &required_id(m, "id")?;
                let action = &required_string(m, "action")?;
                if action == "remove" {
                    self.cancel_attachment_jobs(&l, p, paper, id)?
                }
                l.change_attachment(p, paper, id, action, optional_string(m, "name")?.as_deref())?;
                Ok(json!({"updated":true}))
            }
            "literature.attachments.export" => {
                reject_unknown(m, &["projectId", "paperId", "revisionId"], ch)?;
                let rev = &required_id(m, "revisionId")?;
                let file = l.attachment(p, paper, rev)?;
                let Some(dest) = self.choose_attachment(Some(valid_name(text(&file, "name"))?))?
                else {
                    return Ok(json!({"exported":false}));
                };
                let path = l.attachment_path(p, paper, rev)?;
                let dir = dest
                    .parent()
                    .ok_or_else(|| bad("目标路径无效"))?
                    .canonicalize()
                    .map_err(db)?;
                let root = l.root()?.canonicalize().map_err(db)?;
                if dir.starts_with(root.join("projects"))
                    || dir.starts_with(root.join("library"))
                    || dir == root && dest.exists()
                {
                    return Err(bad("不能覆盖工作区托管文件"));
                }
                let mut out = NamedTempFile::new_in(&dir).map_err(db)?;
                let (hash, _) = stream_object(&path, Some(out.as_file_mut()), false)?;
                if hash != file["hash"] {
                    return Err(conflict("导出时附件发生变更"));
                }
                out.as_file().sync_all().map_err(db)?;
                out.persist(dest).map_err(db)?;
                Ok(json!({"exported":true}))
            }
            _ => Err(bad("未知的附件请求")),
        }
    }
}
