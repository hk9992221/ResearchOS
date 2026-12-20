//! Desktop commands bound to the active workspace and platform window.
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
    "app.config.update",
    "app.diagnostics",
    "app.nativeSmoke",
    "app.preferences.set",
    "app.theme.set",
    "app.openMinerUTokens",
    "app.pickFile",
    "app.saveFile",
    "app.saveTextFile",
    "app.revealPath",
    "app.recentProjects",
    "app.update.token.status",
    "app.update.token.set",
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
    plugins: Option<Arc<crate::plugins::PluginHandler>>,
    registry: std::sync::OnceLock<std::sync::Weak<crate::dispatch::DomainRegistry>>,
    preferences_lock: std::sync::Mutex<()>,
}

impl AppHandlers {
    pub fn new(host: Arc<dyn ShellHost>, store: PreferencesStore, shell: Arc<ShellState>) -> Self {
        Self {
            host,
            store,
            shell,
            plugins: None,
            registry: Default::default(),
            preferences_lock: Default::default(),
        }
    }
    pub fn with_plugins(mut self, plugins: Arc<crate::plugins::PluginHandler>) -> Self {
        self.plugins = Some(plugins);
        self
    }

    fn configure(&self, key: &str, body: &Value) -> Result<Value, AppError> {
        let bad = || AppError::new(ErrorCode::InvalidArgument, "Invalid preference change");
        let model = key == "app.config.update";
        let allowed: &[&str] = if model {
            &["workspaceRoot", "zoteroDataDir", "language"]
        } else {
            &["locale", "theme", "weekStartsOn", "timezone"]
        };
        let changes = if key == "app.theme.set" {
            if body.as_object().map_or(0, |m| m.len()) != 1 {
                return Err(bad());
            }
            json!({"theme":body["mode"]})
        } else {
            if body.as_object().map_or(0, |m| m.len()) != 1 {
                return Err(bad());
            }
            body["patch"].clone()
        };
        let _guard = self
            .preferences_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut value = if model {
            json!(self.config()?)
        } else {
            json!(self.preferences()?)
        };
        for (k, v) in changes.as_object().ok_or_else(bad)? {
            if !allowed.contains(&k.as_str()) {
                return Err(bad());
            }
            if matches!(k.as_str(), "workspaceRoot" | "zoteroDataDir") && !v.is_null() {
                let path = std::path::Path::new(v.as_str().ok_or_else(bad)?);
                if !path.is_absolute() || path.to_string_lossy().contains('\0') {
                    return Err(bad());
                }
                if let Some(root) = std::env::var_os("RESEARCHOS_ISOLATED_ROOT") {
                    let root = std::fs::canonicalize(root).map_err(|_| bad())?;
                    let base = path.ancestors().find(|x| x.exists()).ok_or_else(bad)?;
                    if path
                        .components()
                        .any(|c| c == std::path::Component::ParentDir)
                        || !base.canonicalize().map_err(|_| bad())?.starts_with(root)
                    {
                        return Err(bad());
                    }
                }
            }
            if k == "timezone"
                && v.as_str()
                    .and_then(|s| s.parse::<chrono_tz::Tz>().ok())
                    .is_none()
            {
                return Err(bad());
            }
            value[k] = v.clone();
        }
        if model {
            let config: AppConfig = serde_json::from_value(value).map_err(|_| bad())?;
            super::preferences::validate_config(&config).map_err(|_| bad())?;
            return Ok(json!(self.store.set_config(config)?));
        }
        let next: AppPreferences = serde_json::from_value(value).map_err(|_| bad())?;
        super::preferences::validate_preferences(&next).map_err(|_| bad())?;
        let old = self.preferences()?;
        if next.theme != old.theme {
            self.host.set_theme(&next.theme)?
        }
        let saved = self.store.set_preferences(next).map_err(|e| {
            let _ = self.host.set_theme(&old.theme);
            e
        })?;
        if key == "app.theme.set" {
            self.theme()
        } else {
            Ok(json!(saved))
        }
    }
    fn files(&self, key: &str, v: &Value) -> Result<Value, AppError> {
        let bad = || AppError::new(ErrorCode::InvalidArgument, "Invalid file request");
        if key == "app.revealPath" {
            let path = std::path::Path::new(v["path"].as_str().ok_or_else(bad)?);
            if !path.is_absolute() {
                return Err(bad());
            }
            if !path.exists() {
                return Err(AppError::new(ErrorCode::NotFound, "Path not found"));
            }
            self.host.reveal(path)?;
            return Ok(Value::Null);
        }
        let req: super::host::FileRequest = serde_json::from_value(v.clone()).map_err(|_| bad())?;
        let save = key != "app.pickFile";
        if (save && v.get("multi").is_some())
            || ((key == "app.saveTextFile") != req.content.is_some())
            || req.filters.iter().any(|f| {
                f.name.trim().is_empty()
                    || f.extensions.is_empty()
                    || f.extensions
                        .iter()
                        .any(|e| e.is_empty() || e.contains(['/', '\\', '\0', ';']))
            })
        {
            return Err(bad());
        }
        let paths = self.host.select_file(&req, save)?;
        if !save {
            return Ok(json!({"canceled":paths.is_empty(),"paths":paths}));
        }
        let Some(path) = paths.first() else {
            return Ok(json!({"canceled":true}));
        };
        if let Some(content) = &req.content {
            use std::io::Write;
            let error = |e: std::io::Error| AppError::new(ErrorCode::Internal, e.to_string());
            let mut file =
                tempfile::NamedTempFile::new_in(path.parent().ok_or_else(bad)?).map_err(error)?;
            file.write_all(content.as_bytes()).map_err(error)?;
            file.as_file().sync_all().map_err(error)?;
            file.persist(path).map_err(|e| error(e.error))?;
        }
        Ok(json!({"canceled":false,"path":path}))
    }
    fn diagnostics(&self, ctx: &RequestContext) -> Value {
        let registry = self.registry.get().and_then(std::sync::Weak::upgrade);
        let at = now_iso8601();
        let mut entries = Vec::new();
        for (area, channel, args) in [
            ("workspace", "workspace.status", Value::Null),
            (
                "database",
                "diagnostics.integrity",
                json!({"includeFileScan":false}),
            ),
            ("search", "search.index.status", json!({})),
            ("ai", "ai.availability", json!({})),
            ("mcp", "mcp.status", Value::Null),
            ("plugins", "plugins.list", Value::Null),
        ] {
            let data = registry
                .as_ref()
                .and_then(|reg| reg.get(channel))
                .map(|handler| {
                    handler.handle(
                        ctx,
                        channel,
                        if args.is_null() {
                            crate::contracts::Payload::Absent
                        } else {
                            crate::contracts::Payload::Value(args)
                        },
                    )
                });
            let (status, message) = match data {
                Some(Ok(CommandOutcome::Data(ref v))) => match area {
                    "workspace" if v["open"] != true => ("degraded", "工作区未打开".to_string()),
                    "database" if v["global"]["integrity"].as_str().is_some_and(|s| s != "ok") => {
                        ("broken", "数据库完整性检查异常".into())
                    }
                    "search" if v["lastError"].is_string() => {
                        ("degraded", v["lastError"].to_string())
                    }
                    "ai" if v["chat"] != true => ("degraded", "聊天模型未配置".into()),
                    "mcp" if v["lastError"].is_string() => (
                        "degraded",
                        v["lastError"].as_str().unwrap_or_default().into(),
                    ),
                    "plugins" => (
                        "ok",
                        format!("{} 个已安装插件", v.as_array().map_or(0, Vec::len)),
                    ),
                    _ => ("ok", format!("{channel} 检查通过")),
                },
                Some(Err(e)) => (
                    if e.code() == ErrorCode::NotWorkspace {
                        "degraded"
                    } else {
                        "broken"
                    },
                    e.message().to_string(),
                ),
                _ => ("degraded", format!("无法读取 {channel}")),
            };
            entries
                .push(json!({"id":channel,"area":area,"status":status,"at":at,"message":message}));
        }
        json!({"generatedAt":at,"entries":entries})
    }
    // Legacy response keys identify the equivalent native storage checks.
    fn smoke() -> Result<Value, AppError> {
        let start = std::time::Instant::now();
        let db_error = |e: rusqlite::Error| AppError::new(ErrorCode::Internal, e.to_string());
        let db = rusqlite::Connection::open_in_memory().map_err(db_error)?;
        db.execute_batch("CREATE VIRTUAL TABLE docs USING fts5(body); INSERT INTO docs VALUES ('native sqlite stack works');
            CREATE TABLE smoke_items(name TEXT PRIMARY KEY,x REAL,y REAL,z REAL);
            INSERT INTO smoke_items VALUES('alpha',1,0,0),('beta',0,1,0);").map_err(db_error)?;
        let text: String = db
            .query_row(
                "SELECT body FROM docs WHERE docs MATCH 'native AND sqlite'",
                [],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        let rows: i64 = db
            .query_row("SELECT count(*) FROM smoke_items", [], |r| r.get(0))
            .map_err(db_error)?;
        let (nearest, distance): (i64, f64) = db
            .query_row(
                "SELECT rowid,(x-?1)*(x-?1)+y*y+z*z d FROM smoke_items ORDER BY d LIMIT 1",
                [1.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(db_error)?;
        let ok =
            text == "native sqlite stack works" && nearest == 1 && distance < 1e-12 && rows == 2;
        Ok(
            json!({"ok":ok,"databasePath":":memory:","fts5Match":text,"vecVersion":format!("sqlite-l2/{}",rusqlite::version()),"vecNearestRowId":nearest,"vecDistance":distance.sqrt(),"drizzleRows":rows,"durationMs":start.elapsed().as_secs_f64()*1000.0}),
        )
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

    #[cfg(windows)]
    fn install_update(&self, setup: &std::path::Path) -> Value {
        // Use the acknowledged save barrier that releases a workspace without
        // closing the window. A normal close would exit before Setup could run.
        let save = || -> Result<(), AppError> {
            let ticket = super::window::begin_flush(
                &self.shell,
                self.host.as_ref(),
                FlushReason::SwitchWorkspace,
            )?;
            super::window::await_flush(&self.shell, &ticket)?;
            if let Some(plugins) = &self.plugins {
                plugins.shutdown()?;
            }
            Ok(())
        };
        if self.shell.pending().is_some() || save().is_err() {
            return json!({"status":"unsaved"});
        }
        if self.host.install_update(setup).is_err() {
            if let Some(plugins) = &self.plugins {
                plugins.workspace_changed();
            }
            return json!({"status":"launchFailed"});
        }
        json!({"status":"installing"})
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
            if let Err(error) = self
                .plugins
                .as_ref()
                .map(|p| p.shutdown())
                .transpose()
                .and_then(|_| self.host.close_main_window())
            {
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
    fn attach_registry(&self, reg: std::sync::Weak<crate::dispatch::DomainRegistry>) {
        let _ = self.registry.set(reg);
    }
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
            "app.diagnostics" => Ok(CommandOutcome::Data(self.diagnostics(_ctx))),
            "app.nativeSmoke" => Ok(CommandOutcome::Data(Self::smoke()?)),
            "app.recentProjects" => Ok(CommandOutcome::Data(self.store.recent()?)),
            "app.config.update" | "app.preferences.set" | "app.theme.set" => Ok(
                CommandOutcome::Data(
                    self.configure(channel, payload.as_value().unwrap_or(&Value::Null))?,
                ),
            ),
            "app.pickFile" | "app.saveFile" | "app.saveTextFile" | "app.revealPath" => {
                let result = self.files(channel, payload.as_value().unwrap_or(&Value::Null))?;
                Ok(if channel == "app.revealPath" {
                    CommandOutcome::Empty
                } else {
                    CommandOutcome::Data(result)
                })
            }
            "app.info" => Ok(CommandOutcome::data(self.info()?)),
            "app.update.token.status" => Ok(CommandOutcome::data(super::updates::token_status()?)),
            "app.update.token.set" => Ok(CommandOutcome::data(super::updates::set_token(payload)?)),
            "app.update.check" => Ok(CommandOutcome::data(super::updates::check())),
            "app.update.download" => Ok(CommandOutcome::data(super::updates::download(
                self.host.as_ref(),
                payload,
                #[cfg(windows)]
                |setup| self.install_update(setup),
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
            "app.openMinerUTokens" => {
                self.host.open_mineru_tokens()?;
                Ok(CommandOutcome::Empty)
            }
            "app.pickFolder" => self.pick_folder(payload),
            "app.log" => Self::log(payload),
            _ => Err(AppError::new(
                ErrorCode::NotFound,
                format!("unowned channel: {channel}"),
            )),
        }
    }
}
