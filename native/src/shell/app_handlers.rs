//! The `app.*` pilot: real answers from native state, never hardcoded.
//!
//! Registered channels: `app.info`, `app.config.get`, `app.preferences.get`,
//! `app.theme.get`, `app.flush`, `app.log`, `app.pickFolder`.
//!
//! Every value comes from a real source:
//! - version: the compiled crate (`CARGO_PKG_VERSION`);
//! - platform: the OS this process runs on;
//! - locale/theme config: the on-disk preferences document;
//! - dark mode: the live main-window theme;
//! - flush result: the coordinator that the window close path also uses.

use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::contracts::{AppError, CommandOutcome, ErrorCode, RequestContext};
use crate::dispatch::DomainHandler;

use super::flush::{parse_ack_payload, Acknowledgement, CloseVerdict, FlushReason};
use super::host::{platform_label, PickFolderRequest, ShellHost};
use super::preferences::{AppConfig, AppPreferences, PreferencesStore};
use super::time::now_iso8601;
use super::window::ShellState;

pub const APP_CHANNELS: &[&str] = &[
    "app.info",
    "app.update.check",
    "app.update.download",
    "app.config.get",
    "app.preferences.get",
    "app.theme.get",
    "app.flush",
    "app.log",
    "app.pickFolder",
];

pub struct AppHandlers {
    host: Arc<dyn ShellHost>,
    store: PreferencesStore,
    shell: Arc<ShellState>,
}

impl AppHandlers {
    pub fn new(host: Arc<dyn ShellHost>, store: PreferencesStore, shell: Arc<ShellState>) -> Self {
        Self { host, store, shell }
    }

    fn preferences(&self) -> Result<AppPreferences, AppError> {
        self.store.get_preferences()
    }

    fn config(&self) -> Result<AppConfig, AppError> {
        self.store.get_config()
    }

    fn info(&self) -> Result<Value, AppError> {
        let preferences = self.preferences()?;
        let config = self.config()?;
        Ok(json!({
            "appVersion": env!("CARGO_PKG_VERSION"),
            // There is no Electron/Node runtime in this build. Empty strings
            // say "not applicable"; a made-up version would be a fake.
            "electron": "",
            "node": "",
            "chrome": "",
            "platform": platform_label(),
            "locale": preferences.locale,
            "workspaceRoot": config.workspace_root,
            "schemaVersion": config.schema_version,
        }))
    }

    fn theme(&self) -> Result<Value, AppError> {
        let preferences = self.preferences()?;
        let dark = self.host.system_theme_dark()?;
        Ok(json!({ "mode": preferences.theme, "dark": dark }))
    }

    fn flush(&self, payload: crate::contracts::Payload) -> Result<CommandOutcome, AppError> {
        let value = payload
            .as_value()
            .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "Invalid command payload"))?;
        let (reason, request_id, failed) = parse_ack_payload(value)?;
        // The coordinator checks the id again under its lock. A superseding
        // request between these two checks cannot accept the previous ticket.
        let matching = self.shell.pending().is_some_and(|ticket| {
            ticket.reason() == reason && Some(ticket.request_id()) == request_id.as_deref()
        });
        let acknowledgement = match reason {
            _ if !matching => Acknowledgement::Idle,
            FlushReason::Close => self
                .shell
                .acknowledge_close(request_id.as_deref(), failed)
                .map_or(Acknowledgement::Idle, |verdict| match verdict {
                    CloseVerdict::Allow => Acknowledgement::Accepted {
                        reason,
                        failed: false,
                    },
                    CloseVerdict::Refuse(_) => Acknowledgement::Accepted {
                        reason,
                        failed: true,
                    },
                }),
            FlushReason::SwitchWorkspace | FlushReason::Backup => {
                self.shell.acknowledge(request_id.as_deref(), failed)
            }
        };

        let flushed = matches!(
            acknowledgement,
            Acknowledgement::Accepted { failed: false, .. }
        );
        if flushed && reason == FlushReason::Close {
            if let Err(error) = self.host.close_main_window() {
                // The window is still open; do not arm the next close.
                self.shell.clear_allow();
                return Err(error);
            }
        }
        Ok(CommandOutcome::data(json!({
            "flushed": flushed,
            "at": now_iso8601(),
        })))
    }

    fn pick_folder(&self, payload: crate::contracts::Payload) -> Result<CommandOutcome, AppError> {
        let body: &Map<String, Value> = payload.object()?;
        let field = |name: &str| match body.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) if !value.is_empty() => Ok(Some(value.clone())),
            Some(_) => Err(
                AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                    .detail("field", name),
            ),
        };
        let multi = match body.get("multi") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return Err(
                    AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                        .detail("field", "multi"),
                )
            }
        };
        let request = PickFolderRequest {
            title: field("title")?,
            default_path: field("defaultPath")?,
            multi,
        };
        let picked = self.host.pick_folder(&request)?;
        Ok(CommandOutcome::data(json!({
            "canceled": picked.canceled,
            "paths": picked.paths,
        })))
    }

    fn log(payload: crate::contracts::Payload) -> Result<CommandOutcome, AppError> {
        let body: &Map<String, Value> = payload.object()?;
        let level = body
            .get("level")
            .and_then(Value::as_str)
            .filter(|level| matches!(*level, "info" | "warn" | "error"))
            .ok_or_else(|| {
                AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                    .detail("field", "level")
            })?;
        let message = body
            .get("message")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .ok_or_else(|| {
                AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                    .detail("field", "message")
            })?;
        let fields = match body.get("fields") {
            None | Some(Value::Null) => None,
            Some(Value::Object(fields)) => Some(fields),
            Some(_) => {
                return Err(
                    AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                        .detail("field", "fields"),
                )
            }
        };
        let line = json!({ "level": level, "message": message, "fields": fields });
        eprintln!("researchos-native app.log {line}");
        Ok(CommandOutcome::empty())
    }
}

impl DomainHandler for AppHandlers {
    fn name(&self) -> &'static str {
        "app"
    }

    fn channels(&self) -> &'static [&'static str] {
        APP_CHANNELS
    }

    fn handle(
        &self,
        _ctx: &RequestContext,
        channel: &str,
        payload: crate::contracts::Payload,
    ) -> Result<CommandOutcome, AppError> {
        match channel {
            "app.info" => Ok(CommandOutcome::data(self.info()?)),
            "app.update.check" => Ok(CommandOutcome::data(super::updates::check())),
            "app.update.download" => Ok(CommandOutcome::data(super::updates::download(
                self.host.as_ref(),
                payload,
            )?)),
            "app.config.get" => {
                let config = self.config()?;
                Ok(CommandOutcome::data(json!({
                    "schemaVersion": config.schema_version,
                    "workspaceRoot": config.workspace_root,
                    "zoteroDataDir": config.zotero_data_dir,
                    "language": config.language,
                })))
            }
            "app.preferences.get" => {
                let preferences = self.preferences()?;
                Ok(CommandOutcome::data(json!({
                    "locale": preferences.locale,
                    "theme": preferences.theme,
                    "weekStartsOn": preferences.week_starts_on,
                    "timezone": preferences.timezone,
                })))
            }
            "app.theme.get" => Ok(CommandOutcome::data(self.theme()?)),
            "app.flush" => self.flush(payload),
            "app.pickFolder" => self.pick_folder(payload),
            "app.log" => Self::log(payload),
            _ => Err(AppError::new(
                ErrorCode::NotFound,
                format!("unowned channel: {channel}"),
            )),
        }
    }
}
