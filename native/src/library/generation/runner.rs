//! One worker per user action. Keep one PDF in memory at a time, and poll
//! every outstanding revision in a provider batch with one shared request.
use super::*;
use crate::library::mineru::{pause, BATCH_SIZE};
use std::time::Duration;

struct Work<'a> {
    task: Task<'a>,
    saved: Saved,
}
impl Work<'_> {
    fn active(&self) -> bool {
        !self.task.stop.load(Ordering::Acquire) && self.task.live.strong_count() != 0
    }
    fn complete(&mut self, outcome: Result<()>) {
        let task = &self.task;
        let generation = task.generation;
        let s = &mut self.saved;
        let mut workers = generation.running.lock().unwrap_or_else(|e| e.into_inner());
        if task.stop.load(Ordering::Acquire) {
            return;
        }
        workers.remove(&s.job.id);
        if task.live.strong_count() == 0
            || task.l.session.ensure_generation(task.l.workspace).is_err()
        {
            return;
        }
        if let Err(e) = outcome {
            s.job.state = "failed".into();
            s.job.error = Some(public_error(&e, s.job.document_id.is_some()));
            // Keep completed translations so a confirmed retry can resume.
            if !s.retry_batch() || generation.vault().set(&task.permit, &s.permit()).is_err() {
                let _ = generation.vault().delete(&task.permit);
            }
            let _ = s.save(&task.l, false);
        }
    }
    fn finish_document(&mut self) {
        if self.active() && self.saved.job.active() && self.saved.job.document_id.is_some() {
            let result = self.task.finish_reading(&mut self.saved);
            self.complete(result);
        }
    }

    fn progress(&mut self, id: &str, percent: u8) -> Result<()> {
        let s = &mut self.saved;
        let authorize = s.batch.is_none();
        let p = if s.params.translate {
            percent.div_ceil(2)
        } else {
            percent
        };
        if !authorize && s.job.percent >= p {
            return Ok(());
        }
        s.batch = Some(id.to_owned());
        s.job.percent = s.job.percent.max(p);
        self.task.checkpoint(s, authorize)
    }
    fn send(&mut self, service: &MinerU, url: &str, id: &str, multiple: bool) -> Result<()> {
        self.task.check(&self.saved)?;
        let bytes = batch::upload_data(&self.task.l, &self.saved.params, &self.saved.source_hash)?;
        self.task.check(&self.saved)?;
        service.upload(url, &bytes, self.task.stop)?;
        self.saved.multiple = multiple;
        self.progress(id, 10)
    }
    fn receive(&mut self, service: &MinerU, id: &str, data: &Value) -> Result<bool> {
        self.task.check(&self.saved)?;
        let revision = &self.saved.params.revision_id;
        let Some(item) = service.item(data, revision, self.saved.multiple)? else {
            return Ok(false);
        };
        match text(item, "state") {
            "failed" => {
                let code = item["err_code"].as_i64();
                if let Some(c @ (-30004..=-30001 | -60022..=-60001)) = code {
                    return Err(external(format!("MinerU error {c}")));
                }
                Err(external("MinerU parsing failed"))
            }
            "done" => {
                let doc = service.download(item, revision, self.task.stop)?;
                self.task.publish(&mut self.saved, doc)?;
                Ok(true)
            }
            "pending" | "waiting-file" | "uploading" | "running" | "converting" => {
                let progress = &item["extract_progress"];
                if let (Some(total), Some(pages)) = (
                    progress["total_pages"].as_f64(),
                    progress["extracted_pages"].as_f64(),
                ) {
                    if total > 0.0 && pages >= 0.0 {
                        self.progress(id, 10 + (85.0 * pages / total).round().min(85.0) as u8)?;
                    }
                }
                Ok(false)
            }
            _ => Err(external("Invalid MinerU result")),
        }
    }
}

fn parse_group(group: &mut [&mut Work<'_>], mode: Mode, prior: Option<String>) -> Result<()> {
    let first = &group[0].task;
    let generation = first.generation;
    // Concurrent dialogs share one queue for the IP-limited endpoint.
    let _lite = if mode == Mode::Lite {
        Some(generation.lite.lock().map_err(db)?)
    } else {
        None
    };
    let token = if mode.precision() {
        generation.vault().get(&first.token)?
    } else {
        None
    };
    let service = MinerU::new(
        mode,
        token,
        #[cfg(test)]
        generation.local_port,
    )?;
    let mut pending = Vec::new();
    for w in group.iter_mut() {
        w.saved.job.state = "parsing".into();
        match w.task.checkpoint(&w.saved, false) {
            Ok(()) => pending.push(&mut **w),
            Err(e) => w.complete(Err(e)),
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let id = if let Some(existing) = prior {
        existing
    } else {
        let ids = pending
            .iter()
            .map(|w| w.saved.params.revision_id.as_str())
            .collect::<Vec<_>>();
        let grant = service.grant(&ids, || pending.iter().any(|w| w.active()))?;
        let multiple = pending.len() > 1;
        let mut uploaded = Vec::new();
        for (w, url) in pending.into_iter().zip(&grant.urls) {
            match w.send(&service, url, &grant.id, multiple) {
                Ok(()) => uploaded.push(w),
                Err(e) => w.complete(Err(e)),
            }
        }
        pending = uploaded;
        grant.id
    };
    for _ in 0..450 {
        if pending.is_empty() {
            return Ok(());
        }
        let data = service.poll(&id, || pending.iter().any(|w| w.active()))?;
        pending.retain_mut(|w| match w.receive(&service, &id, &data) {
            Ok(false) => true,
            Ok(true) => {
                if !w.saved.params.translate {
                    w.complete(Ok(()));
                }
                false
            }
            Err(e) => {
                w.complete(Err(e));
                false
            }
        });
        if pending.is_empty() {
            return Ok(());
        }
        pause(Duration::from_secs(4), || {
            pending.iter().any(|w| w.active())
        })?;
    }
    Err(external("MinerU timed out"))
}

fn run(mut work: Vec<Work<'_>>, resume: bool) {
    // Keep parsing PDFs serially, but avoid waiting for a whole Batch window
    // before submitting the next document's translation.
    let mut translations = Vec::new();
    let mut groups: Vec<Vec<&mut Work<'_>>> = Vec::new();
    for w in &mut work {
        if let Err(e) = w.task.begin(&w.saved, resume) {
            w.complete(Err(e));
            continue;
        }
        if w.saved.job.document_id.is_some() {
            if w.saved.params.translate && w.task.chat_model(&w.saved).is_ok_and(|m| m.is_batch()) {
                translations.push(w);
            } else {
                w.finish_document();
            }
            continue;
        }
        let mode = w.saved.params.mode;
        let batch = &w.saved.batch;
        if let Some(group) = groups.last_mut().filter(|g| {
            mode.precision()
                && g.len() < BATCH_SIZE
                && g[0].saved.params.mode == mode
                && g[0].saved.batch == *batch
        }) {
            group.push(w);
        } else {
            groups.push(vec![w]);
        }
    }
    for mut group in groups {
        let prior = group[0].saved.batch.clone();
        let mode = group[0].saved.params.mode;
        if let Err(e) = parse_group(&mut group, mode, prior) {
            for w in &mut group {
                if w.saved.job.active() && w.saved.job.document_id.is_none() {
                    w.complete(Err(e.clone()));
                }
            }
        }
        // Immediate translations still finish before parsing the next group.
        for w in group {
            if w.saved.params.translate && w.task.chat_model(&w.saved).is_ok_and(|m| m.is_batch()) {
                translations.push(w);
            } else {
                w.finish_document();
            }
        }
    }
    for chunk in translations.chunks_mut(8) {
        std::thread::scope(|scope| {
            for w in chunk {
                scope.spawn(move || w.finish_document());
            }
        });
    }
}

impl LibraryHandlers {
    pub(super) fn launch_readings(
        &self,
        l: &Literature,
        jobs: Vec<Saved>,
        workers: &mut Workers,
        resume: bool,
    ) -> Result<()> {
        if jobs.is_empty() {
            return Ok(());
        }
        let token = token_entry(l)?;
        let session = self.session.clone();
        let workspace = l.workspace.clone();
        let generation = self.generation.clone();
        let live = Arc::downgrade(&self.lifetime);
        let ids = jobs
            .iter()
            .map(|s| (s.job.id.clone(), s.params.project_id.clone()))
            .collect::<Vec<_>>();
        let stops = jobs
            .iter()
            .map(|s| {
                let stop = Arc::new(AtomicBool::new(false));
                workers.insert(s.job.id.clone(), stop.clone());
                stop
            })
            .collect::<Vec<_>>();
        let spawned = std::thread::Builder::new()
            .name(format!("reading-{}", ids[0].0))
            .spawn(move || {
                let work = jobs
                    .into_iter()
                    .zip(&stops)
                    .map(|(s, stop)| Work {
                        task: Task {
                            l: Literature {
                                session: &session,
                                workspace: &workspace,
                            },
                            generation: &generation,
                            live: live.clone(),
                            stop,
                            permit: permit_entry(&token, &s.job.id),
                            token: token.clone(),
                        },
                        saved: s,
                    })
                    .collect();
                run(work, resume)
            });
        if let Err(e) = spawned {
            let token = token_entry(l)?;
            for (id, project) in ids {
                workers.remove(&id);
                let _ = self.generation.vault().delete(&permit_entry(&token, &id));
                l.write(&project,|c|{
                    c.execute("UPDATE paper_reading_jobs SET state='failed',updated_at=?,
                        progress=json_set(progress,'$.job.state','failed','$.job.error','Reading service unavailable')
                        WHERE id=?",params![now_iso(),id]).map_err(db)?;
                    Ok(())
                })?;
            }
            return Err(db(e));
        }
        Ok(())
    }
}
