//! Per-workspace schedule metadata. Only the rotating credential reference
//! goes to disk. The recovery key and cloud profile stay in the OS keyring.
use super::engine::io_error;
use super::*;
use crate::{
    services::credentials::{
        self, backup_account, backup_schedule_file, KeyringEntry, SecretStore, BACKUP_SERVICE,
    },
    storage::clock::{now_ms, parse_timestamp},
};
use std::{sync::Mutex, time::Duration};
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Plan {
    pub(super) days: u32,
    pub(super) last: String,
    #[serde(rename = "ref")]
    reference: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    credentials: Option<String>,
}
impl Plan {
    fn key(&self) -> KeyringEntry {
        KeyringEntry::new(
            BACKUP_SERVICE,
            self.credentials.as_ref().unwrap_or(&self.reference),
        )
    }
}
#[derive(Default)]
struct Timing {
    epoch: u64,
    retries: BTreeMap<String, i64>,
    failed: std::collections::BTreeSet<String>,
}
pub(super) struct Schedule {
    config: Option<PathBuf>,
    store: Option<Arc<dyn SecretStore>>,
    state: Mutex<Timing>,
}
fn unavailable() -> AppError {
    AppError::new(
        ErrorCode::SecretUnavailable,
        "Scheduled backup credential unavailable",
    )
}
fn unscheduled() -> AppError {
    backup_error("Backup saved without schedule")
}
impl Schedule {
    pub(super) fn new() -> Self {
        let config = if let Some(path) = std::env::var_os("RESEARCHOS_ISOLATED_ROOT") {
            Some(PathBuf::from(path).join("config.json"))
        } else {
            crate::shell::preferences::PreferencesStore::default_path()
                .ok()
                .map(|p| p.with_file_name("config.json"))
        };
        Self {
            config,
            store: None,
            state: Mutex::default(),
        }
    }
    fn secrets(&self) -> &dyn SecretStore {
        match &self.store {
            Some(store) => store.as_ref(),
            None => credentials::secrets(),
        }
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Timing> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}
impl BackupEngine {
    pub fn with_schedule_store(mut self, config: PathBuf, store: Arc<dyn SecretStore>) -> Self {
        self.schedule = Arc::new(Schedule {
            config: Some(config),
            store: Some(store),
            state: Mutex::default(),
        });
        self
    }
    pub(super) fn start_timer(&self) {
        let Some(flush) = &self.flush else { return };
        let core = Arc::downgrade(&self.core);
        let tracker = Arc::downgrade(&self.tracker);
        let schedule = Arc::downgrade(&self.schedule);
        let store = Arc::downgrade(&self.store);
        let flush = Arc::downgrade(flush);
        let _ = std::thread::Builder::new()
            .name("researchos-backup".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(60));
                let (Some(core), Some(tracker), Some(flush), Some(schedule), Some(store)) = (
                    core.upgrade(),
                    tracker.upgrade(),
                    flush.upgrade(),
                    schedule.upgrade(),
                    store.upgrade(),
                ) else {
                    break;
                };
                let engine = BackupEngine {
                    core,
                    tracker,
                    flush: Some(flush),
                    schedule,
                    store,
                };
                let _ = engine.tick_at(now_ms());
            });
    }
    pub(super) fn epoch(&self) -> u64 {
        self.schedule.lock().epoch
    }
    fn location(&self) -> Result<(PathBuf, String), AppError> {
        let root = self
            .core
            .session
            .root()
            .ok_or_else(|| AppError::new(ErrorCode::NotWorkspace, "Workspace closed"))?;
        let marker = fs::read(root.join(".researchos")).map_err(io_error)?;
        let config = self.schedule.config.as_deref().ok_or_else(unavailable)?;
        Ok((
            backup_schedule_file(config, &root, &marker),
            backup_account(&root, &marker, None)?,
        ))
    }
    pub(super) fn plan(&self) -> Result<Option<Plan>, AppError> {
        if self.core.session.current().is_none() {
            return Ok(None);
        }
        let (path, key) = self.location()?;
        let raw = match fs::read(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(unavailable()),
        };
        let plan: Plan = serde_json::from_slice(&raw).map_err(|_| unavailable())?;
        if plan.reference != key
            || !matches!(plan.days, 1 | 7)
            || parse_timestamp(&plan.last).is_none()
        {
            return Err(unavailable());
        }
        if let Some(id) = &plan.credentials {
            if !id
                .strip_prefix(&format!("{key}."))
                .is_some_and(|s| s.len() == 36 && uuid::Uuid::parse_str(s).is_ok())
            {
                return Err(unavailable());
            }
        }
        Ok(Some(plan))
    }
    pub(super) fn schedule_failed(&self) -> bool {
        self.location()
            .ok()
            .is_some_and(|(_, key)| self.schedule.lock().failed.contains(&key))
    }
    pub(super) fn scheduled(&self) -> Result<Map<String, Value>, AppError> {
        let id = self.core.session.current();
        let plan = self.plan()?.ok_or_else(unavailable)?;
        let data = self
            .schedule
            .secrets()
            .get(&plan.key())
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        let request: Map<String, Value> = serde_json::from_str(&data).map_err(|_| unavailable())?;
        parse_access(&request, &[]).map_err(|_| unavailable())?;
        if self.core.session.current() != id || self.plan()?.as_ref() != Some(&plan) {
            return Err(unavailable());
        }
        Ok(request)
    }
    pub(super) fn record(
        &self,
        id: &WorkspaceId,
        payload: &Map<String, Value>,
        days: u32,
        last: &str,
        epoch: u64,
        prior: Option<&Plan>,
    ) -> Result<(), AppError> {
        let mut state = self.schedule.lock();
        let current = || self.core.session.current().as_ref() == Some(id) && state.epoch == epoch;
        if !current() {
            return Err(unscheduled());
        }
        let (file, reference) = self.location().map_err(|_| unscheduled())?;
        let old = self.plan().map_err(|_| unscheduled())?;
        if prior.is_some() && old.as_ref() != prior {
            return Err(unscheduled());
        }
        let credentials = match prior {
            Some(p) => p.credentials.clone(),
            None => Some(format!("{reference}.{}", uuid::Uuid::new_v4())),
        };
        let plan = Plan {
            days,
            last: last.into(),
            reference: reference.clone(),
            credentials,
        };
        let secrets = self.schedule.secrets();
        if prior.is_none() {
            let raw =
                json!({"remote":payload["remote"],"recovery":payload["recovery"]}).to_string();
            secrets.set(&plan.key(), &raw).map_err(|_| unscheduled())?;
        }
        let result = (|| {
            let parent = file.parent().ok_or_else(unscheduled)?;
            fs::create_dir_all(parent).map_err(|_| unscheduled())?;
            let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| unscheduled())?;
            serde_json::to_writer(&mut tmp, &plan).map_err(|_| unscheduled())?;
            tmp.as_file().sync_all().map_err(|_| unscheduled())?;
            if !current() || self.plan().map_err(|_| unscheduled())? != old {
                return Err(unscheduled());
            }
            tmp.persist(file).map_err(|_| unscheduled())?;
            Ok(())
        })();
        if result.is_err() {
            if prior.is_none() {
                let _ = secrets.delete(&plan.key());
            }
            return result;
        }
        if prior.is_none() {
            if let Some(previous) = old {
                let _ = secrets.delete(&previous.key());
            }
        }
        state.failed.remove(&reference);
        state.retries.remove(&reference);
        state.epoch = state.epoch.wrapping_add(1);
        Ok(())
    }
    pub fn disable(&self) -> Result<(), AppError> {
        let mut state = self.schedule.lock();
        if self.core.session.current().is_none() {
            return Ok(());
        }
        let (path, key) = self.location()?;
        let plan = self.plan().ok().flatten();
        state.epoch = state.epoch.wrapping_add(1);
        state.failed.remove(&key);
        state.retries.remove(&key);
        if path.exists() {
            fs::remove_file(path).map_err(io_error)?;
        }
        if let Some(plan) = plan {
            self.schedule
                .secrets()
                .delete(&plan.key())
                .map_err(|_| backup_error("Schedule stopped. Keyring unavailable"))?;
        }
        self.core.lock().failed = false;
        Ok(())
    }
    /// Invoked every minute. Failure defers a retry for this workspace for one hour.
    pub fn tick_at(&self, millis: i64) -> Result<bool, AppError> {
        if self.core.lock().active.is_some() {
            return Ok(false);
        }
        let request = self.request()?;
        let Some(plan) = self.plan()? else {
            return Ok(false);
        };
        if millis
            < parse_timestamp(&plan.last)
                .ok_or_else(unavailable)?
                .saturating_add(plan.days as i64 * 86_400_000)
        {
            return Ok(false);
        }
        let epoch = {
            let mut state = self.schedule.lock();
            if state
                .retries
                .get(&plan.reference)
                .is_some_and(|next| *next > millis)
            {
                return Ok(false);
            }
            state
                .retries
                .insert(plan.reference.clone(), millis.saturating_add(3_600_000));
            state.epoch
        };
        let run = (|| {
            let mut input = self.scheduled()?;
            if epoch != self.epoch() || self.plan()?.as_ref() != Some(&plan) {
                return Ok(false);
            }
            input.insert("days".into(), json!(plan.days));
            self.run_save(&request, &input, Some(&plan))?;
            Ok(true)
        })();
        if run.is_err() && epoch == self.epoch() {
            self.schedule.lock().failed.insert(plan.reference);
        }
        run
    }
}
