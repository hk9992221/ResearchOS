//! `plugins.*` for the P1 pilot: list, host context, enable, disable, RPC,
//! command list and prompt answers.
//!
//! Nothing here invents a second contract: the payload is three-state and is
//! validated key by key, identity comes from [`RequestContext::window`], and
//! every failure is an [`ErrorCode`]. A panel window never supplies its own
//! plugin id — it is read from the window label the native side assigned.

use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};

use crate::contracts::{
    AppError, AppEvent, CommandOutcome, ErrorCode, EventPort, Payload, RequestContext, WindowRole,
    WorkspaceId,
};
use crate::dispatch::DomainHandler;
use crate::storage::WorkspaceSession;

use super::commands;
use super::host::{CrashSink, HostConfig, PluginHost, ScriptRpc};
use super::manifest::{self, InstalledPlugin};
use super::panel;
use super::permissions::{
    newly_granted_write_scopes, normalize_granted, normalize_network_domains,
};
use super::ports::HostContextState;
use super::prompt::{answer_from_params, EventPromptPresenter, PromptBroker};
use super::rpc::RpcDeps;
use super::rpc::RpcRouter;
use super::storage::PluginStorage;
use super::store::{to_info, PluginRecord, PluginStore};

/// The pilot command surface. Every other `plugins.*` channel stays
/// unregistered and therefore answers `UNSUPPORTED` on purpose.
pub const CHANNELS: &[&str] = &[
    "plugins.list",
    "plugins.host.context.set",
    "plugins.enable",
    "plugins.disable",
    "plugins.rpc.call",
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

pub struct PluginHandler {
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
    /// Composition used by `lib.rs`: real A1 session, real event port, and the
    /// honest `Unwired` stand-ins for domains whose ports have not landed yet.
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
            session,
            events,
            store,
            prompts,
            context,
            router,
            host: Mutex::new(None),
            host_config: Mutex::new(None),
        }
    }

    /// Injected host configuration (tests use short timeouts and an explicit
    /// Node path; production calls [`HostConfig::detect`] on first enable).
    pub fn set_host_config(&mut self, config: HostConfig) {
        if let Ok(mut slot) = self.host_config.lock() {
            *slot = Some(config);
        }
    }

    /// The live host, for the run report's PID and exit evidence.
    pub fn host_instance(&self) -> Option<Arc<PluginHost>> {
        self.host.lock().ok().and_then(|host| host.clone())
    }

    pub fn prompt_broker(&self) -> Arc<PromptBroker> {
        Arc::clone(&self.prompts)
    }

    /// Starts the script host, detecting the runtime on first use. A missing
    /// Node is an `EXTERNAL_UNAVAILABLE` at enable time — never at startup.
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
        let on_crash: CrashSink = Arc::new(
            move |workspace: &WorkspaceId, plugin_id: &str, reason: &str| {
                // A dead script can never answer its dialog; release the waiting
                // RPC instead of leaving it parked for the full interactive timeout.
                let _ = prompts.cancel_all(plugin_id);
                let _ = store.set_enabled(workspace, plugin_id, false, Some(reason));
                if let Some(event) = event(CHANGED, plugin_id, Some(false)) {
                    event_sink.emit(&event);
                }
            },
        );
        let host = Arc::new(PluginHost::new(config, rpc, events, on_crash));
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
        Ok((record, installed))
    }

    fn info(&self, workspace: &WorkspaceId, plugin_id: &str) -> Result<Value, AppError> {
        let record = self.store.get(workspace, plugin_id)?;
        Ok(to_info(&record))
    }

    // ---------------------------------------------------------------- list

    fn list(&self, ctx: &RequestContext) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let records = self.store.list(workspace)?;
        if let Ok(status) = self.session.status() {
            self.context.set_workspace_name(status.name);
        }
        let items: Vec<Value> = records.iter().map(to_info).collect();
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
        self.context.set(project_id.clone(), theme, locale);
        let mut out = Map::new();
        out.insert(
            "activeProjectId".into(),
            project_id.map(Value::String).unwrap_or(Value::Null),
        );
        Ok(CommandOutcome::data(Value::Object(out)))
    }

    // -------------------------------------------------------------- enable

    fn enable(&self, ctx: &RequestContext, payload: &Payload) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let map = payload.object()?;
        let plugin_id = required_string(map, "pluginId")?;
        if !manifest::validate_plugin_id(&plugin_id) {
            return Err(invalid("pluginId must be a safe plugin id", "pluginId"));
        }
        let (record, installed) = self.load(workspace, &plugin_id)?;
        let host = self.ensure_host()?;
        if record.enabled && host.is_running(&plugin_id) {
            return Ok(CommandOutcome::data(to_info(&record)));
        }
        let manifest = installed.manifest.clone();
        if record.renderer.as_deref() != manifest.renderer.as_deref() {
            self.store
                .set_renderer(workspace, &plugin_id, manifest.renderer.as_deref())?;
        }

        let requested = optional_string_array(map, "permissions")?;
        let granted = match requested {
            Some(requested) => normalize_granted(&manifest.permissions, &requested)?,
            None => {
                let missing: Vec<String> = manifest
                    .permissions
                    .iter()
                    .filter(|scope| !record.granted.iter().any(|item| item == *scope))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    return Err(AppError::new(
                        ErrorCode::UserConfirmationRequired,
                        format!(
                            "plugin {plugin_id} needs permission approval: {}",
                            missing.join(", ")
                        ),
                    )
                    .detail("pluginId", plugin_id.clone())
                    .detail(
                        "missing",
                        Value::Array(missing.into_iter().map(Value::String).collect()),
                    )
                    .detail(
                        "permissions",
                        Value::Array(
                            manifest
                                .permissions
                                .iter()
                                .cloned()
                                .map(Value::String)
                                .collect(),
                        ),
                    ));
                }
                record.granted.clone()
            }
        };
        let network_domains = match optional_string_array(map, "networkDomains")? {
            Some(domains) => normalize_network_domains(Some(&domains))?,
            None => record.network_domains.clone(),
        };
        if granted.iter().any(|scope| scope == "network") && network_domains.is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "network permission needs at least one allowed domain",
            )
            .detail("field", "networkDomains"));
        }
        let new_writes = newly_granted_write_scopes(&record.granted, &granted);
        if !new_writes.is_empty() {
            let confirmed = optional_bool(map, "confirmWriteScopes")?.unwrap_or(false);
            if !confirmed {
                return Err(AppError::new(
                    ErrorCode::UserConfirmationRequired,
                    format!(
                        "granting write scopes needs an explicit confirmation: {}",
                        new_writes.join(", ")
                    ),
                )
                .detail("pluginId", plugin_id.clone())
                .detail(
                    "writeScopes",
                    Value::Array(new_writes.into_iter().map(Value::String).collect()),
                )
                .detail("field", "confirmWriteScopes"));
            }
            if map.contains_key("confirmationToken") {
                return Err(AppError::new(
                    ErrorCode::ConfirmationScopeMismatch,
                    "confirmationToken is not issued by the native host yet; pass confirmWriteScopes",
                )
                .detail("field", "confirmationToken"));
            }
        }

        self.store
            .set_grants(workspace, &plugin_id, &granted, &network_domains)?;
        // Enabled before start: the script's first RPC must not see a
        // half-enabled plugin (same ordering as `PluginService.enable`).
        self.store.set_enabled(workspace, &plugin_id, true, None)?;
        let started = host.start(
            workspace,
            &plugin_id,
            &installed.main_path,
            &manifest.version,
        );
        match started {
            Ok(_report) => {
                self.store.set_runtime_state(
                    workspace,
                    &plugin_id,
                    None,
                    Some(&manifest.contributes),
                    None,
                )?;
                if let Some(event) = event(CHANGED, &plugin_id, Some(true)) {
                    self.events.emit(&event);
                }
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
                if let Some(event) = event(CHANGED, &plugin_id, Some(false)) {
                    self.events.emit(&event);
                }
                Err(error)
            }
        }
    }

    fn disable(&self, ctx: &RequestContext, payload: &Payload) -> Result<CommandOutcome, AppError> {
        let workspace = self.workspace(ctx)?;
        let map = payload.object()?;
        let plugin_id = required_string(map, "pluginId")?;
        self.store.get(workspace, &plugin_id)?;
        let _ = self.prompts.cancel_all(&plugin_id);
        if let Some(host) = self.host_instance() {
            let _ = host.stop(&plugin_id, "disabled");
        }
        self.store.set_enabled(workspace, &plugin_id, false, None)?;
        if let Some(event) = event(CHANGED, &plugin_id, Some(false)) {
            self.events.emit(&event);
        }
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
        match channel {
            "plugins.list" => self.list(ctx),
            "plugins.host.context.set" => self.set_host_context(ctx, &payload),
            "plugins.enable" => self.enable(ctx, &payload),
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
