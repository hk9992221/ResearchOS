//! ResearchOS native shell. This file is wiring only: contracts live in
//! `contracts/`, routing in `dispatch/`, and domain modules are registered by
//! their owners through [`compose_handlers`].

pub mod asset_protocol;
pub mod contracts;
pub mod dispatch;
pub mod knowledge;
pub mod library;
pub mod plugins;
pub mod services;
pub mod shell;
pub mod storage;
pub mod workflows;

use std::sync::Arc;

use tauri::Manager;

use contracts::{AppError, DispatchRequest, ErrorCode, EventPort, Payload};
use dispatch::{Dispatcher, DomainHandler, IpcResult, RegistryError};
use knowledge::KnowledgeHandler;
use library::{LibraryHandlers, LibraryServices};
use plugins::PluginHandler;
use services::{ServicesDeps, ServicesHandlers};
use shell::host::{ShellHost, TauriShellHost};
use shell::preferences::PreferencesStore;
use shell::profile::WorkspaceProfile;
use shell::window::ShellState;
use storage::{SessionOptions, StorageHandlers, WorkspaceSession};

/// JS-facing name of the single Tauri command (28 §2.1). It must equal the
/// Rust function name below, because Tauri v2 derives the invoke name from the
/// function identifier; `native/tests/a0_dispatch.rs` guards the pair. Renaming
/// either side requires updating A2's bridge and `interfaces.md` §1.
pub const DISPATCH_COMMAND: &str = "dispatch";

/// Process-wide state managed by Tauri. Built once during `setup`; a registry
/// error (duplicate or unknown channel) aborts startup instead of degrading.
pub struct AppState {
    dispatcher: Arc<Dispatcher>,
    /// Kept for the `ros-asset:` protocol handler: file reads are workspace
    /// scoped and must see the same generation the dispatcher uses.
    session: Arc<WorkspaceSession>,
}

impl AppState {
    pub fn new(
        events: Arc<dyn EventPort>,
        deps: ShellDeps,
        session: Arc<WorkspaceSession>,
    ) -> Result<Self, RegistryError> {
        let session_for_assets = Arc::clone(&session);
        let dispatcher = Dispatcher::build(
            Arc::clone(&events),
            compose_handlers(deps, Arc::clone(&session), events),
        )?
        // Domain modules reach the workspace through the port, never by
        // re-opening the session themselves.
        .with_workspace_port(session);
        Ok(Self {
            dispatcher: Arc::new(dispatcher),
            session: session_for_assets,
        })
    }

    pub fn dispatcher(&self) -> &Arc<Dispatcher> {
        &self.dispatcher
    }

    pub fn session(&self) -> &Arc<WorkspaceSession> {
        &self.session
    }
}

/// Everything the shell module needs from the platform. Built once in `setup`;
/// A2's handlers receive these by constructor, so no handler touches
/// `tauri::AppHandle` directly.
pub struct ShellDeps {
    pub host: Arc<dyn ShellHost>,
    pub store: PreferencesStore,
    pub shell: Arc<ShellState>,
    pub profile: WorkspaceProfile,
}

/// Composition root for domain handlers: one line per owning module. A channel
/// listed here without a real handler would be a fake success, so modules only
/// appear once their commands answer from real state.
pub fn compose_handlers(
    deps: ShellDeps,
    session: Arc<WorkspaceSession>,
    events: Arc<dyn EventPort>,
) -> Vec<Arc<dyn DomainHandler>> {
    // A1 must not drop the old workspace's handles on a guess: this port starts
    // `app.flush` and blocks until the renderer confirms that exact request.
    let flush = Arc::new(shell::window::ShellFlush::new(
        Arc::clone(&deps.shell),
        Arc::clone(&deps.host),
    ));
    let plugins = Arc::new(PluginHandler::new(session.clone(), events.clone()));
    plugins.set_shell(deps.host.clone());
    let storage =
        StorageHandlers::new(Arc::clone(&session)).with_flush(plugins.clone().wrap_flush(flush));
    let storage: Arc<dyn DomainHandler> = Arc::new(deps.profile.bind(storage));
    // A6 owns the job tracker and the backup runner; its job port is what A4
    // uses to start an index rebuild, so it is created before the handlers.
    let services = Arc::new(ServicesHandlers::new(
        ServicesDeps::new(Arc::clone(&session), Arc::clone(&events)).with_flush(Arc::new(
            services::ShellBackupFlush::new(Arc::clone(&deps.shell), Arc::clone(&deps.host)),
        )),
    ));
    if let Some(dashboard) = deps.host.dashboard() {
        services.set_dashboard(dashboard)
    }
    let jobs = Some(services.job_port());
    // A6's tracker is the only id authority: A4 reports progress and completion
    // through it instead of inventing ids and emitting its own job events.
    let job_progress = Some(services.job_progress());
    let workflows: Arc<dyn DomainHandler> = Arc::new(
        workflows::WorkflowHandler::new(Arc::clone(&session)).with_services(
            Arc::clone(&events),
            jobs.clone(),
            job_progress.clone(),
        ),
    );
    let knowledge_jobs = services.job_tracker();
    let services: Arc<dyn DomainHandler> = services;
    let library = LibraryHandlers::new(
        Arc::new(library::jobs::JobRegistry::new()),
        session.clone(),
        LibraryServices {
            events: events.clone(),
            jobs,
            job_progress,
        },
    )
    .with_shell(deps.host.clone(), deps.store.clone());
    #[cfg(feature = "qa-fixtures")]
    let library = if let Some(port) = shell::fixtures::port() {
        library.with_zotero_port(0).with_discovery_port(port)
    } else {
        library
    };
    vec![
        Arc::new(
            shell::app_handlers::AppHandlers::new(
                Arc::clone(&deps.host),
                deps.store.clone(),
                Arc::clone(&deps.shell),
            )
            .with_plugins(plugins.clone()),
        ),
        storage,
        workflows.clone(),
        // A3 publishes `entity.changed` after a committed write, so it owns the
        // same event port the dispatcher hands to everyone else.
        Arc::new(
            KnowledgeHandler::new(Arc::clone(&session), Arc::clone(&events))
                .with_workflows(workflows)
                .with_jobs(knowledge_jobs),
        ),
        plugins,
        Arc::new(library),
        services,
    ]
}

/// Forwards runtime events to the webview. Emission is best-effort by design:
/// a closed window must not fail the command that produced the event.
struct TauriEventPort {
    app: tauri::AppHandle,
}

impl EventPort for TauriEventPort {
    fn emit(&self, event: &contracts::AppEvent) {
        use tauri::Emitter;
        // Tauri event names map 1:1 to the webview channel, so the prefix from
        // shared `appEventChannel` has to be part of the emitted name. Emitting
        // the bare event type would land on `app.flush` and the renderer, which
        // listens on `researchos:event:app/flush`, would never see it.
        let channel = event.channel();
        if let Err(error) = self.app.emit(&channel, event.to_json()) {
            eprintln!("researchos-native: failed to emit {channel}: {error}");
        }
    }
}

/// The single Tauri command. The bridge sends `{channel, payload}`; the window
/// identity comes from Tauri, never from the payload. Work runs off the UI
/// thread because SQLite, scans and file I/O are all blocking.
///
/// The name is the wire contract: `invoke("dispatch", { channel, payload? })`.
#[tauri::command]
async fn dispatch(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    channel: String,
    payload: Option<serde_json::Value>,
) -> Result<IpcResult, String> {
    let dispatcher = Arc::clone(state.dispatcher());
    let request = DispatchRequest::new(channel, Payload::from_optional(payload));
    let label = window.label().to_owned();

    // Failures stay inside the `{ok:false,error}` envelope; the `Err` side is
    // reserved for a panic in the blocking pool, which Tauri reports as a
    // rejected invoke.
    let result =
        match tauri::async_runtime::spawn_blocking(move || dispatcher.dispatch(&label, request))
            .await
        {
            Ok(result) => result,
            Err(error) => IpcResult::fail(AppError::new(
                ErrorCode::Internal,
                format!("dispatch task failed: {error}"),
            )),
        };
    Ok(result)
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    shell::updates::clean_installers();
    let store = PreferencesStore::new(PreferencesStore::default_path()?);
    let profile = WorkspaceProfile::from_env(store.clone())?;
    let session = Arc::new(WorkspaceSession::new(SessionOptions::default()));
    if let Err(error) = profile.restore(&session) {
        eprintln!(
            "researchos-native: workspace restore failed ({})",
            error.code().as_str()
        );
    }
    let mut builder = tauri::Builder::default();
    if let Some(path) = std::env::var_os("RESEARCHOS_TAURI_DRAFT_IMPORT") {
        let script = profile.handoff_script(&session, std::path::Path::new(&path))?;
        builder = builder.append_invoke_initialization_script(script);
    }
    #[cfg(all(debug_assertions, feature = "qa-fixtures"))]
    if shell::fixtures::pipe_enabled() {
        builder = builder.append_invoke_initialization_script(shell::fixtures::BRIDGE.to_string());
    }
    asset_protocol::register(builder)
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            let events: Arc<dyn EventPort> = Arc::new(TauriEventPort {
                app: app.handle().clone(),
            });
            let host: Arc<dyn ShellHost> = Arc::new(TauriShellHost::new(app.handle().clone()));
            if let Ok(prefs) = store.get_preferences() {
                if prefs.theme != "system" {
                    host.set_theme(&prefs.theme)?;
                }
            }
            let shell = Arc::new(ShellState::new());
            // Managed as `Arc<ShellState>`: the close hook and `app.flush`
            // retrieve this exact type; a bare `ShellState` would not resolve.
            app.manage(Arc::clone(&shell));
            let state = AppState::new(
                events,
                ShellDeps {
                    host,
                    store,
                    shell,
                    profile,
                },
                session,
            )?;
            let coverage = state.dispatcher().coverage();
            eprintln!(
                "researchos-native: {} of {} channels registered, {} explicitly unavailable",
                coverage.registered,
                coverage.known,
                coverage.missing_count()
            );
            app.manage(state);
            #[cfg(all(debug_assertions, feature = "qa-fixtures"))]
            if shell::fixtures::pipe_enabled() {
                shell::fixtures::pipe(app.handle().clone())
            }
            Ok(())
        })
        // A close without a confirmed `app.flush` is prevented, not guessed:
        // the renderer's drafts are only safe once it acknowledged.
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                shell::window::handle_close_requested(window, api);
            }
        })
        .invoke_handler(tauri::generate_handler![dispatch])
        .run(tauri::generate_context!())?;
    Ok(())
}
