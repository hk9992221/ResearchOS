//! Persistent reading jobs. Only a confirmed start may upload a PDF. A restart
//! can continue polling an uploaded batch or translate a bound document after
//! verifying the separate permission in the operating system credential store.
use super::{
    chunk::hash_text,
    common::*,
    ids::is_valid_id,
    mineru::{MinerU, MAX_PDF},
};
use crate::services::{
    ai::ChatModel,
    credentials::{self, KeyringEntry, SecretStore},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::Read,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex, Weak,
    },
};

mod translation;

type Workers = HashMap<String, Arc<AtomicBool>>;

#[derive(Default)]
pub(super) struct Generation {
    // Serialize starts, stops and publication. Never hold this lock over HTTP.
    running: Mutex<Workers>,
    #[cfg(test)]
    vault: credentials::MemorySecretStore,
    #[cfg(test)]
    local_port: Option<u16>,
}

impl Generation {
    pub(super) fn close(&self) {
        // Workspace switches pause work. A user cancellation also changes the
        // database state and revokes the credential, so it cannot be resumed.
        let mut workers = self.running.lock().unwrap_or_else(|e| e.into_inner());
        for (_, stop) in workers.drain() {
            stop.store(true, Ordering::Release);
        }
    }

    fn vault(&self) -> &dyn SecretStore {
        #[cfg(test)]
        {
            &self.vault
        }
        #[cfg(not(test))]
        {
            credentials::secrets()
        }
    }
}

fn token_entry(l: &Literature) -> Result<KeyringEntry> {
    let root = l.root()?;
    let hash = hash_text(root.to_string_lossy().trim_start_matches(r"\\?\"));
    Ok(KeyringEntry::new(
        credentials::PROVIDER_SERVICE,
        format!("researchos.mineru.{hash}"),
    ))
}
fn permit_entry(token: &KeyringEntry, job: &str) -> KeyringEntry {
    KeyringEntry::new(&token.service, format!("{}.task.{job}", token.account))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Params {
    project_id: String,
    paper_id: String,
    revision_id: String,
    document_id: Option<String>,
    translate: bool,
    confirmed: bool,
    #[serde(default)]
    reparse: bool,
    #[serde(default)]
    refresh_translation: bool,
    glossary: Option<String>,
    model: Option<String>,
}

impl Params {
    fn parse(m: &Args) -> Result<Self> {
        if m.get("confirmed") != Some(&Value::Bool(true)) {
            return Err(AppError::new(
                ErrorCode::UserConfirmationRequired,
                "请先确认外部处理",
            ));
        }
        let input: Self = serde_json::from_value(Value::Object(m.clone()))
            .map_err(|_| bad("阅读任务参数无效"))?;
        if m.values().any(Value::is_null) || !input.valid() {
            return Err(bad("阅读任务参数无效"));
        }
        Ok(input)
    }
    fn valid(&self) -> bool {
        self.confirmed
            && is_valid_id(&self.project_id)
            && is_valid_id(&self.paper_id)
            && is_valid_id(&self.revision_id)
            && !self.document_id.as_deref().is_some_and(|v| !is_valid_id(v))
            && !self
                .glossary
                .as_deref()
                .is_some_and(|v| v.encode_utf16().count() > 8_000)
            && !self
                .model
                .as_deref()
                .is_some_and(|v| v.encode_utf16().count() > 512)
    }
    fn child(&self, l: &Literature, kind: &str, parent: &str) -> Result<Option<Value>> {
        Ok(l.attachments(&self.project_id, &self.paper_id, false)?
            .into_iter()
            .find(|f| f["kind"] == kind && f["parentRevision"] == parent && f["removed"] != true))
    }
    fn file(&self, l: &Literature, id: &str) -> Result {
        l.attachment(&self.project_id, &self.paper_id, id)
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    id: String,
    state: String,
    percent: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    translation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    glossary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

impl Job {
    fn active(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "parsing" | "translating")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    params: Params,
    job: Job,
    #[serde(default)]
    source_hash: String,
    document_hash: Option<String>,
    profile: Option<String>,
    batch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    completed: Vec<translation::Entry>,
}

impl Saved {
    fn matches(&self, p: &Params, profile: &Option<String>) -> bool {
        self.params.translate == p.translate
            && self.params.model == p.model
            && self.profile == *profile
            && self.params.glossary.as_deref().unwrap_or_default()
                == p.glossary.as_deref().unwrap_or_default()
            && self.params.reparse == p.reparse
            && self.params.refresh_translation == p.refresh_translation
            && (p.document_id.is_none() || p.document_id == self.job.document_id)
    }

    fn permit(&self) -> String {
        hash_text(
            &json!([
                // A failed batch can be adopted only by a fresh confirmation,
                // never by changing its database state back to 'parsing'.
                self.retry_batch(),
                self.job.id,
                self.params,
                self.source_hash,
                self.job.model,
                self.profile,
                self.batch,
                self.job.document_id,
                self.document_hash
            ])
            .to_string(),
        )
    }

    fn retry_batch(&self) -> bool {
        static RETRY: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"^MinerU (timed out|connection failed|HTTP (408|429|5[0-9]{2}))$")
                .unwrap()
        });
        self.job.state == "failed"
            && self.job.document_id.is_none()
            && self.batch.is_some()
            && self.job.error.as_deref().is_some_and(|s| RETRY.is_match(s))
    }

    fn save(&self, l: &Literature, insert: bool) -> Result<()> {
        let p = &self.params;
        let progress = serde_json::to_string(self).map_err(db)?;
        if progress.len() > 192 * 1024 * 1024 {
            return Err(bad("阅读任务内容过大"));
        }
        l.write(&p.project_id, |c| {
            linked(c, &p.project_id, &p.paper_id)?;
            let sql = if insert {
                "INSERT INTO paper_reading_jobs(id,paper_id,revision_id,state,progress,updated_at,params)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)"
            } else {
                "UPDATE paper_reading_jobs SET state=?4,progress=?5,updated_at=?6
                 WHERE id=?1 AND paper_id=?2 AND revision_id=?3 AND params=?7
                   AND state IN ('queued','parsing','translating')"
            };
            let changed = c.execute(sql, params![
                self.job.id, p.paper_id, p.revision_id, self.job.state,
                progress, now_iso(), serde_json::to_string(p).map_err(db)?
            ]).map_err(db)?;
            if changed!=1 {
                return Err(conflict("阅读任务已结束"));
            }
            Ok(())
        })
    }
}

fn latest(l: &Literature, project: &str, paper: &str, revision: &str) -> Result<Option<Saved>> {
    l.project_handle(project)?.with_app(|c| {
        linked(c, project, paper)?;
        let row = c
            .query_row(
                "SELECT id,state,params,progress FROM paper_reading_jobs
             WHERE paper_id=? AND revision_id=? ORDER BY rowid DESC LIMIT 1",
                params![paper, revision],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(db)?;
        let Some((id, state, params, progress)) = row else {
            return Ok(None);
        };
        let Ok(s) = serde_json::from_str::<Saved>(&progress) else {
            return Ok(None);
        };
        if s.job.id != id
            || !is_valid_id(&id)
            || s.job.state != state
            || s.params.project_id != project
            || s.params.paper_id != paper
            || s.params.revision_id != revision
            || !s.params.valid()
            || serde_json::to_string(&s.params).map_err(db)? != params
        {
            return Ok(None);
        }
        Ok(Some(s))
    })
}

fn status(l: &Literature, project: &str, paper: &str, revision: &str) -> Result {
    // Poll just the public job, without copying translated passages over IPC.
    l.project_handle(project)?.with_app(|c| {
        linked(c, project, paper)?;
        let raw: Option<String> = c
            .query_row(
                "SELECT progress -> '$.job' FROM paper_reading_jobs
            WHERE paper_id=? AND revision_id=? ORDER BY rowid DESC LIMIT 1",
                params![paper, revision],
                |r| r.get(0),
            )
            .optional()
            .map_err(db)?
            .flatten();
        Ok(json!(raw.and_then(|s| serde_json::from_str::<Job>(&s).ok())))
    })
}

impl LibraryHandlers {
    pub(super) fn generation_command(&self, w: &WorkspaceId, channel: &str, m: &Args) -> Result {
        let l = self.literature(w);
        match channel {
            "literature.reading.configure" => {
                reject_unknown(m, &["token"], channel)?;
                let token = token_entry(&l)?;
                let vault = self.generation.vault();
                match m.get("token") {
                    None => {}
                    Some(Value::Null) => {
                        vault.delete(&token)?;
                    }
                    Some(Value::String(v))
                        if !v.trim().is_empty()
                            && v.trim().len() <= 8192
                            && v.trim().bytes().all(|b| b.is_ascii_graphic()) =>
                    {
                        vault.set(&token, v.trim())?
                    }
                    _ => return Err(invalid("MinerU 令牌无效", "token")),
                }
                let configured = vault.get(&token)?.is_some();
                let model = ChatModel::current(l.session)
                    .map(|v| v.label())
                    .unwrap_or_default();
                Ok(json!({"configured":configured,"model":model}))
            }
            "literature.reading.start" => self.start_reading(&l, Params::parse(m)?),
            "literature.reading.cancel" | "literature.reading.status" => {
                reject_unknown(m, &["projectId", "paperId", "revisionId"], channel)?;
                let project = required_id(m, "projectId")?;
                let paper = required_id(m, "paperId")?;
                let revision = required_id(m, "revisionId")?;
                if channel.ends_with(".cancel") {
                    self.stop_reading(&l, &project, &paper, Some(&revision))?;
                }
                status(&l, &project, &paper, &revision)
            }
            _ => Err(bad("未知的阅读命令")),
        }
    }

    fn start_reading(&self, l: &Literature, mut p: Params) -> Result {
        let mut workers = self.generation.running.lock().map_err(db)?;
        l.require_active(&p.project_id)?;
        let source = p.file(l, &p.revision_id)?;
        if source["kind"] != "pdf" || source["removed"] == true {
            return Err(bad("源 PDF 无效"));
        }
        let profile = if p.translate {
            let model = ChatModel::current(l.session)?;
            let label = model.label();
            if p.model
                .as_deref()
                .is_some_and(|s| !s.is_empty() && s != label)
            {
                return Err(conflict("Translation model changed"));
            }
            p.model = Some(label);
            Some(model.fingerprint())
        } else {
            p.model = None;
            None
        };
        let previous = latest(l, &p.project_id, &p.paper_id, &p.revision_id)?;
        if let Some(active) = previous.as_ref().filter(|s| s.job.active()) {
            return if active.matches(&p, &profile) {
                Ok(json!(active.job))
            } else {
                Err(conflict("当前 PDF 已有不同的阅读任务"))
            };
        }
        let document = if p.reparse {
            None
        } else if let Some(id) = &p.document_id {
            Some(p.file(l, id)?)
        } else {
            p.child(l, "document", &p.revision_id)?
                .filter(|v| v["missing"] != true)
        };
        if let Some(doc) = &document {
            if doc["kind"] != "document"
                || doc["parentRevision"] != p.revision_id
                || doc["removed"] == true
                || doc["missing"] == true
            {
                return Err(bad("阅读版与源 PDF 不匹配或已不可用"));
            }
        } else if source["missing"] == true || source["size"].as_u64().unwrap_or(u64::MAX) > MAX_PDF
        {
            return Err(bad("MinerU 需要不超过 200 MB 的 PDF 文件"));
        }
        let job = Job {
            id: new_id(),
            state: "queued".into(),
            model: p.model.clone(),
            glossary: p.glossary.clone(),
            document_id: document.as_ref().map(|v| text(v, "revisionId").into()),
            ..Job::default()
        };
        let mut saved = Saved {
            job,
            params: p,
            profile,
            batch: None,
            source_hash: text(&source, "hash").into(),
            document_hash: document.as_ref().map(|v| text(v, "hash").into()),
            completed: Vec::new(),
        };
        let token = token_entry(l)?;
        let vault = self.generation.vault();
        let old = previous.as_ref().filter(|prior| prior.retry_batch());
        if let Some(prior) = old {
            if !saved.params.reparse
                && document.is_none()
                && prior.source_hash == saved.source_hash
                && vault.get(&permit_entry(&token, &prior.job.id))? == Some(prior.permit())
            {
                saved.batch = prior.batch.clone();
            }
        }
        let permit = permit_entry(&token, &saved.job.id);
        if saved.batch.is_some() || saved.job.document_id.is_some() && saved.params.translate {
            vault.set(&permit, &saved.permit())?;
        }
        if let Err(e) = saved.save(l, true) {
            let _ = vault.delete(&permit);
            return Err(e);
        }
        if let Some(old) = old {
            let _ = vault.delete(&permit_entry(&token, &old.job.id));
        }
        let job = json!(saved.job);
        self.launch_reading(l, saved, &mut workers, false)?;
        Ok(job)
    }

    pub(super) fn cancel_reading_paper(
        &self,
        w: &WorkspaceId,
        project: &str,
        paper: &str,
    ) -> Result<()> {
        self.stop_reading(&self.literature(w), project, paper, None)
    }

    // Removing supplemental material must not cancel work on another PDF.
    pub(super) fn cancel_attachment_jobs(
        &self,
        l: &Literature,
        project: &str,
        paper: &str,
        id: &str,
    ) -> Result<()> {
        let revisions = l.project_handle(project)?.with_app(|c| {
            linked(c, project, paper)?;
            rows(
                c,
                "SELECT DISTINCT j.revision_id FROM paper_reading_jobs j
                 JOIN paper_attachments a ON a.paper_id=j.paper_id
                 JOIN paper_attachment_revisions r ON r.attachment_id=a.id
                 WHERE j.paper_id=? AND a.id=? AND j.state IN ('queued','parsing','translating')
                 AND r.id IN (j.revision_id, json_extract(j.progress,'$.job.documentId'),
                              json_extract(j.progress,'$.job.translationId'))",
                params![paper, id],
                |r| r.get::<_, String>(0),
            )
        })?;
        for revision in revisions {
            self.stop_reading(l, project, paper, Some(&revision))?
        }
        Ok(())
    }

    fn stop_reading(
        &self,
        l: &Literature,
        project: &str,
        paper: &str,
        revision: Option<&str>,
    ) -> Result<()> {
        let mut workers = self.generation.running.lock().map_err(db)?;
        let token = token_entry(l)?;
        let ids=l.write(project,|c|{
            linked(c,project,paper)?;
            rows(c,"UPDATE paper_reading_jobs SET state='cancelled',
                progress=json_set(json_remove(progress,'$.completed'),'$.job.state','cancelled'),updated_at=?1
                WHERE paper_id=?2 AND (?3 IS NULL OR revision_id=?3) AND state IN ('queued','parsing','translating')
                RETURNING id",params![now_iso(),paper,revision],|r|r.get::<_,String>(0))
        })?;
        for id in ids.into_iter().filter(|id| is_valid_id(id)) {
            if let Some(stop) = workers.remove(&id) {
                stop.store(true, Ordering::Release);
            }
            let _ = self.generation.vault().delete(&permit_entry(&token, &id));
        }
        Ok(())
    }

    pub(super) fn resume_reading(&self, w: &WorkspaceId) {
        let Ok(mut workers) = self.generation.running.lock() else {
            return;
        };
        let Ok(projects) = self.session.projects(w, false) else {
            return;
        };
        let l = self.literature(w);
        for project in projects {
            let p = &project.project_id;
            let Ok(handle) = l.project_handle(p) else {
                continue;
            };
            let Ok(active) = handle.with_app(|c| {
                rows(
                    c,
                    "SELECT id,paper_id,revision_id FROM paper_reading_jobs
                       WHERE state IN ('queued','parsing','translating')",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
            }) else {
                continue;
            };
            for (id, paper, revision) in active {
                if workers.contains_key(&id) {
                    continue;
                }
                if let Ok(Some(s)) = latest(&l, p, &paper, &revision) {
                    if s.job.id == id {
                        let _ = self.launch_reading(&l, s, &mut workers, true);
                        continue;
                    }
                }
                // Invalid or obsolete rows cannot request work or block a fresh start.
                let _=l.write(p,|c|{
                    let job=json!({"id":id,"state":"failed","percent":0,"error":"Processing permission expired"});
                    c.execute("UPDATE paper_reading_jobs SET state='failed',progress=?,updated_at=? WHERE id=?",
                        params![json!({"job":job}).to_string(),now_iso(),id]).map_err(db)?;
                    Ok(())
                });
            }
        }
    }

    fn launch_reading(
        &self,
        l: &Literature,
        mut s: Saved,
        workers: &mut Workers,
        resume: bool,
    ) -> Result<()> {
        let id = s.job.id.clone();
        let project = s.params.project_id.clone();
        let token = token_entry(l)?;
        let permit = permit_entry(&token, &id);
        let session = self.session.clone();
        let workspace = l.workspace.clone();
        let generation = self.generation.clone();
        let live = Arc::downgrade(&self.lifetime);
        let stop = Arc::new(AtomicBool::new(false));
        workers.insert(id.clone(), stop.clone());
        let spawned = std::thread::Builder::new()
            .name(format!("reading-{id}"))
            .spawn(move || {
                let task = Task {
                    l: Literature {
                        session: &session,
                        workspace: &workspace,
                    },
                    generation: &generation,
                    live,
                    stop: &stop,
                    token,
                    permit,
                };
                let outcome = task.run(&mut s, resume);
                let mut workers = generation.running.lock().unwrap_or_else(|e| e.into_inner());
                if stop.load(Ordering::Acquire) {
                    return;
                }
                workers.remove(&s.job.id);
                if task.live.strong_count() == 0 || session.ensure_generation(&workspace).is_err() {
                    return;
                }
                if let Err(e) = outcome {
                    s.job.state = "failed".into();
                    s.job.error = Some(public_error(&e, s.job.document_id.is_some()));
                    s.completed.clear();
                    if s.retry_batch() {
                        if generation.vault().set(&task.permit, &s.permit()).is_err() {
                            let _ = generation.vault().delete(&task.permit);
                        }
                    } else {
                        let _ = generation.vault().delete(&task.permit);
                    }
                    let _ = s.save(&task.l, false);
                }
            });
        if let Err(e) = spawned {
            workers.remove(&id);
            let _ = self
                .generation
                .vault()
                .delete(&permit_entry(&token_entry(l)?, &id));
            l.write(&project,|c|{
                c.execute("UPDATE paper_reading_jobs SET state='failed',updated_at=?,
                    progress=json_set(progress,'$.job.state','failed','$.job.error','Reading service unavailable')
                    WHERE id=?",params![now_iso(),id]).map_err(db)?;
                Ok(())
            })?;
            return Err(db(e));
        }
        Ok(())
    }
}

fn public_error(error: &AppError, translated: bool) -> String {
    static SAFE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r"^(MinerU (error (A[0-9]{4}|-?[0-9]{1,8})|HTTP [0-9]{3}|connection failed|token missing|parsing failed|timed out|content list is missing)|Translation model changed|Processing permission expired|Upload interrupted)$"
    ).unwrap()
    });
    if SAFE.is_match(error.message()) {
        return error.message().into();
    }
    if !translated {
        return "Parsing failed".into();
    }
    match error
        .details()
        .and_then(|v| v.get("kind"))
        .and_then(Value::as_str)
    {
        Some(
            kind @ ("auth" | "rate_limited" | "model_not_found" | "network" | "invalid_request"
            | "server_error"),
        ) => format!("Translation failed ({kind})"),
        _ => "Translation failed".into(),
    }
}

struct Task<'a> {
    l: Literature<'a>,
    generation: &'a Generation,
    live: Weak<()>,
    stop: &'a AtomicBool,
    token: KeyringEntry,
    permit: KeyringEntry,
}

impl Task<'_> {
    fn check_source(&self, p: &Params, hash: &str) -> Result<()> {
        if self.stop.load(Ordering::Acquire) || self.live.strong_count() == 0 {
            return Err(conflict("阅读任务已停止"));
        }
        self.l.require_active(&p.project_id)?;
        let source = p.file(&self.l, &p.revision_id)?;
        if source["removed"] == true || source["kind"] != "pdf" || source["hash"] != hash {
            return Err(conflict("源 PDF 已改变"));
        }
        Ok(())
    }
    fn check(&self, s: &Saved) -> Result<()> {
        self.check_source(&s.params, &s.source_hash)?;
        if let Some(id) = &s.job.document_id {
            let doc = s.params.file(&self.l, id)?;
            if doc["removed"] == true
                || doc["kind"] != "document"
                || doc["parentRevision"] != s.params.revision_id
                || doc["hash"].as_str() != s.document_hash.as_deref()
            {
                return Err(conflict("阅读版已改变"));
            }
        }
        Ok(())
    }

    fn checkpoint(&self, s: &Saved, authorize: bool) -> Result<()> {
        let _lock = self.generation.running.lock().map_err(db)?;
        self.check(s)?;
        if authorize {
            self.generation.vault().set(&self.permit, &s.permit())?;
        }
        s.save(&self.l, false)
    }

    fn run(&self, s: &mut Saved, resume: bool) -> Result<()> {
        self.check(s)?;
        if resume {
            if s.batch.is_none() && s.job.document_id.is_none() {
                return Err(conflict("Upload interrupted"));
            }
            if self.generation.vault().get(&self.permit)? != Some(s.permit()) {
                return Err(conflict("Processing permission expired"));
            }
        }
        if s.params.translate {
            self.chat_model(s)?;
        }
        if s.job.document_id.is_none() {
            let document = self.parse(s)?;
            let _lock = self.generation.running.lock().map_err(db)?;
            self.check(s)?;
            let p = &s.params;
            let old = p.child(&self.l, "document", &p.revision_id)?;
            let file = self.l.derive(
                &p.project_id,
                &p.paper_id,
                "document",
                &document,
                &p.revision_id,
                old.as_ref().map(|v| text(v, "id")),
            )?;
            s.job.document_id = Some(text(&file, "revisionId").into());
            s.document_hash = Some(text(&file, "hash").into());
            if p.translate {
                self.generation.vault().set(&self.permit, &s.permit())?;
                s.save(&self.l, false)?;
            } else {
                return self.finish(s);
            }
        }
        let translation = if s.params.translate {
            Some(self.translate(s)?)
        } else {
            None
        };
        let _lock = self.generation.running.lock().map_err(db)?;
        self.check(s)?;
        if let Some((translation, replace)) = translation {
            let p = &s.params;
            let doc = s
                .job
                .document_id
                .as_deref()
                .ok_or_else(|| bad("缺少阅读版"))?;
            let file = self.l.derive(
                &p.project_id,
                &p.paper_id,
                "translation",
                &translation,
                doc,
                replace.as_deref(),
            )?;
            s.job.translation_id = Some(text(&file, "revisionId").into());
        }
        self.finish(s)
    }

    fn finish(&self, s: &mut Saved) -> Result<()> {
        s.completed.clear();
        s.job.state = if s.job.failed.unwrap_or_default() > 0 {
            "partial"
        } else {
            "done"
        }
        .into();
        s.job.percent = 100;
        s.save(&self.l, false)?;
        let _ = self.generation.vault().delete(&self.permit);
        Ok(())
    }

    fn parse(&self, s: &mut Saved) -> Result {
        s.job.state = "parsing".into();
        self.checkpoint(s, false)?;
        let key = self
            .generation
            .vault()
            .get(&self.token)?
            .ok_or_else(|| external("MinerU token missing"))?;
        let p = s.params.clone();
        let hash = s.source_hash.clone();
        let prior = s.batch.clone();
        let file = if prior.is_some() {
            None
        } else {
            let path = self
                .l
                .attachment_path(&p.project_id, &p.paper_id, &p.revision_id)?;
            let mut data = Vec::new();
            std::fs::File::open(path)
                .map_err(db)?
                .take(MAX_PDF + 1)
                .read_to_end(&mut data)
                .map_err(db)?;
            // Bind the bytes actually sent, even if the path changed during the read.
            if data.len() as u64 > MAX_PDF
                || !data.starts_with(b"%PDF-")
                || crate::storage::sha256::hex_digest(&data) != hash
            {
                return Err(conflict("源 PDF 已改变"));
            }
            Some(data)
        };
        let service = MinerU {
            token: &key,
            revision: &p.revision_id,
            stop: self.stop,
            #[cfg(test)]
            local_port: self.generation.local_port,
        };
        service.parse(
            file,
            prior.as_deref(),
            || self.check_source(&p, &hash),
            |batch, percent| {
                let changed = s.batch.as_deref() != Some(batch);
                s.batch = Some(batch.to_owned());
                let percent = if p.translate {
                    percent.div_ceil(2)
                } else {
                    percent
                };
                s.job.percent = s.job.percent.max(percent);
                self.checkpoint(s, changed)
            },
        )
    }

    fn chat_model(&self, s: &Saved) -> Result<ChatModel> {
        let model = ChatModel::current(self.l.session)?;
        if s.job.model.as_deref() != Some(model.label().as_str())
            || s.profile.as_deref() != Some(model.fingerprint().as_str())
        {
            return Err(conflict("Translation model changed"));
        }
        Ok(model)
    }
}
