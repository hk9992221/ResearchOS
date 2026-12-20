//! The plugin script host: one isolated process per running plugin.
//!
//! P1 uses a Node helper (`native/plugin-host/host.mjs`) as a **temporary
//! compatibility layer** (28 §1). It is spawned on demand, never at startup,
//! and it is terminated when the plugin is disabled or the app exits. The
//! costs this choice imposes — distribution (a Node runtime on the user's
//! machine), startup, residency and exit — are measured by
//! [`PluginHost::report`] and recorded in the run report; nothing here assumes
//! that a developer's Node installation is present on a user's machine.
//!
//! The process is a capability boundary, not an OS sandbox: plugin scripts see
//! only `{ console, researchos }` inside a `vm` context, and every host call
//! they make is answered by the Rust RPC router with a live permission check.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::contracts::{AppError, AppEvent, ErrorCode, EventPort, WorkspaceId};

pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// `PLUGIN_MEMORY_MB`: passed as `--max-old-space-size` at spawn time.
pub const PLUGIN_MEMORY_MB: u32 = 128;
pub const MAX_LOG_LINES: usize = 500;

/// The seam the host uses to answer a plugin's RPC calls. Implemented by
/// [`super::rpc::RpcRouter`]; kept as a trait so the host has no knowledge of
/// permissions, storage or ports.
pub trait ScriptRpc: Send + Sync {
    fn call(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, AppError>;
}

/// Where an unexpected plugin death is reported (disable + event + last_error).
/// Receives the workspace the plugin was started in, the plugin id and why it died.
pub type CrashSink = Arc<dyn Fn(&WorkspaceId, &str, &str) + Send + Sync>;

#[derive(Clone, Debug)]
pub struct HostConfig {
    pub node: PathBuf,
    pub script: PathBuf,
    pub startup_timeout: Duration,
    pub shutdown_timeout: Duration,
    // Portable copies survive every clone and are deleted when the last host drops.
    embedded_host: Option<Arc<tempfile::TempPath>>,
}

impl HostConfig {
    /// Detects the Node runtime and the host script. A missing runtime is an
    /// honest `EXTERNAL_UNAVAILABLE`, never a silent fallback.
    pub fn detect() -> Result<Self, AppError> {
        let node = detect_node()?;
        let (script, embedded_host) = match detect_script() {
            Ok(path) => (path, None),
            Err(_) => {
                let script = materialize_host().map_err(|error| {
                    AppError::new(
                        ErrorCode::ExternalUnavailable,
                        format!("cannot prepare the bundled plugin host: {error}"),
                    )
                    .detail("dependency", "plugin-host")
                })?;
                (script.to_path_buf(), Some(Arc::new(script)))
            }
        };
        Ok(Self {
            node,
            script,
            embedded_host,
            startup_timeout: STARTUP_TIMEOUT,
            shutdown_timeout: SHUTDOWN_TIMEOUT,
        })
    }

    pub fn with_node(mut self, node: impl Into<PathBuf>) -> Self {
        self.node = node.into();
        self
    }

    pub fn with_script(mut self, script: impl Into<PathBuf>) -> Self {
        let path = script.into();
        if self.script != path {
            self.embedded_host = None;
            self.script = path;
        }
        self
    }

    pub fn with_timeouts(mut self, startup: Duration, shutdown: Duration) -> Self {
        self.startup_timeout = startup;
        self.shutdown_timeout = shutdown;
        self
    }
}

/// Startup command, for the report and for tests that replay it.
pub fn start_command(config: &HostConfig) -> Vec<String> {
    vec![
        config.node.display().to_string(),
        format!("--max-old-space-size={PLUGIN_MEMORY_MB}"),
        config.script.display().to_string(),
    ]
}

fn node_available(candidate: &Path) -> bool {
    Command::new(candidate)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Resolves and probes the runtime once per process: the probe runs
/// `node --version`, so a broken shim is not mistaken for a runtime.
fn probe_node() -> Result<PathBuf, String> {
    if let Ok(value) = std::env::var("RESEARCHOS_NODE") {
        if !value.trim().is_empty() {
            let candidate = PathBuf::from(value);
            if node_available(&candidate) {
                return Ok(candidate);
            }
            return Err(format!(
                "RESEARCHOS_NODE={} is not a working Node runtime",
                candidate.display()
            ));
        }
    }
    let candidate = PathBuf::from("node");
    if node_available(&candidate) {
        return Ok(candidate);
    }
    Err("no Node runtime found on PATH".to_owned())
}

/// `RESEARCHOS_NODE` overrides the lookup. Otherwise `node` is resolved through
/// `PATH`; the probe runs `--version` so a broken shim is not mistaken for a
/// runtime.
pub fn detect_node() -> Result<PathBuf, AppError> {
    // Resolved once per process: the probe spawns `node --version`.
    static NODE: LazyLock<Result<PathBuf, String>> = LazyLock::new(probe_node);
    NODE.clone().map_err(|reason| {
        AppError::new(
            ErrorCode::ExternalUnavailable,
            format!("plugin scripts need a Node runtime: {reason}"),
        )
        .detail("dependency", "node")
        .detail("reason", reason)
        .detail("override", "RESEARCHOS_NODE")
    })
}

/// Single-file distributions may not have a sibling resources tree. Write only
/// when a plugin actually needs the helper. Keep a private, unique .mjs file.
fn materialize_host() -> std::io::Result<tempfile::TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix("researchos-plugin-host-")
        .suffix(".mjs")
        .tempfile()?;
    file.write_all(include_bytes!("../../../plugin-host/host.mjs"))?;
    file.flush()?;
    Ok(file.into_temp_path())
}

/// Prefer an explicit override or an installed resource next to the executable.
pub fn detect_script() -> Result<PathBuf, AppError> {
    let mut tried: Vec<String> = Vec::new();
    if let Ok(value) = std::env::var("RESEARCHOS_PLUGIN_HOST") {
        if !value.trim().is_empty() {
            let candidate = PathBuf::from(value);
            if candidate.is_file() {
                return Ok(candidate);
            }
            tried.push(candidate.display().to_string());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for candidate in [
                dir.join("plugin-host").join("host.mjs"),
                dir.join("resources").join("plugin-host").join("host.mjs"),
                dir.join("..")
                    .join("Resources")
                    .join("plugin-host")
                    .join("host.mjs"),
            ] {
                if candidate.is_file() {
                    return Ok(candidate);
                }
                tried.push(candidate.display().to_string());
            }
        }
    }
    Err(AppError::new(
        ErrorCode::ExternalUnavailable,
        "the plugin host script (plugin-host/host.mjs) was not found",
    )
    .detail("dependency", "plugin-host")
    .detail(
        "tried",
        Value::Array(tried.into_iter().map(Value::String).collect()),
    ))
}

#[derive(Default)]
struct RunState {
    ready: bool,
    error: Option<String>,
    stopping: bool,
    exited: bool,
}

struct ChildHandle {
    plugin_id: String,
    workspace: WorkspaceId,
    pid: u32,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Child>,
    state: Mutex<RunState>,
    woken: Condvar,
    logs: Mutex<VecDeque<String>>,
    started: Instant,
    startup_ms: AtomicU64,
}

impl ChildHandle {
    fn log(&self, level: &str, message: &str) {
        let line = format!("[{level}] {message}");
        if let Ok(mut logs) = self.logs.lock() {
            logs.push_back(line);
            while logs.len() > MAX_LOG_LINES {
                logs.pop_front();
            }
        }
    }

    fn write_frame(&self, frame: &Value) -> Result<(), AppError> {
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin host stdin is poisoned"))?;
        let Some(stdin) = guard.as_mut() else {
            return Err(AppError::new(
                ErrorCode::Internal,
                "plugin host stdin is closed",
            ));
        };
        let mut line = serde_json::to_vec(frame).map_err(|error| {
            AppError::new(ErrorCode::Internal, format!("cannot encode frame: {error}"))
        })?;
        line.push(b'\n');
        stdin
            .write_all(&line)
            .and_then(|_| stdin.flush())
            .map_err(|error| {
                AppError::new(
                    ErrorCode::Internal,
                    format!("plugin host write failed: {error}"),
                )
                .detail("pluginId", self.plugin_id.clone())
            })
    }

    fn is_alive(&self) -> bool {
        self.state
            .lock()
            .map(|state| !state.stopping && !state.exited && state.error.is_none())
            .unwrap_or(false)
    }
}

/// One observed run: PID, startup cost and — after exit — the exit record.
#[derive(Clone, Debug)]
pub struct HostReport {
    pub plugin_id: String,
    pub pid: u32,
    pub ready: bool,
    /// Spawn → `ready` frame, in milliseconds.
    pub startup_ms: u64,
    /// Resident bytes measured from the OS; `None` where unsupported.
    pub rss_bytes: Option<u64>,
    pub logs: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ExitRecord {
    pub code: Option<i32>,
    pub reason: String,
    /// Shutdown request → process exit, in milliseconds.
    pub exit_ms: u64,
}

pub struct PluginHost {
    config: HostConfig,
    rpc: Arc<dyn ScriptRpc>,
    events: Arc<dyn EventPort>,
    on_crash: CrashSink,
    running: Mutex<BTreeMap<String, Arc<ChildHandle>>>,
    exits: Mutex<BTreeMap<String, ExitRecord>>,
}

impl PluginHost {
    pub fn new(
        config: HostConfig,
        rpc: Arc<dyn ScriptRpc>,
        events: Arc<dyn EventPort>,
        on_crash: CrashSink,
    ) -> Self {
        Self {
            config,
            rpc,
            events,
            on_crash,
            running: Mutex::new(BTreeMap::new()),
            exits: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    /// Starts one plugin script and waits, bounded by `startup_timeout`, for its
    /// `ready` frame. Any failure kills the child and leaves nothing running.
    pub fn start(
        &self,
        workspace: &WorkspaceId,
        plugin_id: &str,
        main_path: &Path,
        version: &str,
    ) -> Result<HostReport, AppError> {
        self.stop(plugin_id, "restart")?;
        let mut command = Command::new(&self.config.node);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW for this piped helper.
        }
        let mut child = command
            .arg(format!("--max-old-space-size={PLUGIN_MEMORY_MB}"))
            .arg(&self.config.script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                AppError::new(
                    ErrorCode::ExternalUnavailable,
                    format!("cannot start the plugin host: {error}"),
                )
                .detail("dependency", "node")
                .detail("command", start_command(&self.config).join(" "))
            })?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let handle = Arc::new(ChildHandle {
            plugin_id: plugin_id.to_owned(),
            workspace: workspace.clone(),
            pid,
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            state: Mutex::new(RunState::default()),
            woken: Condvar::new(),
            logs: Mutex::new(VecDeque::new()),
            started: Instant::now(),
            startup_ms: AtomicU64::new(0),
        });
        self.running
            .lock()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin host registry is poisoned"))?
            .insert(plugin_id.to_owned(), Arc::clone(&handle));

        if let Some(stderr) = stderr {
            let handle = Arc::clone(&handle);
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    handle.log("stderr", &line);
                }
            });
        }
        if let Some(stdout) = stdout {
            let handle = Arc::clone(&handle);
            let rpc = Arc::clone(&self.rpc);
            let events = Arc::clone(&self.events);
            let on_crash = Arc::clone(&self.on_crash);
            let plugin_id = plugin_id.to_owned();
            std::thread::spawn(move || pump(handle, stdout, rpc, events, on_crash, plugin_id));
        }

        let init = serde_json::json!({
            "op": "init",
            "pluginId": plugin_id,
            "mainPath": main_path.display().to_string(),
            "version": version,
            "apiVersion": 1,
        });
        if let Err(error) = handle.write_frame(&init) {
            self.stop(plugin_id, "start-failed")?;
            return Err(error);
        }

        let deadline = Instant::now() + self.config.startup_timeout;
        let mut state = handle
            .state
            .lock()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin host state is poisoned"))?;
        loop {
            if state.ready {
                drop(state);
                let startup_ms = handle.started.elapsed().as_millis() as u64;
                handle.startup_ms.store(startup_ms, Ordering::Relaxed);
                return Ok(self.snapshot(plugin_id, startup_ms));
            }
            if let Some(reason) = state.error.clone() {
                drop(state);
                self.stop(plugin_id, "start-failed")?;
                return Err(AppError::new(
                    ErrorCode::Internal,
                    format!("plugin {plugin_id} failed to start: {reason}"),
                )
                .detail("pluginId", plugin_id.to_owned()));
            }
            let now = Instant::now();
            if now >= deadline {
                drop(state);
                self.stop(plugin_id, "start-timeout")?;
                return Err(AppError::new(
                    ErrorCode::Internal,
                    format!(
                        "plugin {plugin_id} did not start within {} ms",
                        self.config.startup_timeout.as_millis()
                    ),
                )
                .detail("pluginId", plugin_id.to_owned())
                .detail("timeout", true)
                .detail("timeoutMs", self.config.startup_timeout.as_millis() as u64));
            }
            let (next, _) = handle
                .woken
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .map_err(|_| AppError::new(ErrorCode::Internal, "plugin host state is poisoned"))?;
            state = next;
        }
    }

    /// Shuts one plugin down: `shutdown` frame, then a bounded wait, then a
    /// kill. The exit code and cost are recorded either way.
    pub fn stop(&self, plugin_id: &str, reason: &str) -> Result<Option<ExitRecord>, AppError> {
        let handle = {
            let mut running = self.running.lock().map_err(|_| {
                AppError::new(ErrorCode::Internal, "plugin host registry is poisoned")
            })?;
            running.remove(plugin_id)
        };
        let Some(handle) = handle else {
            return Ok(None);
        };
        {
            let mut state = handle
                .state
                .lock()
                .map_err(|_| AppError::new(ErrorCode::Internal, "plugin host state is poisoned"))?;
            state.stopping = true;
            handle.woken.notify_all();
        }
        let began = Instant::now();
        let frame = serde_json::json!({ "op": "shutdown" });
        let _ = handle.write_frame(&frame);
        // Dropping stdin is the second half of the orphan guard: the host exits
        // on EOF even if the frame never arrives.
        if let Ok(mut guard) = handle.stdin.lock() {
            guard.take();
        }
        let mut exit_code: Option<i32> = None;
        let deadline = Instant::now() + self.config.shutdown_timeout;
        loop {
            let finished = match handle.child.lock() {
                Ok(mut child) => match child.try_wait() {
                    Ok(Some(status)) => {
                        exit_code = status.code();
                        true
                    }
                    Ok(None) => false,
                    Err(_) => true,
                },
                Err(_) => true,
            };
            if finished || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if exit_code.is_none() {
            if let Ok(mut child) = handle.child.lock() {
                let _ = child.kill();
                exit_code = child.wait().ok().and_then(|status| status.code());
            }
        }
        let exit_ms = began.elapsed().as_millis() as u64;
        handle.log("info", &format!("stopping: {reason}"));
        let record = ExitRecord {
            code: exit_code,
            reason: reason.to_owned(),
            exit_ms,
        };
        if let Ok(mut exits) = self.exits.lock() {
            exits.insert(plugin_id.to_owned(), record.clone());
        }
        Ok(Some(record))
    }

    pub fn is_running(&self, plugin_id: &str) -> bool {
        self.running
            .lock()
            .ok()
            .and_then(|running| running.get(plugin_id).cloned())
            .map(|handle| handle.is_alive())
            .unwrap_or(false)
    }

    pub fn running_ids(&self) -> Vec<String> {
        self.running
            .lock()
            .map(|running| {
                running
                    .iter()
                    .filter(|(_, handle)| handle.is_alive())
                    .map(|(id, _)| id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Pushes one host event to the plugin's `main.js` listeners.
    pub fn emit_event(&self, plugin_id: &str, event: &Value) -> bool {
        let handle = self
            .running
            .lock()
            .ok()
            .and_then(|running| running.get(plugin_id).cloned());
        let Some(handle) = handle else {
            return false;
        };
        handle
            .write_frame(&serde_json::json!({ "op": "event", "event": event }))
            .is_ok()
    }

    pub fn logs(&self, plugin_id: &str) -> Vec<String> {
        self.running
            .lock()
            .ok()
            .and_then(|running| running.get(plugin_id).cloned())
            .and_then(|handle| {
                handle
                    .logs
                    .lock()
                    .ok()
                    .map(|logs| logs.iter().cloned().collect())
            })
            .unwrap_or_default()
    }

    pub fn exit_record(&self, plugin_id: &str) -> Option<ExitRecord> {
        self.exits.lock().ok()?.get(plugin_id).cloned()
    }

    /// PID of the running script process, for orphan checks.
    pub fn pid(&self, plugin_id: &str) -> Option<u32> {
        self.running
            .lock()
            .ok()?
            .get(plugin_id)
            .map(|handle| handle.pid)
    }

    /// Spawn → `ready` cost measured when this process started, if it is (or
    /// was) running.
    pub fn startup_ms(&self, plugin_id: &str) -> Option<u64> {
        let running = self.running.lock().ok()?;
        let handle = running.get(plugin_id)?;
        let value = handle.startup_ms.load(Ordering::Relaxed);
        (value > 0).then_some(value)
    }

    pub fn report(&self, plugin_id: &str, startup_ms: u64) -> HostReport {
        let mut report = self.snapshot(plugin_id, startup_ms);
        report.rss_bytes = resident_bytes(report.pid);
        report
    }
    fn snapshot(&self, plugin_id: &str, startup_ms: u64) -> HostReport {
        let (pid, ready, logs) = self
            .running
            .lock()
            .ok()
            .and_then(|running| running.get(plugin_id).cloned())
            .map(|handle| {
                (
                    handle.pid,
                    handle.is_alive(),
                    handle
                        .logs
                        .lock()
                        .map(|logs| logs.iter().cloned().collect())
                        .unwrap_or_default(),
                )
            })
            .unwrap_or((0, false, Vec::new()));
        HostReport {
            plugin_id: plugin_id.to_owned(),
            pid,
            ready,
            startup_ms,
            rss_bytes: None,
            logs,
        }
    }

    /// Stops every plugin; called on app shutdown and in tests.
    pub fn shutdown(&self) -> Vec<(String, Option<ExitRecord>)> {
        let ids = self.running_ids();
        let mut out = Vec::new();
        for id in ids {
            let record = self.stop(&id, "shutdown").ok().flatten();
            out.push((id, record));
        }
        out
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn pump(
    handle: Arc<ChildHandle>,
    stdout: std::process::ChildStdout,
    rpc: Arc<dyn ScriptRpc>,
    events: Arc<dyn EventPort>,
    on_crash: CrashSink,
    plugin_id: String,
) {
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let frame: Value = match serde_json::from_str(&line) {
            Ok(frame) => frame,
            Err(error) => {
                handle.log("warn", &format!("invalid host frame: {error}"));
                continue;
            }
        };
        match frame.get("type").and_then(Value::as_str) {
            Some("ready") => {
                if let Ok(mut state) = handle.state.lock() {
                    state.ready = true;
                }
                handle.woken.notify_all();
            }
            Some("log") => {
                let level = frame.get("level").and_then(Value::as_str).unwrap_or("log");
                let message = frame
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                handle.log(level, message);
            }
            Some("error") => {
                let reason = frame
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("plugin host failed")
                    .to_owned();
                handle.log("error", &reason);
                if let Ok(mut state) = handle.state.lock() {
                    if !state.ready {
                        state.error = Some(reason.clone());
                    }
                }
                handle.woken.notify_all();
            }
            Some("resize") => {
                handle.log("resize", &line);
            }
            Some("request") => {
                // Never answer inline: a `ui.prompt` can wait minutes for the
                // user, and the pump must keep reading frames (including the
                // crash/EOF signal) and serving parallel calls in the meantime.
                let handle = Arc::clone(&handle);
                let rpc = Arc::clone(&rpc);
                let events = Arc::clone(&events);
                std::thread::spawn(move || {
                    answer_request(&handle, &frame, rpc.as_ref(), events.as_ref())
                });
            }
            _ => {}
        }
    }
    // Closing the pipe may precede actual process exit. Reap the exact child
    // before broadcasting a crash so a restart cannot overlap its predecessor.
    let exiting = handle
        .state
        .lock()
        .map(|state| state.stopping)
        .unwrap_or(false);
    if !exiting {
        if let Ok(mut child) = handle.child.lock() {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                // A child with a closed IPC channel cannot serve further calls.
                // This handle belongs only to this supervisor and generation.
                let _ = child.kill();
                if let Err(error) = child.wait() {
                    handle.log("error", &format!("plugin process wait failed: {error}"));
                }
            }
        }
    }
    if let Ok(mut state) = handle.state.lock() {
        if !state.ready && state.error.is_none() && !exiting {
            state.error = Some("plugin host closed before it reported ready".to_owned());
        }
        state.exited = !exiting;
    }
    handle.woken.notify_all();
    if !exiting && handle.state.lock().is_ok_and(|s| s.ready && !s.stopping) {
        on_crash(
            &handle.workspace,
            &plugin_id,
            "plugin host exited unexpectedly",
        );
    }
}

fn answer_request(
    handle: &Arc<ChildHandle>,
    frame: &Value,
    rpc: &dyn ScriptRpc,
    events: &dyn EventPort,
) {
    let request_id = frame
        .get("requestId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let method = frame
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let params = frame
        .get("params")
        .cloned()
        .unwrap_or(Value::Object(Map::new()));
    if request_id.is_empty() {
        handle.log("warn", "plugin RPC frame without a requestId");
        return;
    }
    // Defer startup requests until evaluation succeeds. If a script hangs
    // or throws, it never receives write authority for this process.
    {
        let Ok(state) = handle.state.lock() else {
            return;
        };
        let Ok(state) = handle.woken.wait_while(state, |s| {
            !s.ready && !s.stopping && !s.exited && s.error.is_none()
        }) else {
            return;
        };
        if !state.ready || state.stopping || state.exited || state.error.is_some() {
            return;
        }
    }
    let response = match rpc.call(&handle.workspace, &handle.plugin_id, &method, params) {
        Ok(result) => serde_json::json!({
            "op": "response",
            "type": "response",
            "requestId": request_id,
            "ok": true,
            "result": result,
        }),
        Err(error) => {
            let mut shape = Map::new();
            shape.insert(
                "code".into(),
                Value::String(error.code().as_str().to_owned()),
            );
            shape.insert("message".into(), Value::String(error.message().to_owned()));
            if let Some(details) = error.details() {
                shape.insert("details".into(), Value::Object(details.clone()));
            }
            if let Some(event) = plugin_event(
                "plugin.rpc.failed",
                &handle.plugin_id,
                &method,
                error.code().as_str(),
            ) {
                events.emit(&event);
            }
            serde_json::json!({
                "op": "response",
                "type": "response",
                "requestId": request_id,
                "ok": false,
                "error": Value::Object(shape),
            })
        }
    };
    if let Err(error) = handle.write_frame(&response) {
        handle.log("error", &format!("cannot answer plugin RPC: {error}"));
    }
}

pub fn plugin_event(
    event_type: &str,
    plugin_id: &str,
    method: &str,
    code: &str,
) -> Option<AppEvent> {
    let mut payload = Map::new();
    payload.insert("pluginId".into(), Value::String(plugin_id.to_owned()));
    payload.insert("method".into(), Value::String(method.to_owned()));
    payload.insert("code".into(), Value::String(code.to_owned()));
    AppEvent::new(event_type, payload).ok()
}

// Do not run tasklist during script startup. Enumerating the entire machine
// delays prompt delivery and can take longer than the plugin's own timeout.
#[cfg(windows)]
mod win_process {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

    // PROCESS_MEMORY_COUNTERS, with SIZE_T fields matching the target pointer width.
    #[derive(Default)]
    #[repr(C)]
    struct Counters {
        size: u32,
        faults: u32,
        peak_ws: usize,
        working_set: usize,
        quota_and_pagefile: [usize; 6],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
        fn WaitForSingleObject(handle: RawHandle, millis: u32) -> u32;
        fn K32GetProcessMemoryInfo(handle: RawHandle, counters: *mut Counters, size: u32) -> i32;
    }

    fn open(pid: u32, access: u32) -> Option<OwnedHandle> {
        // A successful OpenProcess returns one non-inherited handle. Transfer
        // that single ownership to OwnedHandle, which closes it on every exit.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            return None;
        }
        Some(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    pub(super) fn alive(pid: u32) -> bool {
        const SYNCHRONIZE: u32 = 0x00100000;
        const WAIT_TIMEOUT: u32 = 258;
        open(pid, SYNCHRONIZE).is_some_and(|handle| {
            // A zero timeout polls a live process handle without blocking.
            unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
        })
    }

    pub(super) fn rss(pid: u32) -> Option<u64> {
        const QUERY_LIMITED: u32 = 0x1000;
        let handle = open(pid, QUERY_LIMITED)?;
        let bytes = std::mem::size_of::<Counters>() as u32;
        let mut info = Counters {
            size: bytes,
            ..Default::default()
        };
        // The live handle grants query access only. The OS writes into
        // this process's own fixed-size, correctly aligned output buffer.
        let ok = unsafe { K32GetProcessMemoryInfo(handle.as_raw_handle(), &mut info, bytes) };
        (ok != 0).then_some(info.working_set as u64)
    }
}

/// Resident set size of the requested plugin process, in bytes.
pub fn resident_bytes(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    #[cfg(windows)]
    {
        win_process::rss(pid)
    }
    #[cfg(not(windows))]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kib * 1024);
            }
        }
        None
    }
}

/// Whether a PID still exists, for the orphan check after a plugin stops.
pub fn process_exists(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        win_process::alive(pid)
    }
    #[cfg(not(windows))]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn child_status_and_rss_are_measured_without_a_shell() {
        assert!(!process_exists(0));
        assert_eq!(resident_bytes(0), None);
        assert!(process_exists(std::process::id()));
        assert!(resident_bytes(std::process::id()).is_some_and(|n| n > 1024));
    }
}
