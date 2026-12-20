//! Restore the last successful workspace. The Electron config is read only
//! for an initial path. A separate test profile can restrict all paths.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;

use super::preferences::PreferencesStore;
use crate::contracts::{AppError, CommandOutcome, ErrorCode, Payload, RequestContext};
use crate::dispatch::DomainHandler;
use crate::storage::{session::to_app_error, workspace, StorageHandlers, WorkspaceSession};

const ISOLATED_ROOT: &str = "RESEARCHOS_ISOLATED_ROOT";

#[derive(Deserialize)]
struct LegacyConfig {
    schema_version: u32,
    workspace_root: String,
}

#[derive(Clone)]
pub struct WorkspaceProfile {
    root: Option<PathBuf>,
    store: PreferencesStore,
    profile_dirs: Vec<PathBuf>,
}

fn unsafe_path() -> AppError {
    AppError::new(
        ErrorCode::Forbidden,
        "Test paths must stay in the isolated profile",
    )
}

fn inside(root: &Path, path: &Path) -> Result<(), AppError> {
    if path == root
        || path.strip_prefix(root).map_or(true, |relative| {
            relative.iter().any(|part| {
                let name = part.to_string_lossy();
                name.contains(':') || name.ends_with(['.', ' '])
            })
        })
    {
        return Err(unsafe_path());
    }
    workspace::ensure_inside(root, path).map_err(|_| unsafe_path())
}

impl WorkspaceProfile {
    pub fn desktop(store: PreferencesStore) -> Self {
        Self {
            root: None,
            store,
            profile_dirs: Vec::new(),
        }
    }

    pub fn from_env(store: PreferencesStore) -> Result<Self, AppError> {
        let Some(root) = std::env::var_os(ISOLATED_ROOT) else {
            return Ok(Self::desktop(store));
        };
        let keys: &[&str] = if cfg!(windows) {
            &[
                "APPDATA",
                "LOCALAPPDATA",
                "WEBVIEW2_USER_DATA_FOLDER",
                "TEMP",
                "TMP",
            ]
        } else if cfg!(target_os = "macos") {
            &["HOME", "TMPDIR"]
        } else {
            &[
                "XDG_CONFIG_HOME",
                "XDG_CACHE_HOME",
                "XDG_DATA_HOME",
                "TMPDIR",
            ]
        };
        let directories = keys
            .iter()
            .map(|name| {
                std::env::var_os(name)
                    .map(PathBuf::from)
                    .ok_or_else(unsafe_path)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let profile = Self::isolated(PathBuf::from(root), store, directories)?;
        inside(
            profile.root.as_deref().ok_or_else(unsafe_path)?,
            &workspace::default_snapshot_root().ok_or_else(unsafe_path)?,
        )?;
        Ok(profile)
    }

    pub fn isolated(
        root: PathBuf,
        store: PreferencesStore,
        profile_dirs: Vec<PathBuf>,
    ) -> Result<Self, AppError> {
        if !root.is_absolute() || root.parent().is_none() || profile_dirs.is_empty() {
            return Err(unsafe_path());
        }
        let volume = root.ancestors().last().ok_or_else(unsafe_path)?;
        inside(volume, &root)?;
        for path in &profile_dirs {
            inside(&root, path)?;
            if !path.is_dir() {
                return Err(unsafe_path());
            }
        }
        inside(&root, store.path())?;
        Ok(Self {
            root: Some(root),
            store,
            profile_dirs,
        })
    }

    fn validate_path(&self, path: &Path) -> Result<(), AppError> {
        if let Some(root) = &self.root {
            inside(root, path)?;
        }
        Ok(())
    }

    fn validate_workspace(&self, path: &Path) -> Result<(), AppError> {
        self.validate_path(path)?;
        if !path.is_absolute() || path.parent().is_none() {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "Invalid workspace directory",
            ));
        }
        if self
            .profile_dirs
            .iter()
            .any(|dir| path.starts_with(dir) || dir.starts_with(path))
        {
            return Err(unsafe_path());
        }
        Ok(())
    }

    fn startup_root(&self) -> Result<Option<PathBuf>, AppError> {
        self.validate_path(self.store.path())?;
        if let Some(last) = self.store.get_config()?.workspace_root {
            return Ok(Some(PathBuf::from(last)));
        }
        let legacy = self.store.path().with_file_name("config.json");
        self.validate_path(&legacy)?;
        let corrupt = || {
            AppError::new(
                ErrorCode::ConfigCorrupt,
                "Cannot read the workspace setting",
            )
        };
        let bytes = match fs::read(legacy) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(corrupt()),
        };
        let config: LegacyConfig = serde_json::from_slice(&bytes).map_err(|_| corrupt())?;
        if config.schema_version != 1 {
            return Err(corrupt());
        }
        Ok((!config.workspace_root.is_empty()).then(|| PathBuf::from(config.workspace_root)))
    }

    /// A missing or unusable workspace leaves the initial gate closed. Never
    /// fall back to an older generation or create a missing database.
    pub fn restore(&self, session: &WorkspaceSession) -> Result<(), AppError> {
        if let Some(root) = self.startup_root()? {
            self.validate_workspace(&root)?;
            session.open(&root).map_err(|error| to_app_error(&error))?;
            self.remember(session)?;
        }
        Ok(())
    }

    /// Only an isolated launch may supply an export file. Use the
    /// exact canonical workspace root that the editor uses in its storage keys.
    pub fn handoff_script(
        &self,
        session: &WorkspaceSession,
        path: &Path,
    ) -> Result<String, AppError> {
        inside(self.root.as_deref().ok_or_else(unsafe_path)?, path)?;
        let root = session.root().ok_or_else(unsafe_path)?;
        self.validate_workspace(&root)?;
        if path.starts_with(&root) || !path.is_file() {
            return Err(unsafe_path());
        }
        let bytes = fs::read(path)
            .map_err(|_| AppError::new(ErrorCode::InvalidArgument, "Cannot read draft handoff"))?;
        let entries =
            super::drafts::renderer_entries(&bytes, root.to_str().ok_or_else(unsafe_path)?)?;
        // Tauri's initialization script targets the main frame. Restrict it to
        // the packaged app origin too. Serialize values as JSON, never code.
        let data = entries
            .replace('<', "\\u003c")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        Ok(format!(
            r#"
; if (window === window.top && (
  location.origin === "http://tauri.localhost" || location.origin === "https://tauri.localhost"
  || (location.protocol === "tauri:" && location.hostname === "localhost")
)) {{
  Object.defineProperty(window, "__RESEARCHOS_DRAFT_IMPORT__", {{ configurable: true, value: {data} }});
}}
"#
        ))
    }

    fn remember(&self, session: &WorkspaceSession) -> Result<(), AppError> {
        let root = session.root().ok_or_else(unsafe_path)?;
        self.validate_workspace(&root)?;
        self.validate_path(self.store.path())?;
        let mut config = self.store.get_config()?;
        let next = Some(root.to_str().ok_or_else(unsafe_path)?.to_owned());
        if config.workspace_root != next {
            config.workspace_root = next;
            self.store.set_config(config)?;
        }
        Ok(())
    }

    pub fn bind(self, storage: StorageHandlers) -> impl DomainHandler {
        let registry: std::sync::Arc<
            std::sync::OnceLock<std::sync::Weak<crate::dispatch::DomainRegistry>>,
        > = Default::default();
        let services = registry.clone();
        let validator = self.clone();
        let profile = self.clone();
        let storage = storage.with_migration_profile(
            move |root| validator.validate_workspace(root),
            move |session| {
                let saved = profile.remember(session);
                if let Some(reg) = services.get().and_then(std::sync::Weak::upgrade) {
                    if let Some(mcp) = reg.get("mcp.status") {
                        mcp.workspace_changed();
                    }
                }
                saved
            },
        );
        ProfileStorage {
            registry,
            profile: self,
            storage,
            transition: Mutex::new(()),
        }
    }
}

/// A failed open must never update the
/// next startup pointer, and a workspace close retains the last good path.
struct ProfileStorage {
    registry: std::sync::Arc<std::sync::OnceLock<std::sync::Weak<crate::dispatch::DomainRegistry>>>,
    profile: WorkspaceProfile,
    storage: StorageHandlers,
    transition: Mutex<()>,
}

impl DomainHandler for ProfileStorage {
    fn attach_registry(&self, registry: std::sync::Weak<crate::dispatch::DomainRegistry>) {
        let _ = self.registry.set(registry);
    }
    fn name(&self) -> &'static str {
        self.storage.name()
    }
    fn channels(&self) -> &'static [&'static str] {
        self.storage.channels()
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome, AppError> {
        let _guard = if matches!(
            channel,
            "workspace.open" | "workspace.close" | "workspace.create"
        ) {
            Some(self.transition.try_lock().map_err(|_| {
                AppError::new(
                    ErrorCode::Conflict,
                    "A workspace change is already in progress",
                )
            })?)
        } else {
            None
        };
        if matches!(
            channel,
            "workspace.open" | "workspace.scan" | "workspace.create"
        ) {
            if let Some(root) = payload
                .as_value()
                .and_then(|v| v.get("root"))
                .and_then(|v| v.as_str())
            {
                self.profile.validate_workspace(Path::new(root))?;
            }
        }
        let mut outcome = self.storage.handle(ctx, channel, payload)?;
        if channel == "workspace.projects.open" {
            if let CommandOutcome::Data(v) = &outcome {
                if let (Some(id), Some(name)) = (v["projectId"].as_str(), v["name"].as_str()) {
                    if let Err(err) = self.profile.store.remember_project(id, name) {
                        eprintln!("Cannot update recent projects ({})", err.code().as_str());
                    }
                }
            }
        }
        if matches!(channel, "workspace.open" | "workspace.create") {
            if let Err(error) = self.profile.remember(self.storage.session()) {
                // The transition has committed. Reporting a failed open here
                // would leave the renderer attached to the wrong workspace.
                eprintln!(
                    "researchos-native: could not remember workspace ({})",
                    error.code().as_str()
                );
                if let CommandOutcome::Data(value) = &mut outcome {
                    if let Some(warnings) = value.get_mut("warnings").and_then(|v| v.as_array_mut())
                    {
                        warnings.push("Could not save the last workspace location".into());
                    }
                }
            }
        }
        Ok(outcome)
    }
}
