//! The narrow seam between shell logic and the platform.
//!
//! All window/platform access goes through [`ShellHost`]: it is the only place
//! that touches a `tauri::AppHandle`, which keeps the handlers testable with
//! real stores and a recording host instead of a mocked half of Tauri.
//!
//! The production host is [`TauriShellHost`]. It reads the main window from the
//! platform (label `main`), never from a renderer payload.

use crate::contracts::{AppError, AppEvent, ErrorCode};

/// `app.pickFolder` request, matching `OpenPathRequest` in the shared contract.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickFolderRequest {
    pub title: Option<String>,
    pub default_path: Option<String>,
    pub multi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedPaths {
    pub canceled: bool,
    pub paths: Vec<String>,
}

/// Process platform in the `process.platform` spelling the renderer already
/// understands (`win32`, `darwin`, `linux`, ...).
pub fn platform_label() -> String {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
    .to_owned()
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileRequest {
    pub title: Option<String>,
    pub default_path: Option<String>,
    #[serde(default)]
    pub filters: Vec<FileFilter>,
    #[serde(default)]
    pub multi: bool,
    pub content: Option<String>,
}
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

pub trait ShellHost: Send + Sync {
    fn write_clipboard(&self, _text: &str) -> Result<(), AppError> {
        Err(AppError::new(
            ErrorCode::ExternalUnavailable,
            "Clipboard unavailable",
        ))
    }
    fn select_file(
        &self,
        _request: &FileRequest,
        _save: bool,
    ) -> Result<Vec<std::path::PathBuf>, AppError> {
        Err(AppError::new(
            ErrorCode::ExternalUnavailable,
            "File picker unavailable",
        ))
    }
    fn open_mineru_tokens(&self) -> Result<(), AppError> {
        Err(AppError::new(
            ErrorCode::ExternalUnavailable,
            "Browser unavailable",
        ))
    }
    fn reveal(&self, _path: &std::path::Path) -> Result<(), AppError> {
        Err(AppError::new(
            ErrorCode::ExternalUnavailable,
            "File manager unavailable",
        ))
    }
    fn set_theme(&self, _mode: &str) -> Result<(), AppError> {
        Ok(())
    }
    fn dashboard(&self) -> Option<std::sync::Arc<dyn crate::contracts::DashboardPort>> {
        None
    }
    /// Best-effort event delivery, like `EventPort`.
    fn emit(&self, event: &AppEvent);

    /// Real OS dark-mode state for the main window.
    fn system_theme_dark(&self) -> Result<bool, AppError>;

    /// Real OS folder picker. Only callable from the main window's handler.
    fn pick_folder(&self, request: &PickFolderRequest) -> Result<PickedPaths, AppError>;

    /// Closes the main window after a clean close flush. The resulting
    /// `CloseRequested` is allowed through by `ShellState`.
    fn close_main_window(&self) -> Result<(), AppError>;

    #[cfg(windows)]
    fn install_update(&self, _setup: &std::path::Path) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

pub struct TauriShellHost {
    app: tauri::AppHandle,
}

impl TauriShellHost {
    pub fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }

    fn main_window(&self) -> Result<tauri::WebviewWindow, AppError> {
        use tauri::Manager;
        self.app
            .get_webview_window(crate::contracts::MAIN_WINDOW_LABEL)
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::CapabilityInvalid,
                    "The main window is not available",
                )
            })
    }
}

impl ShellHost for TauriShellHost {
    fn write_clipboard(&self, text: &str) -> Result<(), AppError> {
        #[cfg(feature = "qa-fixtures")]
        if super::fixtures::port().is_some() {
            return Ok(());
        }
        static OWNER: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);
        let mut owner = OWNER.lock().unwrap_or_else(|e| e.into_inner());
        let failed =
            |e: arboard::Error| AppError::new(ErrorCode::ExternalUnavailable, e.to_string());
        if owner.is_none() {
            *owner = Some(arboard::Clipboard::new().map_err(failed)?)
        }
        owner
            .as_mut()
            .ok_or_else(|| AppError::new(ErrorCode::ExternalUnavailable, "Clipboard unavailable"))?
            .set_text(text)
            .map_err(failed)
    }
    fn set_theme(&self, mode: &str) -> Result<(), AppError> {
        let theme = match mode {
            "dark" => Some(tauri::Theme::Dark),
            "light" => Some(tauri::Theme::Light),
            _ => None,
        };
        self.main_window()?
            .set_theme(theme)
            .map_err(|e| AppError::new(ErrorCode::Internal, e.to_string()))
    }
    fn select_file(
        &self,
        request: &FileRequest,
        save: bool,
    ) -> Result<Vec<std::path::PathBuf>, AppError> {
        #[cfg(feature = "qa-fixtures")]
        if super::fixtures::port().is_some() {
            return super::fixtures::pick(if save { "save" } else { "open" });
        }
        use tauri_plugin_dialog::DialogExt;
        let mut dialog = self.app.dialog().file().set_parent(&self.main_window()?);
        if let Some(title) = &request.title {
            dialog = dialog.set_title(title)
        }
        if let Some(path) = &request.default_path {
            let path = std::path::Path::new(path);
            if path.is_dir() {
                dialog = dialog.set_directory(path)
            } else {
                if let Some(dir) = path.parent().filter(|p| p.is_dir()) {
                    dialog = dialog.set_directory(dir)
                }
                if let Some(file) = path.file_name() {
                    dialog = dialog.set_file_name(file.to_string_lossy())
                }
            }
        }
        for filter in &request.filters {
            let exts = filter
                .extensions
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            dialog = dialog.add_filter(filter.name.clone(), &exts)
        }
        let result = if save {
            dialog.blocking_save_file().map(|p| vec![p])
        } else if request.multi {
            dialog.blocking_pick_files()
        } else {
            dialog.blocking_pick_file().map(|p| vec![p])
        };
        result
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                p.into_path()
                    .map_err(|e| AppError::new(ErrorCode::Internal, e.to_string()))
            })
            .collect()
    }
    fn open_mineru_tokens(&self) -> Result<(), AppError> {
        #[cfg(feature = "qa-fixtures")]
        if super::fixtures::port().is_some() {
            return Ok(());
        }
        // Only this fixed public address can leave the webview. No credential
        // or caller-provided URL is ever passed to the system browser.
        #[cfg(windows)]
        let launcher = "explorer.exe";
        #[cfg(target_os = "macos")]
        let launcher = "open";
        #[cfg(all(unix, not(target_os = "macos")))]
        let launcher = "xdg-open";
        let mut child = std::process::Command::new(launcher)
            .arg("https://mineru.net/apiManage/token")
            .spawn()
            .map_err(|e| AppError::new(ErrorCode::ExternalUnavailable, e.to_string()))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
    fn reveal(&self, path: &std::path::Path) -> Result<(), AppError> {
        #[cfg(feature = "qa-fixtures")]
        if super::fixtures::port().is_some() {
            return Ok(());
        }
        use std::process::Command;
        #[cfg(windows)]
        let mut command = Command::new("explorer.exe");
        #[cfg(windows)]
        if path.is_dir() {
            command.arg(path);
        } else {
            command.arg("/select,").arg(path);
        }
        #[cfg(target_os = "macos")]
        let mut command = Command::new("open");
        #[cfg(target_os = "macos")]
        command.arg("-R").arg(path);
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut command = Command::new("xdg-open");
        #[cfg(all(unix, not(target_os = "macos")))]
        command.arg(if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        });
        let mut child = command
            .spawn()
            .map_err(|e| AppError::new(ErrorCode::ExternalUnavailable, e.to_string()))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    fn dashboard(&self) -> Option<std::sync::Arc<dyn crate::contracts::DashboardPort>> {
        Some(std::sync::Arc::new(
            super::dashboard_port::TauriDashboard::new(self.app.clone()),
        ))
    }
    fn emit(&self, event: &AppEvent) {
        use tauri::Emitter;
        // The channel carries the `researchos:event:` prefix; the renderer
        // bridge listens on exactly that name.
        if let Err(error) = self.app.emit(&event.channel(), event.to_json()) {
            eprintln!(
                "researchos-native: failed to emit {}: {error}",
                event.channel()
            );
        }
    }

    fn system_theme_dark(&self) -> Result<bool, AppError> {
        let theme = self.main_window()?.theme().map_err(|error| {
            AppError::new(
                ErrorCode::Internal,
                format!("Cannot read the window theme: {error}"),
            )
        })?;
        Ok(matches!(theme, tauri::Theme::Dark))
    }

    fn pick_folder(&self, request: &PickFolderRequest) -> Result<PickedPaths, AppError> {
        use tauri_plugin_dialog::DialogExt;

        #[cfg(feature = "qa-fixtures")]
        if super::fixtures::port().is_some() {
            let paths = super::fixtures::pick("folder")?
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            return Ok(PickedPaths {
                canceled: paths.is_empty(),
                paths,
            });
        }
        let mut dialog = self.app.dialog().file();
        if let Some(title) = &request.title {
            dialog = dialog.set_title(title);
        }
        if let Some(directory) = &request.default_path {
            dialog = dialog.set_directory(directory);
        }
        // Blocking is correct here: the dispatcher runs handlers on its
        // blocking pool, and the dialog plugin marshals to the UI thread.
        let picked = if request.multi {
            dialog.blocking_pick_folders()
        } else {
            dialog.blocking_pick_folder().map(|folder| vec![folder])
        };
        let Some(folders) = picked else {
            return Ok(PickedPaths {
                canceled: true,
                paths: Vec::new(),
            });
        };
        let mut paths = Vec::with_capacity(folders.len());
        for folder in folders {
            let path = folder.into_path().map_err(|error| {
                AppError::new(
                    ErrorCode::Internal,
                    format!("Cannot resolve the picked folder: {error}"),
                )
            })?;
            paths.push(path.to_string_lossy().into_owned());
        }
        Ok(PickedPaths {
            canceled: false,
            paths,
        })
    }

    #[cfg(windows)]
    fn install_update(&self, setup: &std::path::Path) -> std::io::Result<()> {
        // Never execute a fixture, even when its checksum matches the test feed.
        if cfg!(feature = "qa-fixtures") || std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        // NSIS passive update, preserving the install location and relaunching on success.
        std::process::Command::new(setup)
            .args(["/P", "/UPDATE", "/R"])
            .spawn()?;
        self.app.exit(0);
        Ok(())
    }

    fn close_main_window(&self) -> Result<(), AppError> {
        self.main_window()?.close().map_err(|error| {
            AppError::new(
                ErrorCode::Internal,
                format!("Cannot close the window: {error}"),
            )
        })
    }
}
