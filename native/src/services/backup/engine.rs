//! A single lease covers flush, transfer and publication. Recovery keys and
//! derived encryption keys never enter job payloads or the SQLite audit log.
use super::vault::Vault;
use super::*;
use crate::contracts::{
    CancellationToken, CommandOutcome, Payload, RequestId, VerifiedWindow, WindowPolicy,
};
impl BackupEngine {
    pub fn with_object_store(mut self, store: Arc<dyn ObjectStore>) -> Self {
        self.store = store;
        self
    }
    pub fn command(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome, AppError> {
        if matches!(
            channel,
            "backup.status" | "backup.cancel" | "backup.disable"
        ) {
            if payload
                .as_value()
                .is_some_and(|v| !v.is_null() && !v.as_object().is_some_and(|o| o.is_empty()))
            {
                return Err(backup_error("No arguments expected"));
            }
            match channel {
                "backup.status" => return Ok(CommandOutcome::Data(self.status())),
                "backup.disable" => self.disable()?,
                _ => self.cancel()?,
            }
            return Ok(CommandOutcome::Empty);
        }
        let input = payload.object()?;
        let mut effective;
        let args = if ctx.mcp_principal().is_some_and(|(_, t, ro)| {
            !ro && matches!(
                t,
                "backup_save" | "backup_schedule" | "backup_list" | "backup_restore"
            )
        }) && !input.contains_key("remote")
            && !input.contains_key("recovery")
        {
            effective = self.scheduled()?;
            effective.extend(input.clone());
            &effective
        } else {
            input
        };
        let value = match channel {
            "backup.save" => self.save(ctx, args)?,
            "backup.list" | "backup.restore" => self.transfer(ctx, channel, args)?,
            _ => return Err(backup_error("Unknown backup command")),
        };
        Ok(CommandOutcome::Data(value))
    }
    fn begin(&self, ctx: &RequestContext) -> Result<CancellationToken, AppError> {
        ctx.check_cancelled()?;
        if self.core.session.current().as_ref() != ctx.workspace() {
            return Err(interrupted());
        }
        let token = CancellationToken::new();
        let mut state = self.core.lock();
        if state.active.is_some() {
            return Err(backup_error("Backup busy"));
        }
        state.active = Some(String::new());
        state.owner = ctx.workspace().cloned();
        state.cancel = Some(token.clone());
        state.done = 0;
        state.total = 0;
        Ok(token)
    }
    pub fn save(
        &self,
        ctx: &RequestContext,
        payload: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        self.run_save(ctx, payload, None)
    }
    pub(super) fn run_save(
        &self,
        ctx: &RequestContext,
        payload: &Map<String, Value>,
        prior: Option<&super::schedule::Plan>,
    ) -> Result<Value, AppError> {
        let (access, days) = parse_save(payload)?;
        let epoch = self.epoch();
        let token = self.begin(ctx)?;
        let result = (|| {
            let destination = if access.remote.cloud() {
                access.remote.validate_s3()?;
                None
            } else {
                Some(resolve_destination(&access.remote)?)
            };
            let flush = self.flush.as_ref().ok_or_else(|| {
                AppError::new(
                    ErrorCode::CapabilityInvalid,
                    "app.flush is required for backup",
                )
            })?;
            flush.confirm_backup()?;
            ctx.check_cancelled()?;
            token.check()?;
            let (id, root, _) = self.core.workspace()?;
            if Some(&id) != ctx.workspace() {
                return Err(interrupted());
            }
            if let Some(dest) = &destination {
                if dest.starts_with(&root) {
                    return Err(backup_error("Choose a separate backup destination"));
                }
                self.core.prepare_destination(dest)?;
                if dest
                    .canonicalize()
                    .map_err(io_error)?
                    .starts_with(root.canonicalize().map_err(io_error)?)
                {
                    return Err(backup_error("Choose a separate backup destination"));
                }
            }
            let projects = self.core.project_ids(&id)?;
            let mut bytes = collect_files(&root, &projects)?
                .values()
                .copied()
                .sum::<u64>()
                .saturating_add(file_len(&root.join("global.db")));
            for project in &projects {
                bytes = bytes.saturating_add(file_len(
                    &root.join("projects").join(project).join("project.db"),
                ))
            }
            self.core.check_space(
                destination.as_deref().unwrap_or(&std::env::temp_dir()),
                bytes,
            )?;
            let mut params = Map::new();
            if let Some(dest) = destination {
                params.insert("destination".into(), json!(dest));
                params.insert("recoveryHash".into(), json!(access.recovery_hash));
            } else {
                let vault = Vault::new(self.store.clone(), access.remote, payload, token.clone())?;
                let ticket = unique_id();
                self.core.lock().pending = Some((ticket.clone(), vault));
                params.insert("transfer".into(), json!(ticket));
            }
            let job = self.tracker.start(
                ctx,
                JobRequest {
                    kind: BACKUP_JOB.into(),
                    payload: params,
                },
            )?;
            self.core.lock().active = Some(job.as_str().to_owned());
            if token.is_cancelled() {
                let _ = self.tracker.cancel(job.as_str());
            }
            let terminal = self.tracker.wait(job.as_str())?;
            let value = terminal.value()?;
            token.check()?;
            self.core
                .session
                .ensure_generation(&id)
                .map_err(|e| to_app_error(&e))?;
            if let Some(days) = days {
                self.record(
                    &id,
                    payload,
                    days,
                    value["created"]
                        .as_str()
                        .ok_or_else(|| backup_error("Missing backup creation date"))?,
                    epoch,
                    prior,
                )?
            }
            Ok(value)
        })();
        self.core.finish_run(
            result
                .as_ref()
                .ok()
                .and_then(|x| x["created"].as_str())
                .map(str::to_owned),
            result.is_err(),
        );
        result
    }
    pub(super) fn request(&self) -> Result<RequestContext, AppError> {
        Ok(RequestContext::new(
            VerifiedWindow::verify("main", &WindowPolicy::default())?,
            self.core.session.current(),
            RequestId::next(),
            CancellationToken::new(),
        ))
    }
    pub fn list(&self, payload: &Map<String, Value>) -> Result<Value, AppError> {
        self.transfer(&self.request()?, "backup.list", payload)
    }
    pub fn restore(&self, payload: &Map<String, Value>) -> Result<Value, AppError> {
        self.transfer(&self.request()?, "backup.restore", payload)
    }
    fn transfer(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let restore = channel == "backup.restore";
        let access = parse_access(payload, if restore { &["target", "id"] } else { &[] })?;
        let token = self.begin(ctx)?;
        let result = (|| {
            if !access.remote.cloud() {
                return if restore {
                    self.restore_local(payload)
                } else {
                    self.list_local(payload)
                };
            }
            let vault = Vault::new(self.store.clone(), access.remote, payload, token)?;
            if restore {
                let arg = |k: &str| {
                    payload
                        .get(k)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| backup_error("Missing restore argument"))
                };
                vault.restore(&self.core, ctx, arg("id")?, Path::new(arg("target")?))
            } else {
                vault.list(ctx)
            }
        })();
        self.core.finish_run(None, result.is_err());
        result
    }
    pub fn cancel(&self) -> Result<(), AppError> {
        let current = self.core.session.current();
        let job = {
            let state = self.core.lock();
            if state.owner != current {
                return Ok(());
            }
            if let Some(token) = &state.cancel {
                token.cancel()
            }
            state.active.clone()
        };
        if let Some(id) = job.filter(|x| !x.is_empty()) {
            if let Err(e) = self.tracker.cancel(&id) {
                if e.code() != ErrorCode::Conflict {
                    return Err(e);
                }
            }
        }
        Ok(())
    }
    pub fn status(&self) -> Value {
        let current = self.core.session.current();
        let plan = self.plan();
        let error = plan.is_err() || self.schedule_failed();
        let plan = plan.ok().flatten();
        let state = self.core.lock();
        let visible = state.owner == current;
        let mut status = json!({"running":visible&&state.active.is_some(),"done":if visible{state.done}else{0},"total":if visible{state.total}else{0},"days":plan.as_ref().map_or(0,|p|p.days),"failed":error||(visible&&state.failed)});
        if let Some(last) = plan
            .map(|p| p.last)
            .or_else(|| state.last.clone().filter(|_| visible))
        {
            status["last"] = json!(last)
        }
        status
    }
}
pub(super) fn io_error(_: std::io::Error) -> AppError {
    backup_error("Backup file unavailable")
}
pub(super) fn interrupted() -> AppError {
    AppError::new(
        ErrorCode::Interrupted,
        "Backup cancelled or workspace changed",
    )
}
