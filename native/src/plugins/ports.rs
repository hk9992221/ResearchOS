//! Everything the plugin RPC router borrows from other domains.
//!
//! The plugin surface must not grow a second copy of A3's note queries, A4's
//! reader state or A2's navigation. Each dependency is a narrow port; a port
//! that is not wired yet answers `EXTERNAL_UNAVAILABLE` with the dependency
//! name instead of inventing data.

use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};

use crate::contracts::{AppError, ErrorCode, WorkspaceId};
use crate::storage::WorkspaceSession;

use super::store::storage_error;

fn unavailable(dependency: &str, method: &str) -> AppError {
    AppError::new(
        ErrorCode::ExternalUnavailable,
        format!("{method} is not available: the {dependency} service is not wired"),
    )
    .detail("dependency", dependency.to_owned())
    .detail("method", method.to_owned())
}

/// `projects.list` / `projects.get`. A1's session already owns the projection,
/// so this one is real in P1.
pub trait ProjectsPort: Send + Sync {
    fn list(&self, workspace: &WorkspaceId, params: &Map<String, Value>)
        -> Result<Value, AppError>;
    fn get(&self, workspace: &WorkspaceId, params: &Map<String, Value>) -> Result<Value, AppError>;
}

pub struct SessionProjects {
    session: Arc<WorkspaceSession>,
}

impl SessionProjects {
    pub fn new(session: Arc<WorkspaceSession>) -> Self {
        Self { session }
    }
}

fn project_json(id: &str, name: &str, open: bool) -> Value {
    let mut map = Map::new();
    map.insert("projectId".into(), Value::String(id.to_owned()));
    map.insert("id".into(), Value::String(id.to_owned()));
    map.insert("name".into(), Value::String(name.to_owned()));
    map.insert("open".into(), Value::Bool(open));
    Value::Object(map)
}

impl ProjectsPort for SessionProjects {
    fn list(
        &self,
        workspace: &WorkspaceId,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let query = params
            .get("query")
            .and_then(Value::as_str)
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty());
        let projects = self
            .session
            .projects(workspace, true)
            .map_err(storage_error)?;
        let items: Vec<Value> = projects
            .iter()
            .filter(|project| match &query {
                Some(query) => project.name.to_lowercase().contains(query),
                None => true,
            })
            .map(|project| project_json(project.project_id.as_str(), &project.name, project.open))
            .collect();
        let mut out = Map::new();
        out.insert("items".into(), Value::Array(items.clone()));
        out.insert("total".into(), Value::from(items.len()));
        out.insert("projects".into(), Value::Array(items));
        Ok(Value::Object(out))
    }

    fn get(&self, workspace: &WorkspaceId, params: &Map<String, Value>) -> Result<Value, AppError> {
        let project_id = params
            .get("projectId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AppError::new(ErrorCode::InvalidArgument, "projectId is required")
                    .detail("field", "projectId")
            })?;
        let projects = self
            .session
            .projects(workspace, true)
            .map_err(storage_error)?;
        projects
            .iter()
            .find(|project| project.project_id.as_str() == project_id)
            .map(|project| project_json(project.project_id.as_str(), &project.name, project.open))
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::NotFound,
                    format!("project {project_id} was not found"),
                )
                .detail("projectId", project_id.to_owned())
            })
    }
}

pub struct SessionLiterature(pub Arc<WorkspaceSession>);

impl SessionLiterature {
    fn library<'a>(
        &'a self,
        workspace: &'a WorkspaceId,
    ) -> crate::library::literature::Literature<'a> {
        crate::library::literature::Literature {
            session: &self.0,
            workspace,
        }
    }
}

fn required<'a>(params: &'a Map<String, Value>, key: &str) -> Result<&'a str, AppError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| {
            AppError::new(ErrorCode::InvalidArgument, format!("invalid {key}"))
                .detail("field", key.to_owned())
        })
}

impl LiteraturePort for SessionLiterature {
    fn list(
        &self,
        workspace: &WorkspaceId,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let project = required(params, "projectId")?;
        let limit = params
            .get("limit")
            .map_or(Some(100), Value::as_i64)
            .filter(|n| (1..=200).contains(n))
            .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "invalid limit"))?;
        let offset = params
            .get("offset")
            .map_or(Some(0), Value::as_i64)
            .filter(|n| (0..=9007199254740991).contains(n))
            .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "invalid offset"))?;
        let q = match params.get("query") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.chars().count() <= 500 => Some(s.trim().to_owned()),
            _ => return Err(AppError::new(ErrorCode::InvalidArgument, "invalid query")),
        };
        let filters = crate::library::literature::PaperFilters {
            q,
            ..Default::default()
        };
        self.library(workspace)
            .list_papers(project, &filters, limit, offset)
    }

    fn get(&self, workspace: &WorkspaceId, params: &Map<String, Value>) -> Result<Value, AppError> {
        self.library(workspace)
            .get_paper(required(params, "projectId")?, required(params, "paperId")?)
    }

    fn annotations(
        &self,
        workspace: &WorkspaceId,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let (project, paper) = (required(params, "projectId")?, required(params, "paperId")?);
        let library = self.library(workspace);
        // get_paper rejects unlinked documents, including papers in a different project.
        library.get_paper(project, paper)?;
        library.list_annotations(project, paper)
    }
}

/// A4's literature queries (papers, annotations). Read-only for plugins.
pub trait LiteraturePort: Send + Sync {
    fn list(&self, workspace: &WorkspaceId, params: &Map<String, Value>)
        -> Result<Value, AppError>;
    fn get(&self, workspace: &WorkspaceId, params: &Map<String, Value>) -> Result<Value, AppError>;
    fn annotations(
        &self,
        workspace: &WorkspaceId,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError>;
}

/// A4's reader state: `reader.current` and `reader.open`.
pub trait ReaderPort: Send + Sync {
    fn current(&self, workspace: &WorkspaceId) -> Result<Value, AppError>;
    fn open(&self, workspace: &WorkspaceId, params: &Map<String, Value>)
        -> Result<Value, AppError>;
}

/// A3's notes and relations services, already permission-checked by the caller.
pub trait NotesPort: Send + Sync {
    fn list(&self, workspace: &WorkspaceId, params: &Map<String, Value>)
        -> Result<Value, AppError>;
    fn get(&self, workspace: &WorkspaceId, params: &Map<String, Value>) -> Result<Value, AppError>;
    fn create(
        &self,
        workspace: &WorkspaceId,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError>;
    fn save_body(
        &self,
        workspace: &WorkspaceId,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError>;
}

pub trait RelationsPort: Send + Sync {
    fn page(&self, workspace: &WorkspaceId, params: &Map<String, Value>)
        -> Result<Value, AppError>;
    fn add(&self, workspace: &WorkspaceId, params: &Map<String, Value>) -> Result<Value, AppError>;
    fn remove(
        &self,
        workspace: &WorkspaceId,
        params: &Map<String, Value>,
    ) -> Result<Value, AppError>;
}

/// A2's shell: toasts and navigation. Returns whether the host accepted it.
pub trait ShellUiPort: Send + Sync {
    fn toast(&self, plugin_id: &str, params: &Map<String, Value>) -> Result<bool, AppError>;
    fn navigate(&self, plugin_id: &str, params: &Map<String, Value>) -> Result<bool, AppError>;
}

pub trait ClipboardPort: Send + Sync {
    fn write(&self, text: &str) -> Result<bool, AppError>;
}

/// A "not wired yet" implementation for every optional port: the error names
/// the dependency so the renderer, the plugin log and the run report agree.
#[derive(Debug, Clone, Copy)]
pub struct Unwired;

impl LiteraturePort for Unwired {
    fn list(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("literature", "literature.list"))
    }
    fn get(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("literature", "literature.get"))
    }
    fn annotations(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("literature", "literature.annotations"))
    }
}

impl ReaderPort for Unwired {
    /// The native host mounts no reader yet, so "no reader context" is the
    /// honest answer; `reader.open` still fails loudly because it would need
    /// one. Electron's `PluginHostPage` answers `null` here as well.
    fn current(&self, _: &WorkspaceId) -> Result<Value, AppError> {
        Ok(Value::Null)
    }
    fn open(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("reader", "reader.open"))
    }
}

impl NotesPort for Unwired {
    fn list(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("notes", "notes.list"))
    }
    fn get(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("notes", "notes.get"))
    }
    fn create(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("notes", "notes.create"))
    }
    fn save_body(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("notes", "notes.saveBody"))
    }
}

impl RelationsPort for Unwired {
    fn page(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("relations", "relations.page"))
    }
    fn add(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("relations", "relations.add"))
    }
    fn remove(&self, _: &WorkspaceId, _: &Map<String, Value>) -> Result<Value, AppError> {
        Err(unavailable("relations", "relations.remove"))
    }
}

impl ShellUiPort for Unwired {
    fn toast(&self, _: &str, _: &Map<String, Value>) -> Result<bool, AppError> {
        Err(unavailable("shell", "ui.toast"))
    }
    fn navigate(&self, _: &str, _: &Map<String, Value>) -> Result<bool, AppError> {
        Err(unavailable("shell", "ui.navigate"))
    }
}

impl ClipboardPort for Unwired {
    fn write(&self, _: &str) -> Result<bool, AppError> {
        Err(unavailable("shell", "clipboard.write"))
    }
}

/// Host context as last set by `plugins.host.context.set`: the active project
/// plus the theme/locale the panel should render with.
#[derive(Debug, Clone)]
pub struct HostContext {
    pub active_project_id: Option<String>,
    pub theme: String,
    pub locale: String,
    pub workspace_name: String,
}

impl Default for HostContext {
    fn default() -> Self {
        Self {
            active_project_id: None,
            theme: "light".to_owned(),
            locale: "zh".to_owned(),
            workspace_name: String::new(),
        }
    }
}

#[derive(Clone, Default)]
pub struct HostContextState {
    inner: Arc<Mutex<HostContext>>,
}

impl HostContextState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> HostContext {
        self.inner
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    pub fn set(
        &self,
        active_project_id: Option<String>,
        theme: Option<String>,
        locale: Option<String>,
    ) {
        if let Ok(mut value) = self.inner.lock() {
            value.active_project_id = active_project_id;
            if let Some(theme) = theme {
                value.theme = theme;
            }
            if let Some(locale) = locale {
                value.locale = locale;
            }
        }
    }

    pub fn set_workspace_name(&self, name: String) {
        if let Ok(mut value) = self.inner.lock() {
            value.workspace_name = name;
        }
    }

    pub fn as_json(&self) -> Value {
        let context = self.snapshot();
        let mut map = Map::new();
        map.insert(
            "activeProjectId".into(),
            context
                .active_project_id
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map.insert(
            "workspaceName".into(),
            Value::String(context.workspace_name.clone()),
        );
        map.insert("locale".into(), Value::String(context.locale.clone()));
        map.insert("theme".into(), Value::String(context.theme.clone()));
        Value::Object(map)
    }
}
