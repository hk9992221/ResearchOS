//! Workspace plugin commands.
//!
//! Nothing here invents a second contract: the payload is three-state and is
//! validated key by key, identity comes from [`RequestContext::window`], and
//! every failure is an [`ErrorCode`]. A panel window never supplies its own
//! plugin id — it is read from the window label the native side assigned.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use serde_json::{json, Map, Value};

use crate::contracts::{
    AppError, AppEvent, CommandOutcome, ErrorCode, EventPort, Payload, RequestContext, WindowRole,
    WorkspaceId,
};
use crate::dispatch::DomainHandler;
use crate::storage::WorkspaceSession;

use super::activation::Policy;
use super::commands;
use super::host::{CrashSink, HostConfig, PluginHost, ScriptRpc};
use super::manifest::{self, InstalledPlugin};
use super::panel;
use super::permissions::{
    newly_granted_write_scopes, normalize_granted, normalize_network_domains, scopes_satisfied,
};
use super::ports::HostContextState;
use super::prompt::{answer_from_params, EventPromptPresenter, PromptBroker};
use super::rpc::RpcDeps;
use super::rpc::RpcRouter;
use super::storage::PluginStorage;
use super::store::{to_info, PluginRecord, PluginStore};

#[path = "lifecycle.rs"]
mod lifecycle;
#[path = "market.rs"]
mod market;
#[path = "registry.rs"]
mod registry;
#[path = "reload.rs"]
mod reload;
#[path = "validate.rs"]
mod validate;
pub const CHANNELS: &[&str] = &[
    "plugins.list",
    "plugins.market.install",
    "plugins.market.previewGithub",
    "plugins.market.installFromGithub",
    "plugins.market.detail",
    "plugins.market.update",
    "plugins.market.checkUpdates",
    "plugins.registries.list",
    "plugins.registries.add",
    "plugins.registries.remove",
    "plugins.market.settings.get",
    "plugins.market.settings.update",
    "plugins.market.search",
    "plugins.market.refresh",
    "plugins.install",
    "plugins.update",
    "plugins.uninstall",
    "plugins.grants.set",
    "plugins.setAutoUpdate",
    "plugins.host.context.set",
    "plugins.enable",
    "plugins.disable",
    "plugins.rpc.call",
    "plugins.activate",
    "plugins.activation.set",
    "plugins.readme",
    "plugins.settings.get",
    "plugins.settings.update",
    "plugins.commands.list",
    "plugins.prompt.respond",
];

fn invalid(message: impl Into<String>, field: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message).detail("field", field.to_owned())
}

fn required_string(map: &Map<String, Value>, key: &str) -> Result<String, AppError> {
    match map.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value.clone()),
        Some(Value::String(_)) => Err(invalid(format!("{key} must not be empty"), key)),
        Some(_) => Err(invalid(format!("{key} must be a string"), key)),
        None => Err(invalid(format!("{key} is required"), key)),
    }
}

fn optional_string_array(
    map: &Map<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, AppError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(value) => out.push(value.clone()),
                    _ => return Err(invalid(format!("{key} must hold strings"), key)),
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(invalid(format!("{key} must be an array"), key)),
    }
}

fn optional_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>, AppError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(invalid(format!("{key} must be a boolean"), key)),
    }
}

const CHANGED: &str = "plugins.changed";

fn event(kind: &str, plugin_id: &str, enabled: Option<bool>) -> Option<AppEvent> {
    let mut payload = Map::new();
    payload.insert("pluginId".into(), Value::String(plugin_id.to_owned()));
    if let Some(enabled) = enabled {
        payload.insert("enabled".into(), Value::Bool(enabled));
    }
    AppEvent::new(kind, payload).ok()
}

type StartSlot = Arc<OnceLock<Result<(), AppError>>>;

fn lock_error() -> AppError {
    AppError::new(ErrorCode::Internal, "plugin lifecycle lock is poisoned")
}

#[derive(Clone)]
pub struct PluginHandler {
    core: Arc<PluginState>,
    market: Arc<dyn super::MarketTransport>,
}
impl std::ops::Deref for PluginHandler {
    type Target = PluginState;
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}
#[doc(hidden)]
pub struct PluginState {
    watching: Arc<Mutex<std::collections::BTreeMap<String, std::sync::mpsc::Sender<()>>>>,
    scheduler: Mutex<Option<(WorkspaceId, std::sync::mpsc::Sender<()>)>>,
    lifecycle: RwLock<()>,
    starting: Mutex<HashMap<String, StartSlot>>,
    session: Arc<WorkspaceSession>,
    events: Arc<dyn EventPort>,
    store: Arc<PluginStore>,
    prompts: Arc<PromptBroker>,
    context: HostContextState,
    router: Arc<RpcRouter>,
    host: Mutex<Option<Arc<PluginHost>>>,
    host_config: Mutex<Option<HostConfig>>,
}

impl PluginHandler {
    /// Domain RPCs are resolved once the dispatcher attaches the registry.
    pub fn new(session: Arc<WorkspaceSession>, events: Arc<dyn EventPort>) -> Self {
        let mut deps = RpcDeps::unwired(Arc::clone(&session), Arc::clone(&events));
        deps.literature = Arc::new(super::ports::SessionLiterature(Arc::clone(&session)));
        Self::with_ports(session, events, deps)
    }

    pub fn with_ports(
        session: Arc<WorkspaceSession>,
        events: Arc<dyn EventPort>,
        rpc_deps: RpcDeps,
    ) -> Self {
        let store = Arc::new(PluginStore::new(Arc::clone(&session)));
        let storage = Arc::new(PluginStorage::new(Arc::clone(&session)));
        let prompts = Arc::new(PromptBroker::new(Arc::new(EventPromptPresenter::new(
            Arc::clone(&events),
        ))));
        let context = HostContextState::new();
        let router = Arc::new(RpcRouter::new(
            Arc::clone(&store),
            Arc::clone(&storage),
            context.clone(),
            Arc::clone(&prompts),
            rpc_deps,
        ));
        Self {
            market: Arc::new(super::http::HttpMarket),
            core: Arc::new(PluginState {
                watching: Default::default(),
                scheduler: Default::default(),
                session,
                events,
                store,
                prompts,
                context,
                router,
                host: Mutex::new(None),
                lifecycle: RwLock::new(()),
                starting: Mutex::new(HashMap::new()),
                host_config: Mutex::new(None),
            }),
        }
    }

    /// Injected host configuration (tests use short timeouts and an explicit
    /// Node path; production calls [`HostConfig::detect`] on first activation).
    pub fn set_host_config(&mut self, config: HostConfig) {
        if let Ok(mut slot) = self.host_config.lock() {
            *slot = Some(config);
        }
    }

    /// The live host, for the run report's PID and exit evidence.
    pub fn host_instance(&self) -> Option<Arc<PluginHost>> {
        self.host.lock().ok().and_then(|host| host.clone())
    }

    pub fn set_shell(&self, shell: Arc<dyn crate::shell::host::ShellHost>) {
        let _ = self.router.shell.set(shell);
    }
    pub fn set_market_transport(&mut self, transport: Arc<dyn super::MarketTransport>) {
        self.market = transport;
    }
    pub fn prompt_broker(&self) -> Arc<PromptBroker> {
        Arc::clone(&self.prompts)
    }

    /// Detect the runtime only when a script has to start.
    fn ensure_host(&self) -> Result<Arc<PluginHost>, AppError> {
        let mut guard = self
            .host
            .lock()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin host slot is poisoned"))?;
        if let Some(host) = guard.as_ref() {
            return Ok(Arc::clone(host));
        }
        let config = match self
            .host_config
            .lock()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin host config is poisoned"))?
            .clone()
        {
            Some(config) => config,
            None => HostConfig::detect()?,
        };
        let rpc: Arc<dyn ScriptRpc> = Arc::clone(&self.router) as Arc<dyn ScriptRpc>;
        let store = Arc::clone(&self.store);
        let events = Arc::clone(&self.events);
        let event_sink = Arc::clone(&self.events);
        let prompts = Arc::clone(&self.prompts);
        let watchers = Arc::clone(&self.watching);
        let watches = Arc::clone(&self.router.watches);
        let on_crash: CrashSink = Arc::new(
            move |workspace: &WorkspaceId, plugin_id: &str, reason: &str| {
                // A dead script can never answer its dialog; release the waiting
                // RPC instead of leaving it parked for the full interactive timeout.
                if let Ok(mut listeners) = watchers.lock() {
                    listeners.remove(plugin_id);
                }
                watches.release(Some(plugin_id), None, None);
                let _ = prompts.cancel_all(plugin_id);
                let _ = store.set_enabled(workspace, plugin_id, false, Some(reason));
                if let Some(event) = event(CHANGED, plugin_id, Some(false)) {
                    event_sink.emit(&event);
                }
            },
        );
        let host = Arc::new(PluginHost::new(config, rpc, events, on_crash));
        self.router.watches.bind(&host);
        *guard = Some(Arc::clone(&host));
        Ok(host)
    }

    fn workspace<'a>(&self, ctx: &'a RequestContext) -> Result<&'a WorkspaceId, AppError> {
        ctx.workspace().ok_or_else(|| {
            AppError::new(
                ErrorCode::NotWorkspace,
                "plugins are workspace scoped: open a workspace first",
            )
        })
    }

    fn load(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
    ) -> Result<(PluginRecord, InstalledPlugin), AppError> {
        let record = self.store.get(workspace, plugin_id)?;
        let dir = self.store.plugin_dir(plugin_id, &record)?;
        let installed = manifest::load(&dir)?;
        if installed.manifest.id != plugin_id {
            return Err(invalid(
                "manifest id does not match the installed plugin",
                "pluginId",
            ));
        }
        self.session
            .ensure_generation(workspace)
            .map_err(super::store::storage_error)?;
        Ok((record, installed))
    }

    fn info(&self, workspace: &WorkspaceId, plugin_id: &str) -> Result<Value, AppError> {
        let record = self.store.get(workspace, plugin_id)?;
        self.project(workspace, &record)
    }

    fn project(&self, workspace: &WorkspaceId, record: &PluginRecord) -> Result<Value, AppError> {
        let policy = self.store.activation(workspace, record)?;
        let mut info = to_info(record);
        info["activationMode"] = json!(policy.mode);
        info["backgroundApproved"] = json!(policy.background);
        if let Some(events) = record.contributions.get("activationEvents") {
            info["activationEvents"] = events.clone();
        }
        Ok(info)
    }

    fn register(
        &self,
        workspace: &WorkspaceId,
        record: &PluginRecord,
        installed: &InstalledPlugin,
    ) -> Result<Policy, AppError> {
        let manifest = &installed.manifest;
        let snapshot = manifest.snapshot();
        self.store
            .preserve_activation(workspace, record, manifest)?;
        if record.renderer != manifest.renderer {
            self.store
                .set_renderer(workspace, &record.id, manifest.renderer.as_deref())?;
        }
        if record.contributions != snapshot || !record.warnings.is_empty() && !record.enabled {
            self.store.set_runtime_state(
                workspace,
                &record.id,
                None,
                Some(&snapshot),
                (!record.enabled).then_some(&[]),
            )?;
        }
        Policy::load(&self.session, workspace, &record.id, &snapshot)
    }

    /// The session generation has already changed. Even equal plugin ids must use new children.
    pub fn workspace_changed(&self) {
        let Ok(_guard) = self.lifecycle.write() else {
            return;
        };
        if let Err(error) = self.clear_runtime() {
            eprintln!("plugin cleanup failed: {}", error.message());
            return;
        }
        self.context
            .set_workspace_name(self.session.status().map(|s| s.name).unwrap_or_default());
        let Some(workspace) = self.session.current() else {
            return;
        };
        let Ok(records) = self.store.list(&workspace) else {
            return;
        };
        let mut eager = Vec::new();
        let began = std::time::Instant::now();
        for record in records.iter().filter(|record| record.enabled) {
            match self
                .load(&workspace, &record.id)
                .and_then(|(_, installed)| self.register(&workspace, record, &installed))
            {
                Ok(policy) if policy.workspace => eager.push(record.id.clone()),
                Ok(_) => {}
                Err(error) => {
                    let _ = self.store.set_enabled(
                        &workspace,
                        &record.id,
                        false,
                        Some(error.message()),
                    );
                }
            }
        }
        eprintln!(
            "plugins workspace registration_ms={} eager={}",
            began.elapsed().as_millis(),
            eager.len()
        );
        if eager.is_empty() {
            return;
        }
        let handler = self.clone();
        std::thread::spawn(move || {
            for id in eager {
                let Ok(_guard) = handler.lifecycle.read() else {
                    return;
                };
                if handler.router.check_workspace(&workspace).is_err()
                    || handler.session.current().as_ref() != Some(&workspace)
                {
                    return;
                }
                let Ok((record, installed)) = handler.load(&workspace, &id) else {
                    continue;
                };
                if record.enabled
                    && handler
                        .store
                        .activation(&workspace, &record)
                        .is_ok_and(|p| p.workspace)
                {
                    let _ = handler.start(&workspace, &installed, "onWorkspaceOpen");
                }
            }
        });
    }

    /// Concurrent first callers share both a successful start and a failed attempt.
    fn start(
        &self,
        workspace: &WorkspaceId,
        installed: &InstalledPlugin,
        trigger: &str,
    ) -> Result<(), AppError> {
        let id = &installed.manifest.id;
        let slot = self
            .starting
            .lock()
            .map_err(|_| lock_error())?
            .entry(id.clone())
            .or_default()
            .clone();
        let result = slot
            .get_or_init(|| {
                let start = || -> Result<(), AppError> {
                    self.session
                        .ensure_generation(workspace)
                        .map_err(super::store::storage_error)?;
                    let host = self.ensure_host()?;
                    if host.is_running(id) {
                        return Ok(());
                    }
                    let report = host.start(
                        workspace,
                        id,
                        &installed.main_path,
                        &installed.manifest.version,
                    )?;
                    self.watch(workspace, installed, report.pid);
                    eprintln!(
                        "plugin {id} trigger={trigger} startup_ms={} rss_bytes={:?} running={}",
                        report.startup_ms,
                        super::host::resident_bytes(report.pid),
                        host.running_ids().len()
                    );
                    Ok(())
                };
                let outcome = start();
                if outcome.is_err() {
                    let _ = self.stop_runtime(id, "activation failed");
                }
                if outcome.is_err()
                    || self
                        .store
                        .get(workspace, id)
                        .is_ok_and(|r| r.last_error.is_some())
                {
                    let _ = self.store.set_runtime_state(
                        workspace,
                        id,
                        outcome.as_ref().err().map(AppError::message),
                        None,
                        None,
                    );
                    self.changed(id, Some(true));
                }
                outcome
            })
            .clone();
        let mut starting = self.starting.lock().map_err(|_| lock_error())?;
        if starting
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, &slot))
        {
            starting.remove(id);
        }
        result
    }

    fn activate(
        &self,
        ctx: &RequestContext,
        payload: &Payload,
    ) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let map = payload.object()?;
        let plugin_id = required_string(map, "pluginId")?;
        let kind = required_string(map, "kind")?;
        let id = required_string(map, "id")?;
        let (record, installed) = self.load(workspace, &plugin_id)?;
        let manifest = &installed.manifest;
        let policy = self.store.activation(workspace, &record)?;
        let available = match kind.as_str() {
            "command" => commands::list(std::slice::from_ref(&record))?
                .iter()
                .any(|row| row["id"] == id),
            "panel" => manifest
                .sidebar()?
                .iter()
                .chain(manifest.inspector()?.iter())
                .any(|slot| {
                    slot.id == id
                        && scopes_satisfied(
                            slot.permissions.as_deref().unwrap_or_default(),
                            &record.granted,
                        )
                }),
            _ => return Err(invalid("unknown activation kind", "kind")),
        };
        let running = self
            .host_instance()
            .is_some_and(|host| host.is_running(&plugin_id));
        if !record.enabled
            || !available
            || (!running
                && !policy.matches_entry(manifest.activation_events.as_deref(), &kind, &id))
        {
            return Err(AppError::new(
                ErrorCode::Forbidden,
                "plugin entry is unavailable",
            ));
        }
        self.start(workspace, &installed, &kind)?;
        if kind == "command"
            && !self.ensure_host()?.emit_event(
                &plugin_id,
                &json!({
                    "type": "plugin.command", "payload": { "commandId": id }
                }),
            )
        {
            return Err(AppError::new(
                ErrorCode::ExternalUnavailable,
                "plugin command could not be delivered",
            ));
        }
        Ok(CommandOutcome::data(json!({"activated": true})))
    }

    fn set_activation(
        &self,
        ctx: &RequestContext,
        payload: &Payload,
    ) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let map = payload.object()?;
        let id = required_string(map, "pluginId")?;
        let mode = required_string(map, "mode")?;
        let confirmed = optional_bool(map, "confirmBackground")?.unwrap_or(false);
        let (record, installed) = self.load(workspace, &id)?;
        let setting = Policy::setting(
            &mode,
            installed.manifest.activation_events.as_deref(),
            confirmed,
        )?;
        self.store.set_activation(workspace, &id, setting)?;
        if record.enabled {
            self.stop_runtime(&id, "activation changed")?;
            if self.register(workspace, &record, &installed)?.workspace {
                self.start(workspace, &installed, "onWorkspaceOpen")?;
            }
        }
        self.changed(&id, Some(record.enabled));
        Ok(CommandOutcome::data(self.info(workspace, &id)?))
    }

    fn broadcast(&self, workspace: &WorkspaceId, kind: &str, payload: Value) {
        let Ok(records) = self.store.list(workspace) else {
            return;
        };
        let target = format!("onEvent:{kind}");
        let value = json!({"type": kind, "payload": payload});
        for record in records.iter().filter(|record| record.enabled) {
            let running = self
                .host_instance()
                .is_some_and(|host| host.is_running(&record.id));
            if !running {
                let approved = record
                    .contributions
                    .get("activationEvents")
                    .and_then(Value::as_array)
                    .is_some_and(|list| list.iter().any(|event| event == &target))
                    && self
                        .store
                        .activation(workspace, record)
                        .is_ok_and(|policy| policy.background);
                if !approved {
                    continue;
                }
                let Ok((_, installed)) = self.load(workspace, &record.id) else {
                    continue;
                };
                if self.start(workspace, &installed, &target).is_err() {
                    continue;
                }
            }
            if let Some(host) = self.host_instance() {
                host.emit_event(&record.id, &value);
            }
            if let Ok(message) = AppEvent::new(
                "plugins.event",
                Map::from_iter([
                    ("pluginId".into(), json!(record.id)),
                    ("event".into(), value.clone()),
                ]),
            ) {
                self.events.emit(&message);
            }
        }
    }

    // ---------------------------------------------------------------- list

    fn list(&self, ctx: &RequestContext) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let records = self.store.list(workspace)?;
        if let Ok(status) = self.session.status() {
            self.context.set_workspace_name(status.name);
        }
        let items = records
            .iter()
            .map(|record| self.project(workspace, record))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CommandOutcome::data(Value::Array(items)))
    }

    // -------------------------------------------------------- host context

    fn set_host_context(
        &self,
        ctx: &RequestContext,
        payload: &Payload,
    ) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let map = payload.object()?;
        let project_id = match map.get("projectId") {
            None => self.context.snapshot().active_project_id,
            Some(Value::Null) => None,
            Some(Value::String(value)) if !value.is_empty() => {
                let projects = self
                    .session
                    .projects(workspace, true)
                    .map_err(super::store::storage_error)?;
                if !projects.iter().any(|project| &project.project_id == value) {
                    return Err(AppError::new(
                        ErrorCode::NotFound,
                        format!("project {value} was not found"),
                    )
                    .detail("projectId", value.clone()));
                }
                Some(value.clone())
            }
            Some(_) => return Err(invalid("projectId must be a string or null", "projectId")),
        };
        let theme = match map.get("theme") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) if value == "light" || value == "dark" => {
                Some(value.clone())
            }
            Some(_) => return Err(invalid("theme must be light or dark", "theme")),
        };
        let locale = match map.get("locale") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) if !value.is_empty() && value.len() <= 32 => {
                Some(value.clone())
            }
            Some(_) => return Err(invalid("locale must be a short language tag", "locale")),
        };
        let prior = self.context.snapshot();
        self.router
            .update_context(project_id.clone(), theme.clone(), locale)?;
        if prior.active_project_id != project_id {
            self.broadcast(
                workspace,
                "project.changed",
                json!({"projectId":project_id}),
            );
        }
        if let Some(theme) = theme.filter(|value| value != &prior.theme) {
            self.broadcast(workspace, "theme.changed", json!({"theme":theme}));
        }
        let mut out = Map::new();
        out.insert(
            "activeProjectId".into(),
            project_id.map(Value::String).unwrap_or(Value::Null),
        );
        Ok(CommandOutcome::data(Value::Object(out)))
    }

    // -------------------------------------------------------------- enable

    fn enable(
        &self,
        workspace: &WorkspaceId,
        payload: &Payload,
    ) -> Result<CommandOutcome, AppError> {
        let map = payload.object()?;
        let plugin_id = required_string(map, "pluginId")?;
        if !manifest::validate_plugin_id(&plugin_id) {
            return Err(invalid("pluginId must be a safe plugin id", "pluginId"));
        }
        let (record, installed) = self.load(workspace, &plugin_id)?;
        if record.enabled {
            let policy = self.register(workspace, &record, &installed)?;
            if policy.workspace {
                self.start(workspace, &installed, "onWorkspaceOpen")?;
            }
            return Ok(CommandOutcome::data(self.info(workspace, &plugin_id)?));
        }
        let manifest = &installed.manifest;

        let (granted, network_domains) =
            lifecycle::grants(&record, &manifest.permissions, map, true)?;
        self.store
            .set_grants(workspace, &plugin_id, &granted, &network_domains)?;
        // Enabled before start: the script's first RPC must not see a
        // half-enabled plugin (same ordering as `PluginService.enable`).
        self.store.set_enabled(workspace, &plugin_id, true, None)?;
        let started = self
            .register(workspace, &record, &installed)
            .and_then(|policy| {
                if policy.workspace {
                    self.start(workspace, &installed, "onWorkspaceOpen")
                } else {
                    Ok(())
                }
            });
        match started {
            Ok(()) => {
                self.changed(&plugin_id, Some(true));
                Ok(CommandOutcome::data(self.info(workspace, &plugin_id)?))
            }
            Err(error) => {
                // A failed start leaves nothing half-enabled, and the grants that
                // were just approved are rolled back so a retry asks again.
                let _ = self.store.set_grants(
                    workspace,
                    &plugin_id,
                    &record.granted,
                    &record.network_domains,
                );
                let _ = self
                    .store
                    .set_enabled(workspace, &plugin_id, false, Some(error.message()));
                self.changed(&plugin_id, Some(false));
                Err(error)
            }
        }
    }

    fn disable(&self, ctx: &RequestContext, payload: &Payload) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let map = payload.object()?;
        let plugin_id = required_string(map, "pluginId")?;
        self.store.get(workspace, &plugin_id)?;
        self.store.set_enabled(workspace, &plugin_id, false, None)?;
        self.stop_runtime(&plugin_id, "disabled")?;
        self.changed(&plugin_id, Some(false));
        Ok(CommandOutcome::data(self.info(workspace, &plugin_id)?))
    }

    // ----------------------------------------------------------- rpc call

    fn rpc_call(
        &self,
        ctx: &RequestContext,
        payload: &Payload,
    ) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let map = payload.object()?;
        let method = required_string(map, "method")?;
        if method.len() > 128 {
            return Err(invalid("method exceeds 128 characters", "method"));
        }
        let params = match map.get("params") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(Value::Object(_)) => map.get("params").cloned().unwrap_or(Value::Null),
            Some(_) => return Err(invalid("params must be an object", "params")),
        };

        let window = ctx.window();
        if window.role() == WindowRole::Main {
            let plugin_id = required_string(map, "pluginId")?;
            if !manifest::validate_plugin_id(&plugin_id) {
                return Err(invalid("pluginId must be a safe plugin id", "pluginId"));
            }
            let value = self.router.call(workspace, &plugin_id, &method, params)?;
            return Ok(CommandOutcome::data(value));
        }

        // A plugin panel: the plugin id comes from the window label, and the
        // method must be inside the panel's own contribution scopes. The
        // frozen dispatcher currently rejects these windows before we get here;
        // this branch is the defense-in-depth the architecture requires.
        let panel = panel::parse_panel_label(window.label()).ok_or_else(|| {
            AppError::new(
                ErrorCode::Forbidden,
                "plugin RPC is only available to the main window and plugin panels",
            )
            .detail("window", window.label().to_owned())
        })?;
        if let Some(claimed) = map.get("pluginId").and_then(Value::as_str) {
            if claimed != panel.plugin_id {
                return Err(AppError::new(
                    ErrorCode::Forbidden,
                    "a plugin panel cannot call another plugin",
                )
                .detail("claimed", claimed.to_owned())
                .detail("pluginId", panel.plugin_id.clone()));
            }
        }
        let (_record, installed) = self.load(workspace, &panel.plugin_id)?;
        let scopes = panel::panel_scopes(&installed.manifest, &panel)?;
        let value = self.router.call_limited(
            workspace,
            &panel.plugin_id,
            Some(&scopes),
            &method,
            params,
        )?;
        Ok(CommandOutcome::data(value))
    }

    // ------------------------------------------------------------- prompts

    fn prompt_respond(
        &self,
        ctx: &RequestContext,
        payload: &Payload,
    ) -> Result<CommandOutcome, AppError> {
        let _ = self.workspace(ctx)?;
        let map = payload.object()?;
        let request_id = required_string(map, "requestId")?;
        if request_id.len() > 128 {
            return Err(invalid("requestId exceeds 128 characters", "requestId"));
        }
        let answer = answer_from_params(map);
        let delivered = self.prompts.respond(&request_id, answer)?;
        let mut out = Map::new();
        out.insert("delivered".into(), Value::Bool(delivered));
        Ok(CommandOutcome::data(Value::Object(out)))
    }
}

impl DomainHandler for PluginHandler {
    fn attach_registry(&self, r: std::sync::Weak<crate::dispatch::DomainRegistry>) {
        if let Ok(mut slot) = self.router.registry.write() {
            *slot = r;
        }
        self.workspace_changed();
    }

    fn workspace_changed(&self) {
        PluginHandler::workspace_changed(self);
    }

    fn name(&self) -> &'static str {
        "plugins"
    }

    fn channels(&self) -> &'static [&'static str] {
        CHANNELS
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome, AppError> {
        ctx.check_cancelled()?;
        validate::request(channel, &payload)?;
        // Activations can share a pending launch. Changes to an installation or
        // workspace wait for those launches, including the watcher registration.
        // RPCs and prompt answers must remain available during script startup.
        let _shared;
        let _exclusive;
        match channel {
            "plugins.rpc.call" | "plugins.prompt.respond" => {}
            "plugins.activate" | "plugins.readme" => _shared = self.lifecycle.read().map_err(|_| lock_error())?,
            _ => _exclusive = self.lifecycle.write().map_err(|_| lock_error())?,
        }
        let workspace = self.workspace(ctx)?;
        self.session
            .ensure_generation(workspace)
            .map_err(super::store::storage_error)?;
        self.router.check_workspace(workspace)?;
        match channel {
            "plugins.list" => {
                self.schedule(ctx, false);
                self.list(ctx)
            }
            "plugins.readme"
            | "plugins.market.install"
            | "plugins.market.previewGithub"
            | "plugins.market.installFromGithub"
            | "plugins.market.detail"
            | "plugins.market.update"
            | "plugins.market.checkUpdates" => self.remote_command(ctx, channel, &payload),
            "plugins.market.settings.get" => {
                Ok(CommandOutcome::data(self.market_settings(workspace)?))
            }
            "plugins.market.settings.update" => {
                let settings = self.update_settings(workspace, payload.object()?)?;
                self.schedule(ctx, true);
                Ok(CommandOutcome::data(settings))
            }
            "plugins.market.search" => Ok(CommandOutcome::data(
                self.search_market(workspace, payload.object()?)?,
            )),
            "plugins.registries.list" => Ok(CommandOutcome::data(Value::Array(
                self.registries(workspace)?
                    .iter()
                    .map(registry::Registry::info)
                    .collect(),
            ))),
            "plugins.registries.remove" => Ok(CommandOutcome::data(
                self.remove_registry(workspace, &required_string(payload.object()?, "id")?)?,
            )),
            "plugins.registries.add" | "plugins.market.refresh" => {
                let settings = self.market_settings(workspace)?;
                let mirror = settings["mirrorPrefix"].as_str().unwrap_or("");
                let map = payload.object()?;
                Ok(CommandOutcome::data(
                    if channel == "plugins.registries.add" {
                        self.add_registry(workspace, map, mirror)?
                    } else {
                        self.refresh(ctx, optional_bool(map, "force")?.unwrap_or(false), mirror)?
                    },
                ))
            }
            "plugins.install"
            | "plugins.update"
            | "plugins.uninstall"
            | "plugins.grants.set"
            | "plugins.setAutoUpdate" => self.local(ctx, channel, &payload),
            "plugins.host.context.set" => self.set_host_context(ctx, &payload),
            "plugins.activate" => self.activate(ctx, &payload),
            "plugins.activation.set" => self.set_activation(ctx, &payload),
            "plugins.settings.get" | "plugins.settings.update" => {
                if ctx.window().role() != WindowRole::Main {
                    return Err(AppError::new(
                        ErrorCode::Forbidden,
                        "plugin settings require the main window",
                    ));
                }
                let map = payload.object()?;
                let id = required_string(map, "pluginId")?;
                let record = self.store.get(workspace, &id)?;
                let prefs = super::settings::Preferences::load(&self.store, workspace, &record)?;
                let view = if channel == "plugins.settings.get" {
                    prefs.view()?
                } else {
                    let changes = map
                        .get("changes")
                        .and_then(Value::as_array)
                        .ok_or_else(|| invalid("missing settings changes", "changes"))?;
                    prefs.update(changes, |value| {
                        self.store
                            .save_setting(workspace, &super::settings::key(&id), value)
                    })?
                };
                Ok(CommandOutcome::data(view))
            }
            "plugins.enable" => self.enable(workspace, &payload),
            "plugins.disable" => self.disable(ctx, &payload),
            "plugins.rpc.call" => self.rpc_call(ctx, &payload),
            "plugins.commands.list" => {
                let workspace = self.workspace(ctx)?;
                let records = self.store.list(workspace)?;
                Ok(CommandOutcome::data(Value::Array(commands::list(
                    &records,
                )?)))
            }
            "plugins.prompt.respond" => self.prompt_respond(ctx, &payload),
            other => Err(AppError::new(
                ErrorCode::NotFound,
                format!("plugins does not serve {other}"),
            )),
        }
    }
}
struct PluginFlush {
    inner: Arc<dyn crate::storage::FlushPort>,
    plugins: Arc<PluginHandler>,
}
impl crate::storage::FlushPort for PluginFlush {
    fn confirm(&self, reason: crate::storage::FlushReason) -> Result<(), AppError> {
        self.inner.confirm(reason)?;
        self.plugins.shutdown()
    }
}
impl PluginHandler {
    pub fn wrap_flush(
        self: Arc<Self>,
        inner: Arc<dyn crate::storage::FlushPort>,
    ) -> Arc<dyn crate::storage::FlushPort> {
        Arc::new(PluginFlush {
            inner,
            plugins: self,
        })
    }

    /// Stop only after the renderer saved its edits. Keep enabled flags for reopen.
    pub fn shutdown(&self) -> Result<(), AppError> {
        let _guard = self.lifecycle.write().map_err(|_| lock_error())?;
        if let Some(workspace) = self.session.current() {
            self.router.suspend(&workspace)?;
        }
        self.clear_runtime()
    }

    fn clear_runtime(&self) -> Result<(), AppError> {
        if let Ok(mut w) = self.watching.lock() {
            w.clear()
        }
        if let Ok(mut s) = self.scheduler.lock() {
            s.take();
        }
        self.router.drain()?;
        self.router.watches.release(None, None, None);
        self.prompts.cancel_pending()?;
        if let Some(host) = self.host_instance() {
            for id in host.running_ids() {
                host.stop(&id, "shutdown")?;
            }
        }
        self.host
            .lock()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin host lock unavailable"))?
            .take();
        self.context
            .set(None, Some("light".to_owned()), Some("zh".to_owned()));
        self.context.set_workspace_name(String::new());
        Ok(())
    }
}
