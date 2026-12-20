//! The plugin RPC router: the native twin of
//! `packages/core/src/modules/plugins/rpc.ts`.
//!
//! Every call re-reads the persisted plugin row and its live grants, so
//! revoking a scope takes effect on the next request. Method names, scopes and
//! per-method budgets come from the shared table. A missing dependency
//! reports its name so the renderer can distinguish it from a failed call.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::{AppError, ErrorCode, EventPort, WorkspaceId};

#[path = "bridge.rs"]
mod bridge;
#[path = "file_rpc.rs"]
mod file_rpc;
#[path = "network.rs"]
mod network;
use super::host::ScriptRpc;
use super::permissions::assert_permission;
use super::ports::{
    ClipboardPort, HostContextState, LiteraturePort, NotesPort, ProjectsPort, ReaderPort,
    RelationsPort, ShellUiPort,
};
use super::prompt::{PromptBroker, PromptKind};
use super::storage::PluginStorage;
use super::store::PluginStore;
use crate::storage::WorkspaceSession;

/// Cap on one params object, checked before any work happens.
pub const MAX_PARAMS_BYTES: usize = 1024 * 1024;

/// One row of the plugin RPC surface: the method name and the grant it needs.
pub struct MethodDefinition {
    method: &'static str,
    /// `None` = built-in capability; enabled plugins may call it without grants.
    scope: Option<&'static str>,
}

const fn method(name: &'static str, scope: Option<&'static str>) -> MethodDefinition {
    MethodDefinition {
        method: name,
        scope,
    }
}

/// The mounted reader handles its own frame methods. Calls from a script
/// use the reader port with the same live literature grant.
pub const METHODS: &[MethodDefinition] = &[
    method("projects.list", Some("projects.read")),
    method("projects.get", Some("projects.read")),
    method("notes.list", Some("notes.read")),
    method("notes.get", Some("notes.read")),
    method("notes.create", Some("notes.write")),
    method("notes.updateMeta", Some("notes.write")),
    method("notes.saveBody", Some("notes.write")),
    method("databases.list", Some("notes.read")),
    method("databases.get", Some("notes.read")),
    method("databases.create", Some("notes.write")),
    method("records.list", Some("notes.read")),
    method("records.get", Some("notes.read")),
    method("records.create", Some("notes.write")),
    method("records.update", Some("notes.write")),
    method("records.delete", Some("notes.write")),
    method("literature.list", Some("literature.read")),
    method("literature.get", Some("literature.read")),
    method("literature.annotations", Some("literature.read")),
    method("relations.page", Some("relations.read")),
    method("relations.list", Some("relations.read")),
    method("relations.add", Some("relations.write")),
    method("relations.remove", Some("relations.write")),
    method("ideas.list", Some("ideas.read")),
    method("ideas.get", Some("ideas.read")),
    method("ideas.create", Some("ideas.write")),
    method("ideas.update", Some("ideas.write")),
    method("evidence.list", Some("ideas.read")),
    method("evidence.create", Some("ideas.write")),
    method("experiments.list", Some("experiments.read")),
    method("experiments.get", Some("experiments.read")),
    method("experiments.runs.list", Some("experiments.read")),
    method("kanban.tasks.list", Some("kanban.read")),
    method("kanban.tasks.create", Some("kanban.write")),
    method("kanban.tasks.update", Some("kanban.write")),
    method("weekly.reports.list", Some("weekly.read")),
    method("activity.list", Some("projects.read")),
    method("search.query", Some("search.read")),
    method("files.read", Some("files.read")),
    method("files.pickDirectory", Some("files.watch")),
    method("files.listAuthorizedDirs", Some("files.watch")),
    method("files.revokeDirectory", Some("files.watch")),
    method("files.list", Some("files.watch")),
    method("files.stat", Some("files.watch")),
    method("files.readText", Some("files.watch")),
    method("files.watch.start", Some("files.watch")),
    method("files.watch.stop", Some("files.watch")),
    method("files.revealInFolder", Some("files.watch")),
    method("files.open", Some("files.watch")),
    method("blobs.capture", Some("files.blobs")),
    method("blobs.restore", Some("files.blobs")),
    method("blobs.delete", Some("files.blobs")),
    method("blobs.stats", Some("files.blobs")),
    method("ai.summarize", Some("ai.use")),
    method("ai.complete", Some("ai.use")),
    method("ui.prompt", Some("ui.prompt")),
    method("ui.confirm", Some("ui.prompt")),
    method("ui.toast", None),
    method("ui.navigate", None),
    method("host.getContext", None),
    method("settings.get", None),
    method("network.fetch", Some("network")),
    method("notifications.show", Some("notifications")),
    method("clipboard.write", Some("clipboard")),
    method("editor.insertText", Some("notes.write")),
    method("storage.get", None),
    method("storage.set", None),
    method("storage.delete", None),
    method("storage.list", None),
    method("storage.clear", None),
    method("reader.current", Some("literature.read")),
    method("reader.open", Some("literature.read")),
];

pub fn definition(name: &str) -> Option<&'static MethodDefinition> {
    METHODS.iter().find(|item| item.method == name)
}

impl MethodDefinition {
    pub fn scope(&self) -> Option<&'static str> {
        self.scope
    }
}

/// The dependencies the router borrows. Ports other than projects are allowed
/// to be the honest [`super::ports::Unwired`] stand-in until their owner ships.
pub struct RpcDeps {
    pub projects: Arc<dyn ProjectsPort>,
    pub literature: Arc<dyn LiteraturePort>,
    pub reader: Arc<dyn ReaderPort>,
    pub notes: Arc<dyn NotesPort>,
    pub relations: Arc<dyn RelationsPort>,
    pub shell: Arc<dyn ShellUiPort>,
    pub clipboard: Arc<dyn ClipboardPort>,
    pub events: Arc<dyn EventPort>,
}

impl RpcDeps {
    /// Session-backed projects are available before the registry is attached.
    pub fn unwired(session: Arc<WorkspaceSession>, events: Arc<dyn EventPort>) -> Self {
        use super::ports::{SessionProjects, Unwired};
        Self {
            projects: Arc::new(SessionProjects::new(session)),
            literature: Arc::new(Unwired),
            reader: Arc::new(Unwired),
            notes: Arc::new(Unwired),
            relations: Arc::new(Unwired),
            shell: Arc::new(Unwired),
            clipboard: Arc::new(Unwired),
            events,
        }
    }
}

pub struct RpcRouter {
    store: Arc<PluginStore>,
    storage: Arc<PluginStorage>,
    context: HostContextState,
    prompts: Arc<PromptBroker>,
    deps: RpcDeps,
    suspended: std::sync::RwLock<Option<WorkspaceId>>,
    active_calls: std::sync::RwLock<()>,
    pub(super) watches: Arc<file_rpc::Watches>,
    pub(super) registry: std::sync::RwLock<std::sync::Weak<crate::dispatch::DomainRegistry>>,
    pub(super) shell: std::sync::OnceLock<Arc<dyn crate::shell::host::ShellHost>>,
}

fn invalid(message: impl Into<String>, field: &str) -> AppError {
    AppError::new(ErrorCode::InvalidArgument, message).detail("field", field.to_owned())
}

fn unavailable(dependency: &str, method: &str) -> AppError {
    AppError::new(
        ErrorCode::ExternalUnavailable,
        format!("{method} is not available: {dependency} is not wired in this build"),
    )
    .detail("dependency", dependency.to_owned())
    .detail("method", method.to_owned())
}

fn string_param<'a>(params: &'a Map<String, Value>, key: &str) -> Result<&'a str, AppError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("{key} must be a string"), key))
}

fn text_field(params: &Map<String, Value>, key: &str, max: usize) -> Result<String, AppError> {
    let value = string_param(params, key)?;
    if value.trim().is_empty() {
        return Err(invalid(format!("{key} must not be empty"), key));
    }
    if value.chars().count() > max {
        return Err(invalid(format!("{key} exceeds {max} characters"), key));
    }
    Ok(value.to_owned())
}

impl RpcRouter {
    pub fn new(
        store: Arc<PluginStore>,
        storage: Arc<PluginStorage>,
        context: HostContextState,
        prompts: Arc<PromptBroker>,
        deps: RpcDeps,
    ) -> Self {
        Self {
            store,
            storage,
            context,
            prompts,
            deps,
            suspended: std::sync::RwLock::new(None),
            active_calls: Default::default(),
            watches: Default::default(),
            registry: Default::default(),
            shell: Default::default(),
        }
    }

    // Finish short project operations before exposing the next project. A watcher
    // started by the old project cannot race the handoff and survive it.
    pub(super) fn update_context(
        &self,
        project: Option<String>,
        theme: Option<String>,
        locale: Option<String>,
    ) -> Result<(), AppError> {
        let _guard = self
            .active_calls
            .write()
            .map_err(|_| AppError::new(ErrorCode::Internal, "RPC unavailable"))?;
        if let Some(prior) = self.context.snapshot().active_project_id {
            if Some(prior.as_str()) != project.as_deref() {
                self.watches.release_project(&prior);
            }
        }
        self.context.set(project, theme, locale);
        Ok(())
    }

    pub(super) fn drain(&self) -> Result<(), AppError> {
        drop(
            self.active_calls
                .write()
                .map_err(|_| AppError::new(ErrorCode::Internal, "RPC unavailable"))?,
        );
        Ok(())
    }
    pub(super) fn suspend(&self, workspace: &WorkspaceId) -> Result<(), AppError> {
        *self
            .suspended
            .write()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin session lock unavailable"))? =
            Some(workspace.clone());
        Ok(())
    }
    pub(super) fn check_workspace(&self, workspace: &WorkspaceId) -> Result<(), AppError> {
        if self
            .suspended
            .read()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin session lock unavailable"))?
            .as_ref()
            == Some(workspace)
        {
            return Err(AppError::new(
                ErrorCode::Interrupted,
                "workspace is closing",
            ));
        }
        Ok(())
    }
    pub fn context_state(&self) -> &HostContextState {
        &self.context
    }

    /// One script-initiated call: `plugin_id` comes from the spawn record, never
    /// from the request.
    pub fn call(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, AppError> {
        self.call_limited(workspace, plugin_id, None, method, params)
    }

    /// `panel_scopes` narrows a call made by a plugin panel window: the method's
    /// scope must be inside the panel's own contribution scopes.
    pub fn call_limited(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        panel_scopes: Option<&[String]>,
        method: &str,
        params: Value,
    ) -> Result<Value, AppError> {
        let _active = if matches!(
            method,
            "ui.confirm"
                | "ui.prompt"
                | "files.pickDirectory"
                | "network.fetch"
                | "ai.summarize"
                | "ai.complete"
        ) {
            None
        } else {
            Some(
                self.active_calls
                    .read()
                    .map_err(|_| AppError::new(ErrorCode::Internal, "RPC unavailable"))?,
            )
        };
        self.check_workspace(workspace)?;
        let Some(definition) = definition(method) else {
            return Err(AppError::new(
                ErrorCode::NotFound,
                format!("unknown plugin RPC method {method}"),
            )
            .detail("method", method.to_owned())
            .detail("pluginId", plugin_id.to_owned()));
        };
        let record = self.store.get(workspace, plugin_id)?;
        if !record.enabled {
            return Err(AppError::new(
                ErrorCode::Forbidden,
                format!("plugin {plugin_id} is disabled"),
            )
            .detail("pluginId", plugin_id.to_owned())
            .detail("method", method.to_owned()));
        }
        if let Some(scope) = definition.scope() {
            assert_permission(plugin_id, &record.granted, scope)?;
            if method == "files.watch.start"
                && !self.store.activation(workspace, &record)?.background
            {
                return Err(AppError::new(
                    ErrorCode::Forbidden,
                    "background activity requires permission",
                ));
            }
            if let Some(panel_scopes) = panel_scopes {
                if !panel_scopes.iter().any(|item| item == scope) {
                    return Err(AppError::new(
                        ErrorCode::Forbidden,
                        format!("this panel may not use {method}"),
                    )
                    .detail("pluginId", plugin_id.to_owned())
                    .detail("method", method.to_owned())
                    .detail("permission", scope.to_owned()));
                }
            }
            if scope == "network" && record.network_domains.is_empty() {
                return Err(AppError::new(
                    ErrorCode::Forbidden,
                    "network permission needs at least one allowed domain",
                )
                .detail("pluginId", plugin_id.to_owned())
                .detail("permission", "network".to_owned()));
            }
        }
        let params = self.validate_params(method, params)?;
        let domain = method.split('.').next().unwrap_or_default();
        let project_domain = matches!(
            domain,
            "notes"
                | "databases"
                | "records"
                | "ideas"
                | "evidence"
                | "relations"
                | "experiments"
                | "kanban"
                | "weekly"
                | "activity"
        );
        let needs_project = project_domain || domain == "literature" || method == "reader.open";
        if needs_project || (domain != "projects" && params.contains_key("projectId")) {
            let project = string_param(&params, "projectId")?;
            if project.is_empty() || project.len() > 128 {
                return Err(invalid("invalid project scope", "projectId"));
            }
            if self.context.snapshot().active_project_id.as_deref() != Some(project) {
                return Err(AppError::new(
                    ErrorCode::Forbidden,
                    "plugin request is outside the active project",
                ));
            }
            if definition
                .scope()
                .is_some_and(super::permissions::is_write_permission)
            {
                self.storage.require_writable_project(workspace, project)?;
            }
        }
        if project_domain || matches!(domain, "search" | "ai") {
            let available = self.registry.read().ok().and_then(|r| r.upgrade());
            if let Some(registry) = available {
                return self.invoke_domain(&registry, workspace, method, &params);
            }
        }
        self.dispatch(workspace, plugin_id, method, &params)
    }

    fn validate_params(&self, method: &str, params: Value) -> Result<Map<String, Value>, AppError> {
        let map = match params {
            Value::Object(map) => map,
            Value::Null => Map::new(),
            _ => return Err(invalid("plugin RPC params must be an object", "params")),
        };
        let serialized = serde_json::to_vec(&map).map_err(|error| {
            invalid(
                format!("params are not JSON-serializable: {error}"),
                "params",
            )
        })?;
        if serialized.len() > MAX_PARAMS_BYTES {
            return Err(AppError::new(
                ErrorCode::LimitExceeded,
                format!("plugin RPC params exceed {MAX_PARAMS_BYTES} bytes"),
            )
            .detail("method", method.to_owned()));
        }
        Ok(map)
    }

    /// The dialog renders the plugin's display name and its grants, so they are
    /// read from the record rather than accepted from the caller.
    fn prompt_identity(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
    ) -> Result<(String, Vec<String>), AppError> {
        let record = self.store.get(workspace, plugin_id)?;
        Ok((record.name, record.granted))
    }

    fn dispatch(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        match method {
            "host.getContext" => {
                let record = self.store.get(workspace, plugin_id)?;
                let mut context = self.context.as_json();
                context["fileAccessSupported"] = Value::Bool(true);
                context["fileWatchSupported"] = Value::Bool(true);
                context["backgroundApproved"] =
                    Value::Bool(self.store.activation(workspace, &record)?.background);
                Ok(context)
            }
            name if name.starts_with("files.") || name.starts_with("blobs.") => {
                self.files(workspace, plugin_id, method, params)
            }
            "notifications.show" => {
                let title = text_field(params, "title", 200)?;
                let body = string_param(params, "body")?;
                if body.chars().count() > 2000 {
                    return Err(invalid("notification is too long", "body"));
                }
                self.dispatch(
                    workspace,
                    plugin_id,
                    "ui.toast",
                    &Map::from_iter([(
                        "message".into(),
                        Value::String(format!("{title} {body}").chars().take(500).collect()),
                    )]),
                )
            }
            "editor.insertText" => {
                let text = text_field(params, "text", 256 * 1024)?;
                let event = serde_json::json!({"type":"editor.insertText","payload":{"text":text}});
                self.deps.events.emit(&crate::contracts::AppEvent::new(
                    "plugins.event",
                    Map::from_iter([
                        ("pluginId".into(), Value::String(plugin_id.to_owned())),
                        ("event".into(), event),
                    ]),
                )?);
                Ok(Value::Null)
            }
            "storage.get" => self.storage.get(workspace, plugin_id, params),
            "storage.set" => self.storage.set(workspace, plugin_id, params),
            "storage.delete" => self.storage.delete(workspace, plugin_id, params),
            "storage.list" => self.storage.list(workspace, plugin_id, params),
            "storage.clear" => self.storage.clear(workspace, plugin_id, params),
            "ui.prompt" => {
                let title = text_field(params, "title", 200)?;
                let mut dialog = Map::new();
                dialog.insert("title".into(), Value::String(title));
                for key in [
                    "message",
                    "placeholder",
                    "value",
                    "defaultValue",
                    "multiline",
                    "confirmLabel",
                    "cancelLabel",
                ] {
                    if let Some(value) = params.get(key) {
                        dialog.insert(key.to_owned(), value.clone());
                    }
                }
                let (name, permissions) = self.prompt_identity(workspace, plugin_id)?;
                self.prompts
                    .ask(plugin_id, &name, permissions, PromptKind::Prompt, dialog)
            }
            "ui.confirm" => {
                let title = text_field(params, "title", 200)?;
                let mut dialog = Map::new();
                dialog.insert("title".into(), Value::String(title));
                for key in [
                    "message",
                    "confirmLabel",
                    "cancelLabel",
                    "danger",
                    "destructive",
                ] {
                    if let Some(value) = params.get(key) {
                        dialog.insert(key.to_owned(), value.clone());
                    }
                }
                let (name, permissions) = self.prompt_identity(workspace, plugin_id)?;
                self.prompts
                    .ask(plugin_id, &name, permissions, PromptKind::Confirm, dialog)
            }
            "ui.toast" => {
                let message = text_field(params, "message", 500)?;
                let level = params
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or("info");
                if !["info", "success", "warning", "error"].contains(&level) {
                    return Err(invalid("level must be info|success|warning|error", "level"));
                }
                if self.deps.shell.toast(plugin_id, params).unwrap_or(false) {
                    return Ok(Value::Null);
                }
                let mut payload = Map::new();
                payload.insert("pluginId".into(), Value::String(plugin_id.to_owned()));
                payload.insert("message".into(), Value::String(message));
                payload.insert("level".into(), Value::String(level.to_owned()));
                if let Ok(event) = crate::contracts::AppEvent::new("plugins.toast", payload) {
                    self.deps.events.emit(&event);
                }
                Ok(Value::Null)
            }
            "ui.navigate" => {
                let target = string_param(params, "target")?;
                if ![
                    "literature",
                    "reader",
                    "notes",
                    "ideas",
                    "experiments",
                    "project",
                    "dashboard",
                    "kanban",
                    "weekly",
                    "entity",
                ]
                .contains(&target)
                {
                    return Err(invalid("unknown navigation target", "target"));
                }
                let navigated = self.deps.shell.navigate(plugin_id, params).unwrap_or(false);
                if !navigated {
                    let mut payload = params.clone();
                    payload.insert("pluginId".into(), Value::String(plugin_id.to_owned()));
                    if let Ok(event) = crate::contracts::AppEvent::new("plugins.navigate", payload)
                    {
                        self.deps.events.emit(&event);
                    }
                }
                let mut out = Map::new();
                out.insert("navigated".into(), Value::Bool(true));
                Ok(Value::Object(out))
            }
            "clipboard.write" => {
                let text = text_field(params, "text", 1024 * 1024)?;
                if let Some(shell) = self.shell.get() {
                    shell.write_clipboard(&text)?;
                    return Ok(Value::Null);
                }
                match self.deps.clipboard.write(&text) {
                    Ok(true) => Ok(Value::Bool(true)),
                    Ok(false) => Ok(Value::Bool(false)),
                    Err(error) if error.code() == ErrorCode::ExternalUnavailable => {
                        Err(unavailable("clipboard", method))
                    }
                    Err(error) => Err(error),
                }
            }
            "projects.list" => self.deps.projects.list(workspace, params),
            "projects.get" => self.deps.projects.get(workspace, params),
            "literature.list" => self.deps.literature.list(workspace, params),
            "literature.get" => self.deps.literature.get(workspace, params),
            "literature.annotations" => self.deps.literature.annotations(workspace, params),
            "reader.current" => self.deps.reader.current(workspace),
            "reader.open" => self.deps.reader.open(workspace, params),
            "notes.list" => self.deps.notes.list(workspace, params),
            "notes.get" => self.deps.notes.get(workspace, params),
            "notes.create" => self.deps.notes.create(workspace, params),
            "notes.saveBody" => self.deps.notes.save_body(workspace, params),
            "relations.page" | "relations.list" => self.deps.relations.page(workspace, params),
            "relations.add" => self.deps.relations.add(workspace, params),
            "relations.remove" => self.deps.relations.remove(workspace, params),
            "ai.summarize" | "ai.complete" => Err(AppError::new(
                ErrorCode::AiUnavailable,
                "no AI gateway is configured for plugin calls",
            )
            .detail("dependency", "ai")
            .detail("method", method.to_owned())),
            "settings.get" => {
                if !params.is_empty() {
                    return Err(invalid("settings.get takes no arguments", "params"));
                }
                let record = self.store.get(workspace, plugin_id)?;
                super::settings::Preferences::load(&self.store, workspace, &record)?.view()
            }
            "network.fetch" => {
                let record = self.store.get(workspace, plugin_id)?;
                network::fetch(params, &record.network_domains, |id, url| {
                    super::settings::Preferences::load(&self.store, workspace, &record)?
                        .bearer(id, url)
                })
            }
            other => Err(unavailable(dependency_for(other), other)),
        }
    }
}

fn dependency_for(method: &str) -> &'static str {
    match method.split('.').next().unwrap_or_default() {
        "databases" | "records" => "databases",
        "ideas" | "evidence" => "ideas",
        "experiments" => "experiments",
        "kanban" => "kanban",
        "weekly" => "weekly",
        "search" => "search",
        "files" => "files",
        "blobs" => "blobs",
        "notifications" => "notifications",
        "editor" => "editor",
        _ => "host",
    }
}

impl ScriptRpc for RpcRouter {
    fn call(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, AppError> {
        RpcRouter::call(self, workspace, plugin_id, method, params)
    }
}
