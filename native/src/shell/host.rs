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

pub trait ShellHost: Send + Sync {
    /// Best-effort event delivery, like `EventPort`.
    fn emit(&self, event: &AppEvent);

    /// Real OS dark-mode state for the main window.
    fn system_theme_dark(&self) -> Result<bool, AppError>;

    /// Real OS folder picker. Only callable from the main window's handler.
    fn pick_folder(&self, request: &PickFolderRequest) -> Result<PickedPaths, AppError>;

    /// Closes the main window after a clean close flush. The resulting
    /// `CloseRequested` is allowed through by `ShellState`.
    fn close_main_window(&self) -> Result<(), AppError>;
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

    fn close_main_window(&self) -> Result<(), AppError> {
        self.main_window()?.close().map_err(|error| {
            AppError::new(
                ErrorCode::Internal,
                format!("Cannot close the window: {error}"),
            )
        })
    }
}
