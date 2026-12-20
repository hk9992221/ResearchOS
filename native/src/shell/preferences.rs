//! Real, file-backed application preferences and config.
//!
//! Under Electron these lived in the main process (`AppIntegration`) and were
//! never implemented for the Tauri build. They are app-level state, not
//! workspace data, so the shell owns them: one JSON document in the OS app
//! config directory, written atomically.
//!
//! Corrupt or out-of-contract values are reported as `CONFIG_CORRUPT` instead
//! of being silently replaced by defaults: silent reset would look like the
//! user's language/theme choice never happened.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::contracts::{AppError, ErrorCode};

/// Mirrors `AppConfig.schemaVersion` in `packages/shared/src/types/app.ts`.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

const FILE_NAME: &str = "preferences.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPreferences {
    /// `en` | `zh`.
    pub locale: String,
    /// `system` | `light` | `dark`.
    pub theme: String,
    /// `0` (Sunday) | `1` (Monday).
    pub week_starts_on: u8,
    pub timezone: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub schema_version: u32,
    pub workspace_root: Option<String>,
    pub zotero_data_dir: Option<String>,
    /// `en` | `zh`.
    pub language: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PreferencesFile {
    #[serde(default)]
    preferences: Option<AppPreferences>,
    #[serde(default)]
    config: Option<AppConfig>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    recent: std::collections::BTreeMap<String, Vec<serde_json::Value>>,
}

#[derive(Debug, Clone)]
pub struct PreferencesStore {
    path: PathBuf,
    updates: std::sync::Arc<std::sync::Mutex<()>>,
}

impl PreferencesStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            updates: Default::default(),
        }
    }

    /// `%APPDATA%\ResearchOS\preferences.json` on Windows,
    /// `$HOME/Library/Application Support/ResearchOS/...` on macOS, and
    /// `$XDG_CONFIG_HOME/researchos/...` elsewhere (real user config dir, not
    /// a placeholder path inside the app bundle).
    pub fn default_path() -> Result<PathBuf, AppError> {
        let base = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else if cfg!(target_os = "macos") {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join("Library/Application Support"))
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
                })
        };
        let base = base.ok_or_else(|| {
            AppError::new(
                ErrorCode::CapabilityInvalid,
                "Cannot locate the application config directory",
            )
        })?;
        let folder = if cfg!(any(windows, target_os = "macos")) {
            "ResearchOS"
        } else {
            "researchos"
        };
        Ok(base.join(folder).join(FILE_NAME))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get_preferences(&self) -> Result<AppPreferences, AppError> {
        Ok(self.load()?.preferences.unwrap_or_else(default_preferences))
    }

    pub fn get_config(&self) -> Result<AppConfig, AppError> {
        Ok(self.load()?.config.unwrap_or_else(default_config))
    }

    /// Replaces the preferences document with validated values. Only used once
    /// a caller owns a real edit; the pilot `app.preferences.get` is read-only.
    pub fn set_preferences(&self, preferences: AppPreferences) -> Result<AppPreferences, AppError> {
        let _guard = self.updates.lock().unwrap_or_else(|e| e.into_inner());
        validate_preferences(&preferences)?;
        let mut file = self.load()?;
        file.preferences = Some(preferences.clone());
        self.save(&file)?;
        Ok(preferences)
    }

    pub fn set_config(&self, config: AppConfig) -> Result<AppConfig, AppError> {
        let _guard = self.updates.lock().unwrap_or_else(|e| e.into_inner());
        validate_config(&config)?;
        let mut file = self.load()?;
        file.config = Some(config.clone());
        self.save(&file)?;
        Ok(config)
    }

    pub fn recent(&self) -> Result<serde_json::Value, AppError> {
        let mut file = self.load()?;
        let key = file
            .config
            .and_then(|c| c.workspace_root)
            .unwrap_or_default();
        Ok(serde_json::json!(file
            .recent
            .remove(&key)
            .unwrap_or_default()))
    }
    pub fn remember_project(&self, key: &str, name: &str) -> Result<(), AppError> {
        let _guard = self.updates.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.load()?;
        let Some(root) = file.config.as_ref().and_then(|c| c.workspace_root.clone()) else {
            return Ok(());
        };
        let items = file.recent.entry(root).or_default();
        items.retain(|v| v["projectId"] != key);
        items.insert(
            0,
            serde_json::json!({"projectId":key,"name":name,"openedAt":super::time::now_iso8601()}),
        );
        items.truncate(25);
        self.save(&file)
    }

    fn load(&self) -> Result<PreferencesFile, AppError> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(PreferencesFile::default())
            }
            Err(error) => {
                return Err(AppError::new(
                    ErrorCode::ConfigCorrupt,
                    format!("Cannot read preferences: {error}"),
                )
                .detail("path", self.path.display().to_string()))
            }
        };
        let file: PreferencesFile = serde_json::from_slice(&bytes).map_err(|error| {
            AppError::new(
                ErrorCode::ConfigCorrupt,
                format!("Preferences are not valid JSON: {error}"),
            )
            .detail("path", self.path.display().to_string())
        })?;
        if let Some(preferences) = &file.preferences {
            validate_preferences(preferences)?;
        }
        if let Some(config) = &file.config {
            validate_config(config)?;
        }
        Ok(file)
    }

    fn save(&self, file: &PreferencesFile) -> Result<(), AppError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                AppError::new(
                    ErrorCode::Internal,
                    format!("Cannot create the config directory: {error}"),
                )
                .detail("path", parent.display().to_string())
            })?;
        }
        let body = serde_json::to_vec_pretty(file).map_err(|error| {
            AppError::new(
                ErrorCode::Internal,
                format!("Cannot serialize preferences: {error}"),
            )
        })?;
        // Write-then-rename: a crash mid-write must not truncate the file.
        let temporary = self
            .path
            .with_extension(format!("json.{}.tmp", crate::contracts::RequestId::next()));
        {
            let mut file = fs::File::create_new(&temporary).map_err(|error| {
                AppError::new(
                    ErrorCode::Internal,
                    format!("Cannot write preferences: {error}"),
                )
                .detail("path", temporary.display().to_string())
            })?;
            file.write_all(&body).map_err(|error| {
                AppError::new(
                    ErrorCode::Internal,
                    format!("Cannot write preferences: {error}"),
                )
                .detail("path", temporary.display().to_string())
            })?;
            file.sync_all().map_err(|error| {
                AppError::new(
                    ErrorCode::Internal,
                    format!("Cannot flush preferences: {error}"),
                )
                .detail("path", temporary.display().to_string())
            })?;
        }
        fs::rename(&temporary, &self.path).map_err(|error| {
            let _ = fs::remove_file(&temporary);
            AppError::new(
                ErrorCode::Internal,
                format!("Cannot replace preferences: {error}"),
            )
            .detail("path", self.path.display().to_string())
        })
    }
}

pub fn default_preferences() -> AppPreferences {
    AppPreferences {
        locale: "en".to_owned(),
        theme: "system".to_owned(),
        week_starts_on: 1,
        timezone: std::env::var("TZ")
            .ok()
            .filter(|zone| !zone.trim().is_empty())
            .unwrap_or_else(|| "UTC".to_owned()),
    }
}

pub fn default_config() -> AppConfig {
    AppConfig {
        schema_version: CONFIG_SCHEMA_VERSION,
        workspace_root: None,
        zotero_data_dir: None,
        language: "en".to_owned(),
    }
}

pub fn validate_preferences(preferences: &AppPreferences) -> Result<(), AppError> {
    if preferences.locale != "en" && preferences.locale != "zh" {
        return Err(invalid("locale", &preferences.locale));
    }
    if !matches!(preferences.theme.as_str(), "system" | "light" | "dark") {
        return Err(invalid("theme", &preferences.theme));
    }
    if preferences.week_starts_on > 1 {
        return Err(invalid(
            "weekStartsOn",
            &preferences.week_starts_on.to_string(),
        ));
    }
    if preferences.timezone.trim().is_empty() {
        return Err(invalid("timezone", ""));
    }
    Ok(())
}

pub fn validate_config(config: &AppConfig) -> Result<(), AppError> {
    if config.schema_version != CONFIG_SCHEMA_VERSION {
        return Err(invalid("schemaVersion", &config.schema_version.to_string()));
    }
    if config.language != "en" && config.language != "zh" {
        return Err(invalid("language", &config.language));
    }
    Ok(())
}

fn invalid(field: &str, value: &str) -> AppError {
    AppError::new(
        ErrorCode::ConfigCorrupt,
        "Preferences contain an invalid value",
    )
    .detail("field", field)
    .detail("value", value)
}
