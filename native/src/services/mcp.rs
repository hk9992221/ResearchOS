//! Workspace-bound MCP service. Only the embedded catalog can invoke a tool.
//! Desktop approval and administrative commands are never exposed as RPC methods.
use super::{
    db::*,
    jobs::{now_timestamp, JobTracker},
};
use crate::{
    contracts::{
        AppError, CommandOutcome, ErrorCode, EventPort, JobPort, Payload, RequestContext,
        WorkspaceId,
    },
    dispatch::DomainRegistry,
    storage::{session::to_app_error, DatabaseKind, DbHandle, WorkspaceSession},
};
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::{IpAddr, TcpListener},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, Weak,
    },
    thread::JoinHandle,
    time::Instant,
};
mod audit;
mod calls;
mod cli;
mod clients;
mod http;
mod routes;
pub const MCP_HOST: &str = "127.0.0.1";
pub const MCP_PORT: u16 = 39217;
pub const MCP_PATH: &str = "/mcp";
pub const MCP_ACCESS_MODE: &str = "read-write";
pub const MCP_NO_WORKSPACE: &str = "工作区未打开，MCP 服务不可用";
pub const MCP_NOT_SERVED: &str = "MCP HTTP 服务未启动";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn timestamp(offset: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(offset))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn catalog() -> &'static [Value] {
    static ALL: OnceLock<Vec<Value>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut v: Vec<Value> =
            serde_json::from_str(include_str!("tools.json")).expect("validated MCP catalog");
        v.sort_by_key(|t| match t["category"].as_str() {
            Some("R") => 0,
            Some("J") => 1,
            Some("W") => 2,
            _ => 3,
        });
        v
    })
}
fn reads(t: &Value) -> bool {
    t["category"] == "R" || (t["category"] == "J" && t["annotations"]["readOnlyHint"] == true)
}
fn list(read_only: bool, desktop: bool) -> Vec<Value> {
    catalog()
        .iter()
        .filter(|t| !read_only || reads(t))
        .map(|v| {
            let mut row = v.clone();
            if let Some(m) = row.as_object_mut() {
                m.retain(|k, _| {
                    if desktop {
                        !matches!(k.as_str(), "inputSchema" | "annotations")
                    } else {
                        matches!(
                            k.as_str(),
                            "name" | "description" | "inputSchema" | "annotations" | "title"
                        )
                    }
                });
            }
            row
        })
        .collect()
}
fn setting(s: &WorkspaceSession, g: &WorkspaceId, key: &str) -> Result<Value> {
    Ok(s.workspace_setting(g, key)
        .map_err(|e| to_app_error(&e))?
        .map_or(Value::Null, |v| v.value))
}
fn set(db: &Arc<DbHandle>, changes: &[(&str, Value)]) -> Result<()> {
    with(db, |c| {
        let tx = c.unchecked_transaction()?;
        for (k, v) in changes {
            let raw = v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string());
            tx.execute("INSERT INTO settings(key,value,updated_at) VALUES(?1,?2,?3) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",params![k,raw,now_timestamp()])?;
        }
        tx.commit()
    })
}
fn address(s: &str) -> Result<IpAddr> {
    (if s == "localhost" { MCP_HOST } else { s })
        .parse()
        .map_err(|_| invalid("Invalid MCP host"))
}
#[derive(Clone)]
struct Config {
    enabled: bool,
    http: bool,
    host: String,
    port: u16,
    read: bool,
}
impl Config {
    fn load(s: &WorkspaceSession, g: &WorkspaceId) -> Result<Self> {
        let get = |k| setting(s, g, k);
        let port = get("mcp.port")?;
        let mode = get("mcp.access_mode")?;
        let enabled = get("mcp.enabled")?;
        let http = get("mcp.http.enabled")?;
        let host = get("mcp.http.host")?
            .as_str()
            .unwrap_or(MCP_HOST)
            .to_string();
        address(&host)?;
        Ok(Self {
            enabled: enabled != false && enabled != "false",
            http: http == true || http == "true",
            host,
            port: port
                .as_u64()
                .and_then(|p| p.try_into().ok())
                .or_else(|| port.as_str()?.parse().ok())
                .filter(|p| *p > 0)
                .unwrap_or(MCP_PORT),
            read: !matches!(mode.as_str(), None | Some("" | "read-write" | "read_write")),
        })
    }
    fn mode(&self) -> &'static str {
        if self.read {
            "read-only"
        } else {
            MCP_ACCESS_MODE
        }
    }
}
struct Listener {
    stop: Arc<AtomicBool>,
    started: String,
    gen: WorkspaceId,
    addr: std::net::SocketAddr,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}
#[derive(Default)]
struct Runtime {
    listener: Option<Listener>,
    error: Option<String>,
    generation: Option<WorkspaceId>,
}
pub struct Host {
    session: Arc<WorkspaceSession>,
    registry: OnceLock<Weak<DomainRegistry>>,
    pub(super) dashboard: OnceLock<Arc<dyn crate::contracts::DashboardPort>>,
    events: Arc<dyn EventPort>,
    jobs: Arc<JobTracker>,
    runtime: Mutex<Runtime>,
    limits: Mutex<HashMap<(String, bool), (f64, Instant)>>,
    auth: Mutex<()>,
    pending: Mutex<HashMap<String, (WorkspaceId, Value, String)>>,
}
impl Host {
    pub fn new(
        session: Arc<WorkspaceSession>,
        events: Arc<dyn EventPort>,
        jobs: Arc<JobTracker>,
    ) -> Arc<Self> {
        Arc::new(Self {
            session,
            events,
            jobs,
            dashboard: OnceLock::new(),
            registry: OnceLock::new(),
            runtime: Mutex::default(),
            limits: Mutex::default(),
            auth: Mutex::default(),
            pending: Mutex::default(),
        })
    }
    pub fn attach(self: &Arc<Self>, registry: Weak<DomainRegistry>) {
        let _ = self.registry.set(registry);
        self.reconcile();
    }
    fn db(&self, g: &WorkspaceId) -> Result<Arc<DbHandle>> {
        self.session
            .handle(g, DatabaseKind::Global)
            .map_err(|e| to_app_error(&e))
    }
    pub fn reconcile(self: &Arc<Self>) {
        let mut rt = lock(&self.runtime);
        rt.error = None;
        let active = self.session.current();
        if active != rt.generation {
            rt.listener = None;
            rt.generation = active.clone();
            lock(&self.pending).clear();
            lock(&self.limits).clear();
            if let Some(ref g) = active {
                if let Err(e) = self.recover(g) {
                    rt.error = Some(e.message().to_string());
                    return;
                }
            }
        }
        let Some(g) = active else { return };
        let apply = || -> Result<()> {
            let cfg = Config::load(&self.session, &g)?;
            if !cfg.enabled
                || !cfg.http
                || std::env::var("RESEARCHOS_DISABLE_MCP").as_deref() == Ok("1")
            {
                rt.listener = None;
                return Ok(());
            }
            let ip = address(&cfg.host)?;
            if !ip.is_loopback() && std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
                return Err(invalid("Isolated runs only allow loopback listeners"));
            }
            let addr = std::net::SocketAddr::new(ip, cfg.port);
            if rt.listener.as_ref().is_some_and(|l| {
                l.addr == addr && l.gen == g && l.thread.as_ref().is_some_and(|t| !t.is_finished())
            }) {
                return Ok(());
            }
            rt.listener = None;
            let socket = TcpListener::bind(addr).map_err(|_| {
                AppError::new(
                    ErrorCode::ExternalUnavailable,
                    format!("无法监听 MCP 端口 {}", cfg.port),
                )
            })?;
            socket.set_nonblocking(true).map_err(internal)?;
            let stop = Arc::new(AtomicBool::new(false));
            let (weak, cancel, gen) = (Arc::downgrade(self), stop.clone(), g.clone());
            let thread = std::thread::Builder::new()
                .name("researchos-mcp".into())
                .spawn(move || http::serve(weak, gen, socket, cancel))
                .map_err(internal)?;
            rt.listener = Some(Listener {
                stop,
                gen: g,
                addr,
                thread: Some(thread),
                started: now_timestamp(),
            });
            Ok(())
        };
        if let Err(e) = apply() {
            rt.listener = None;
            rt.error = Some(e.message().to_string())
        }
    }
    fn status(&self) -> Result {
        let s = &self.session;
        let Some(g) = s.current() else {
            return Ok(
                json!({"enabled":true,"httpEnabled":false,"running":false,"host":MCP_HOST,"port":MCP_PORT,"path":MCP_PATH,"accessMode":MCP_ACCESS_MODE,"aiAvailable":false,"toolsCount":0,"clientCount":0,"pendingConfirmations":0,"startedAt":null,"lastError":MCP_NO_WORKSPACE}),
            );
        };
        let cfg = Config::load(s, &g)?;
        let clients = with(&self.db(&g)?, |c| {
            c.query_row("SELECT COUNT(*) FROM mcp_client WHERE enabled=1", [], |r| {
                r.get::<_, i64>(0)
            })
        })?;
        let pending = with(&self.db(&g)?, |c| {
            c.query_row(
                "SELECT COUNT(*) FROM mcp_confirmation WHERE state='requested' AND expires_at>?1",
                [now_timestamp()],
                |r| r.get::<_, i64>(0),
            )
        })?;
        let ai = super::ai::availability(s).is_ok_and(|v| v["chat"] == true);
        let lan: Vec<_> = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| !a.is_loopback() && a.ip().is_ipv4())
            .map(|a| a.ip().to_string())
            .collect();
        let rt = lock(&self.runtime);
        let started = rt
            .listener
            .as_ref()
            .filter(|l| l.gen == g && l.thread.as_ref().is_some_and(|t| !t.is_finished()))
            .map(|l| l.started.as_str());
        Ok(
            json!({"enabled":cfg.enabled,"httpEnabled":cfg.http,"host":cfg.host,"port":cfg.port,"path":MCP_PATH,"accessMode":cfg.mode(),"running":started.is_some(),"startedAt":started,"lastError":rt.error,"aiAvailable":ai,"toolsCount":catalog().iter().filter(|t|!cfg.read||reads(t)).count(),"clientCount":clients,"pendingConfirmations":pending,"lanAddresses":lan}),
        )
    }
    fn settings(self: &Arc<Self>, g: &WorkspaceId, args: &Value) -> Result {
        let mut changes = Vec::new();
        for (k, v) in args
            .as_object()
            .ok_or_else(|| invalid("Expected settings"))?
        {
            let key = match k.as_str() {
                "enabled" if v.is_boolean() => "mcp.enabled",
                "httpEnabled" if v.is_boolean() => "mcp.http.enabled",
                "port" if v.as_u64().is_some_and(|p| (1..=65535).contains(&p)) => "mcp.port",
                "host" => {
                    address(required(args, k)?)?;
                    "mcp.http.host"
                }
                "accessMode" if matches!(v.as_str(), Some("read-only" | "read-write")) => {
                    "mcp.access_mode"
                }
                _ => return Err(invalid(format!("Invalid MCP setting {k}"))),
            };
            changes.push((
                key,
                if k == "host" {
                    json!(required(args, k)?)
                } else {
                    v.clone()
                },
            ));
        }
        set(&self.db(g)?, &changes)?;
        self.reconcile();
        let status = self.status()?;
        event(
            self.events.as_ref(),
            "mcp.status.changed",
            json!({"status":status}),
        );
        Ok(status)
    }
    pub fn command(self: &Arc<Self>, key: &str, args: &Value) -> Result {
        let empty = json!({});
        let a = if args.is_null() { &empty } else { args };
        let fields = a.as_object().ok_or_else(|| invalid("Expected object"))?;
        let allowed: &[&str] = match key {
            "mcp.settings.update" => &["enabled", "httpEnabled", "port", "host", "accessMode"],
            "mcp.retention.set" => &["days"],
            "mcp.cli.install" => &["target"],
            "mcp.clients.create" => &["name", "enabled"],
            "mcp.clients.update" => &["clientId", "name", "enabled"],
            "mcp.clients.delete" => &["clientId"],
            "mcp.confirmations.list" => &["state", "projectId", "limit"],
            "mcp.jobs.list" => &["state", "projectId"],
            "mcp.confirmations.approve" | "mcp.confirmations.reject" => &["id", "note"],
            "mcp.confirmations.get"
            | "mcp.confirmations.cancel"
            | "mcp.jobs.get"
            | "mcp.jobs.cancel" => &["id"],
            _ => &[],
        };
        if fields.keys().any(|k| !allowed.contains(&k.as_str())) {
            return Err(invalid("Unexpected MCP field"));
        }
        match key {
            "mcp.status" => return self.status(),
            "mcp.probe" => {
                let v = self.status()?;
                let ok = v["running"] == true && http::probe(&v);
                return Ok(
                    json!({"ipcOk":true,"ipcError":"","httpEnabled":v["httpEnabled"],"httpOk":ok,"httpError":if ok{""}else{v["lastError"].as_str().unwrap_or(MCP_NOT_SERVED)},"serverName":"ResearchOS","toolCount":v["toolsCount"],"version":VERSION}),
                );
            }
            "mcp.retention.get" => return Ok(json!({"days":self.days()})),
            "mcp.cli.install" => {
                return cli::install(
                    required(a, "target")?,
                    self.status()?["port"].as_u64().unwrap_or(MCP_PORT.into()) as u16,
                )
            }
            _ => {}
        }
        let g = current(&self.session)?;
        match key {
            "mcp.settings.update" => self.settings(&g, a),
            "mcp.start" => self.settings(&g, &json!({"enabled":true,"httpEnabled":true})),
            "mcp.stop" => self.settings(&g, &json!({"httpEnabled":false})),
            "mcp.tools.list" => Ok(json!(list(Config::load(&self.session, &g)?.read, true))),
            "mcp.retention.set" => {
                let days = a["days"]
                    .as_i64()
                    .filter(|x| (1..=3650).contains(x))
                    .ok_or_else(|| invalid("Invalid retention period"))?;
                set(&self.db(&g)?, &[("mcp.retention_days", json!(days))])?;
                Ok(json!({"days":days}))
            }
            k if k.starts_with("mcp.clients.") => self.clients(&g, key, a),
            k if k.starts_with("mcp.confirmations.") => self.confirmations(&g, key, a, None),
            k if k.starts_with("mcp.jobs.") => self.jobs(&g, key, a, None),
            _ => Err(invalid("Unknown service command")),
        }
    }
}
