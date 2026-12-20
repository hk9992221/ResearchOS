//! Import/refresh jobs share the desktop tracker and its durable audit records.
use super::{
    common::*,
    extract,
    resource::WorkspaceFiles,
    store::{self, Partition},
    zotero::Reader,
};
use crate::contracts::{JobRequest, JobState};
use crate::services::jobs::JobProgressPort;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) type Progress<'a> = dyn Fn(usize, usize, &str) -> Result<()> + 'a;

fn report(l: &Literature, id: &str) -> Result {
    let (state,progress,result,error):(String,f32,Option<String>,Option<String>)=l.global()?.with_app(|c|c.query_row(
        "SELECT state,progress,result_json,error_json FROM mcp_job WHERE id=? AND client_id='desktop' AND tool IN('literature.import.start','literature.folders.import')",
        [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(db)?.ok_or_else(||absent("导入任务不存在")))?;
    if let Some(raw) = result {
        return serde_json::from_str(&raw).map_err(db);
    }
    if state == "succeeded" {
        return Err(AppError::new(ErrorCode::Integrity, "导入报告缺失"));
    }
    let message = error
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .map(|error| error["message"].clone());
    Ok(
        json!({"state":state,"progress":progress,"outcomes":[],"imported":0,"reused":0,"skipped":0,"failed":0,"warnings":[],"error":message}),
    )
}
pub(super) fn pick(h: &LibraryHandlers) -> Result<Option<PathBuf>> {
    let host = h
        .host
        .as_ref()
        .ok_or_else(|| AppError::new(ErrorCode::CapabilityInvalid, "无法打开目录选择器"))?;
    let picked = host.pick_folder(&crate::shell::host::PickFolderRequest {
        title: Some("选择文献目录".into()),
        ..Default::default()
    })?;
    if picked.canceled {
        return Ok(None);
    }
    let dir = picked.paths.first().ok_or_else(|| bad("未选择目录"))?;
    let dir = Path::new(dir).canonicalize().map_err(db)?;
    if !dir.is_dir() || dir.file_name().is_none() {
        return Err(bad("请选择独立的文献目录"));
    }
    Ok(Some(dir))
}
pub(super) fn dispatch(h: &LibraryHandlers, ctx: &RequestContext, ch: &str, m: &Args) -> Result {
    let workspace = super::workspace(ctx)?;
    let l = h.literature(workspace);
    if ch == "literature.import.report" {
        reject_unknown(m, &["jobId"], ch)?;
        return report(&l, &required_string(m, "jobId")?);
    }
    let project = optional_string(m, "projectId")?.unwrap_or_default();
    let mut directory = None;
    let mut selected = None;
    let actor = ctx.actor();
    match ch {
        "literature.sync.check" | "literature.sync.refreshMetadata" => {
            reject_unknown(m, &["projectId", "paperIds"], ch)?;
            let empty = m
                .get("paperIds")
                .map(|_| ids(m, "paperIds"))
                .transpose()?
                .map_or(true, |ids| ids.is_empty());
            if project.is_empty() && empty {
                return Err(bad("请选择项目或文献"));
            }
            if !project.is_empty() {
                required_id(m, "projectId")?;
            }
            if ch == "literature.sync.check" {
                return super::sync::check(h, &l, &project, m);
            }
            if !project.is_empty() {
                l.require_active(&project)?;
            }
        }
        "literature.sync.apply" => {
            reject_unknown(m, &["projectId", "decisions"], ch)?;
            required_id(m, "projectId")?;
            return super::sync::apply(h, &l, &project, m, actor);
        }
        "literature.folders.import" => {
            reject_unknown(m, &["projectId", "folderId"], ch)?;
            l.require_active(&required_id(m, "projectId")?)?;
            if let Some(id) = optional_string(m, "folderId")? {
                l.project_handle(&project)?
                    .with_app(|c| super::folders::require(c, &id))?;
            }
            directory = pick(h)?;
            if directory.is_none() {
                return Ok(Value::Null);
            }
        }
        _ => {
            reject_unknown(m, &["projectId", "selection"], ch)?;
            l.require_active(&required_id(m, "projectId")?)?;
            let selection = obj(arg(m, "selection")?, "selection")?;
            let allow_mcp = ch == "literature.import.start"
                && matches!(ctx.mcp_principal(), Some((_, "paper_import", false)));
            let selection = super::imports::validate(&l, &project, selection, allow_mcp)?;
            if ch == "literature.import.preview" {
                return super::imports::zotero(
                    &l,
                    &project,
                    &Reader::open(h)?,
                    &selection,
                    None,
                    actor,
                );
            }
            selected = Some(selection);
        }
    }
    let (jobs, progress): (Arc<dyn crate::contracts::JobPort>, Arc<dyn JobProgressPort>) =
        match (&h.services.jobs, &h.services.job_progress) {
            (Some(a), Some(b)) => (a.clone(), b.clone()),
            (None, None) => {
                let tracker = Arc::new(crate::services::jobs::JobTracker::new(
                    h.services.events.clone(),
                    Some(h.session.clone()),
                    Some(h.session.clone()),
                ));
                (tracker.clone(), tracker)
            }
            _ => return Err(AppError::new(ErrorCode::Internal, "作业服务配置不完整")),
        };
    let id = jobs
        .start(
            ctx,
            JobRequest {
                kind: ch.into(),
                payload: m.clone(),
            },
        )?
        .as_str()
        .to_owned();
    let (job, work, handler, args, channel, port) = (
        id.clone(),
        workspace.clone(),
        h.clone(),
        m.clone(),
        ch.to_owned(),
        progress.clone(),
    );
    let spawn = std::thread::Builder::new()
        .name(format!("library-{id}"))
        .spawn(move || {
            let l = handler.literature(&work);
            let mark = |step: usize, total: usize, label: &str| {
                handler
                    .session
                    .ensure_generation(&work)
                    .map_err(|_| AppError::new(ErrorCode::Interrupted, "工作区已切换"))?;
                port.report(&job, 99.0 * step as f32 / total.max(1) as f32, label)?;
                Ok(())
            };
            let execute = || -> Result {
                mark(0, 1, "准备文献")?;
                let _guard = handler.transfer_lock.lock().map_err(db)?;
                mark(0, 1, "读取文献")?;
                if let Some(dir) = directory {
                    return super::imports::directory(
                        &l,
                        &project,
                        &dir,
                        optional_string(&args, "folderId")?,
                        &mark,
                        actor,
                    );
                }
                let reader = Reader::open(&handler)?;
                reader.require()?;
                if channel == "literature.sync.refreshMetadata" {
                    super::sync::refresh(&l, &project, &args, &reader, &mark, actor)
                } else {
                    super::imports::zotero(
                        &l,
                        &project,
                        &reader,
                        &selected.ok_or_else(|| bad("缺少导入选择"))?,
                        Some(&mark),
                        actor,
                    )
                }
            };
            match execute() {
                Ok(value) => {
                    let _ = port.complete_with_result(&job, value);
                }
                Err(e) => {
                    let state = if e.code() == ErrorCode::Interrupted {
                        JobState::Cancelled
                    } else {
                        JobState::Failed
                    };
                    let _ = port.complete(&job, state, Some(e));
                }
            }
        });
    if let Err(e) = spawn {
        let e = db(e);
        progress.complete(&id, JobState::Failed, Some(e.clone()))?;
        return Err(e);
    }
    Ok(json!({"jobId":id}))
}

fn stream(path: &Path, output: Option<&mut fs::File>) -> Result<(String, u64)> {
    stream_object(path, output, true)
}

pub(super) fn stream_object(
    path: &Path,
    mut output: Option<&mut fs::File>,
    pdf: bool,
) -> Result<(String, u64)> {
    let mut file = fs::File::open(path).map_err(db)?;
    if !file.metadata().map_err(db)?.is_file() {
        return Err(bad("只支持常规 PDF 文件"));
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 65536];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buffer).map_err(db)?;
        if pdf
            && size == 0
            && !buffer[..n.min(1024)]
                .windows(5)
                .any(|head| head == b"%PDF-")
        {
            return Err(bad("缺少 PDF 文件头"));
        }
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        size += n as u64;
        if let Some(out) = &mut output {
            out.write_all(&buffer[..n]).map_err(db)?
        }
    }
    Ok((
        hash.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        size,
    ))
}
pub(super) fn fingerprint(path: &Path) -> Result<(String, u64)> {
    stream(path, None)
}
pub(super) fn local(l: &Literature, row: &Value) -> Result<PathBuf> {
    let relative = text(row, "filePath");
    if !relative.to_lowercase().ends_with(".pdf") {
        return Err(absent("没有本地副本"));
    }
    Ok(WorkspaceFiles::resolve(&l.root()?, relative)?.absolute)
}
pub(super) fn index(l: &Literature, id: &str) -> Result<()> {
    let row = l.require_paper(id)?;
    let source = extract::PaperSource {
        id: id.into(),
        metadata: text(&row, "metadata").into(),
        file_path: None,
        file_hash: None,
        updated_at: text(&row, "updatedAt").into(),
    };
    let result = extract::paper_docs(&l.root()?, &source, false);
    let handle = l.global()?;
    handle
        .with(|c| {
            for doc in result.docs {
                store::apply_doc(
                    c,
                    Partition::Global,
                    &doc,
                    if doc.no_text { "no_text" } else { "ok" },
                    &now_iso(),
                )?;
            }
            for problem in result.problems {
                store::mark_doc_error(
                    c,
                    Partition::Global,
                    &problem.doc_id,
                    "failed",
                    &problem.error,
                )?;
            }
            Ok(())
        })
        .map_err(db)
}
