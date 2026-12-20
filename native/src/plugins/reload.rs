//! Each live plugin watches just the manifest and its two script entries.
//! Timers hold weak references so closing a workspace also releases the host.
use super::*;
use std::{
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, SystemTime},
};

fn state(paths: &[PathBuf]) -> Vec<Option<(SystemTime, u64)>> {
    paths
        .iter()
        .map(|p| {
            let m = p.symlink_metadata().ok()?;
            Some((m.modified().ok()?, m.len()))
        })
        .collect()
}
impl PluginHandler {
    pub(super) fn unwatch(&self, id: &str) {
        if let Ok(mut map) = self.watching.lock() {
            map.remove(id);
        }
    }
    pub(super) fn watch(&self, workspace: &WorkspaceId, installed: &InstalledPlugin, pid: u32) {
        let id = installed.manifest.id.clone();
        let mut paths = vec![
            installed.dir.join("manifest.json"),
            installed.main_path.clone(),
        ];
        paths.extend(installed.renderer_path.clone());
        let mut snapshot = state(&paths);
        let (cancel, rx) = mpsc::channel();
        if let Ok(mut watchers) = self.watching.lock() {
            watchers.insert(id.clone(), cancel);
        } else {
            return;
        }
        let weak = Arc::downgrade(&self.core);
        let market = self.market.clone();
        let workspace = workspace.clone();
        thread::spawn(move || {
            let mut changed = false;
            loop {
                let delay = if changed { 300 } else { 500 };
                if !matches!(
                    rx.recv_timeout(Duration::from_millis(delay)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    return;
                }
                let current = state(&paths);
                if snapshot != current {
                    snapshot = current;
                    changed = true;
                    continue;
                }
                if !changed {
                    continue;
                }
                let Some(core) = weak.upgrade() else { return };
                let this = PluginHandler { core, market };
                let Ok(_guard) = this.lifecycle.write() else {
                    return;
                };
                let w = &workspace;
                if this.session.current().as_ref() != Some(w)
                    || this.router.check_workspace(w).is_err()
                    || this.host_instance().and_then(|h| h.pid(&id)) != Some(pid)
                    || !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty))
                {
                    return;
                }
                if let Err(error) = this.reload(w, &id) {
                    let _ = this.store.set_enabled(w, &id, false, Some(error.message()));
                    let _ = this.stop_runtime(&id, "reload error");
                    this.changed(&id, Some(false));
                }
                return;
            }
        });
    }
    fn reload(&self, w: &WorkspaceId, id: &str) -> Result<(), AppError> {
        let (mut row, package) = self.load(w, id)?;
        if !row.enabled {
            return Ok(());
        }
        let m = &package.manifest;
        let escalated = m.permissions.iter().any(|s| !row.permissions.contains(s));
        self.stop_runtime(id, "reload")?;
        self.store.preserve_activation(w, &row, m)?;
        let updated = m.snapshot();
        let same_triggers =
            row.contributions.get("activationEvents") == updated.get("activationEvents");
        row.name = m.name.clone();
        row.version = m.version.clone();
        row.description = m.description.clone();
        row.renderer = m.renderer.clone();
        row.permissions = m.permissions.clone();
        row.granted.retain(|p| row.permissions.contains(p));
        row.contributions = updated;
        row.enabled = false;
        row.updated_at = lifecycle::stamp();
        self.store.save(w, &row, false)?;
        if escalated {
            return Err(AppError::new(
                ErrorCode::UserConfirmationRequired,
                "plugin requests additional permissions after reload",
            ));
        }
        self.enable(
            w,
            &Payload::Value(json!({
                "pluginId": id,
                "permissions": row.granted,
                "networkDomains": row.network_domains
            })),
        )?;
        // A live, manually opened panel keeps its runtime through a source edit.
        // New triggers require a fresh activation decision.
        if same_triggers && !self.store.activation(w, &row)?.workspace {
            self.start(w, &package, "reload")?;
        }
        Ok(())
    }
    pub(super) fn schedule(&self, ctx: &RequestContext, reschedule: bool) {
        if self.router.shell.get().is_none()
            || std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some()
        {
            return;
        }
        let Some(w) = ctx.workspace().cloned() else {
            return;
        };
        let Ok(mut current) = self.scheduler.lock() else {
            return;
        };
        if !reschedule && current.as_ref().is_some_and(|(previous, _)| previous == &w) {
            return;
        }
        let interval = |v: &Value| match v["interval"].as_str() {
            Some("6h") => Some(Duration::from_secs(6 * 3600)),
            Some("12h") => Some(Duration::from_secs(12 * 3600)),
            Some("24h") => Some(Duration::from_secs(24 * 3600)),
            _ => None,
        };
        let (stop, rx) = mpsc::channel();
        *current = Some((w.clone(), stop));
        let Some(period) = self.market_settings(&w).ok().as_ref().and_then(interval) else {
            return;
        };
        let weak = Arc::downgrade(&self.core);
        let market = self.market.clone();
        let ctx = ctx.clone().with_cancellation(Default::default());
        thread::spawn(move || {
            let mut delay = if reschedule {
                period
            } else {
                Duration::from_secs(15)
            };
            while let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(delay) {
                let Some(core) = weak.upgrade() else { return };
                let this = PluginHandler {
                    core,
                    market: market.clone(),
                };
                let Ok(_guard) = this.lifecycle.write() else {
                    return;
                };
                if this.session.current().as_ref() != Some(&w)
                    || this.router.check_workspace(&w).is_err()
                    || !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty))
                {
                    return;
                }
                let Some(period) = this.market_settings(&w).ok().as_ref().and_then(interval) else {
                    return;
                };
                delay = period;
                let _ = this.remote_command(&ctx, "plugins.market.checkUpdates", &Payload::Absent);
            }
        });
    }
}
