//! The plugin RPC router: the native twin of
//! `packages/core/src/modules/plugins/rpc.ts`.
//!
//! Every call re-reads the persisted plugin row and its live grants, so
//! revoking a scope takes effect on the next request. Method names, scopes and
//! per-method budgets come from the shared table; a method whose dependency is
//! not wired in P1 answers `EXTERNAL_UNAVAILABLE` naming that dependency —
//! never a fabricated success.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::{AppError, ErrorCode, EventPort, WorkspaceId};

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

/// `METHOD_DEFINITIONS` in `packages/core/src/modules/plugins/rpc.ts`, plus
/// `reader.current` / `reader.open`, which the Electron renderer bridge serves
/// locally and the native host must therefore own.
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
    /// The honest P1 wiring: A1's session for projects, `Unwired` for every
    /// domain that has not published a port yet.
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
        }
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
            "host.getContext" => Ok(self.context.as_json()),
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
                for key in ["message", "confirmLabel", "cancelLabel", "danger"] {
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
                if let Ok(event) = crate::contracts::AppEvent::new("plugin.toast", payload) {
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
                    "projects",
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
                    if let Ok(event) = crate::contracts::AppEvent::new("plugin.navigate", payload) {
                        self.deps.events.emit(&event);
                    }
                }
                let mut out = Map::new();
                out.insert("navigated".into(), Value::Bool(true));
                Ok(Value::Object(out))
            }
            "clipboard.write" => {
                let text = text_field(params, "text", 1024 * 1024)?;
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
            "network.fetch" => Err(AppError::new(
                ErrorCode::ExternalUnavailable,
                "network.fetch is disabled in this build",
            )
            .detail("dependency", "network")
            .detail("method", method.to_owned())
            .detail("reason", "network_disabled")),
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
