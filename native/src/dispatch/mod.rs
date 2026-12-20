//! Command dispatch: the single entry point every renderer request goes
//! through. Validate the request before routing it to a domain handler.

mod registry;

pub use registry::{is_known_channel, Coverage, DomainRegistry, RegistryError};

use std::fmt;
use std::sync::Arc;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::contracts::context::{RequestContext, RequestId, VerifiedWindow, WindowPolicy};
use crate::contracts::error::{AppError, ErrorCode};
use crate::contracts::payload::{CommandOutcome, DispatchRequest, Payload};
use crate::contracts::ports::EventPort;

/// One domain module's command surface. Implementations are owned by the
/// module (`native/src/<domain>/`), never by this crate root.
pub trait DomainHandler: Send + Sync {
    /// Resolve internal calls only after all domains have registered successfully.
    fn attach_registry(&self, _registry: std::sync::Weak<DomainRegistry>) {}
    fn workspace_changed(&self) {}
    /// Stable module name used in startup errors and logs.
    fn name(&self) -> &'static str;

    /// Channels this module owns. Must all exist in `COMMAND_CHANNELS`.
    fn channels(&self) -> &'static [&'static str];

    /// Handles one request. `channel` is always one of [`Self::channels`]; a
    /// module owning several channels switches on it. May block: the Tauri
    /// adapter runs it on the blocking pool, never on the webview thread.
    fn handle(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome, AppError>;
}

/// `IpcResult` in shared/ipc.ts terms:
/// `{ok:true,data}` | `{ok:true}` (void return) | `{ok:false,error}`.
#[derive(Debug, Clone, PartialEq)]
pub enum IpcResult {
    Success { data: Option<Value> },
    Failure(AppError),
}

impl IpcResult {
    /// `res: void` — the `data` key is omitted, matching `undefined`.
    pub fn empty() -> Self {
        Self::Success { data: None }
    }

    /// An explicit value, including an explicit `null`.
    pub fn data(value: Value) -> Self {
        Self::Success { data: Some(value) }
    }

    pub fn fail(error: AppError) -> Self {
        Self::Failure(error)
    }

    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success { .. })
    }

    pub fn data_ref(&self) -> Option<&Value> {
        match self {
            Self::Success { data } => data.as_ref(),
            Self::Failure(_) => None,
        }
    }

    pub fn error(&self) -> Option<&AppError> {
        match self {
            Self::Failure(error) => Some(error),
            Self::Success { .. } => None,
        }
    }
}

impl From<CommandOutcome> for IpcResult {
    fn from(outcome: CommandOutcome) -> Self {
        match outcome {
            CommandOutcome::Empty => Self::empty(),
            CommandOutcome::Data(value) => Self::data(value),
        }
    }
}

impl Serialize for IpcResult {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Success { data } => {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("ok", &true)?;
                if let Some(data) = data {
                    map.serialize_entry("data", data)?;
                }
                map.end()
            }
            Self::Failure(error) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("ok", &false)?;
                map.serialize_entry("error", &error.to_shape())?;
                map.end()
            }
        }
    }
}

impl fmt::Display for IpcResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Success { data: None } => f.write_str("ok"),
            Self::Success { data: Some(data) } => write!(f, "ok({data})"),
            Self::Failure(error) => {
                write!(f, "error({}: {})", error.code().as_str(), error.message())
            }
        }
    }
}

pub struct Dispatcher {
    registry: Arc<DomainRegistry>,
    domains: Vec<Arc<dyn DomainHandler>>,
    events: Arc<dyn EventPort>,
    workspace: Option<Arc<dyn crate::contracts::ports::WorkspacePort>>,
    policy: WindowPolicy,
}

impl fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let coverage = self.coverage();
        f.debug_struct("Dispatcher")
            .field("known", &coverage.known)
            .field("registered", &coverage.registered)
            .field("mainWindow", &self.policy.main_label())
            .finish()
    }
}

impl Dispatcher {
    /// Builds a frozen dispatcher. Duplicate or unknown channels fail the
    /// whole build: a partially wired command table must not start.
    pub fn build(
        events: Arc<dyn EventPort>,
        handlers: Vec<Arc<dyn DomainHandler>>,
    ) -> Result<Self, RegistryError> {
        let mut registry = DomainRegistry::new();
        for handler in &handlers {
            registry.register(Arc::clone(handler))?;
        }
        let registry = Arc::new(registry);
        for handler in &handlers {
            handler.attach_registry(Arc::downgrade(&registry));
        }
        Ok(Self {
            registry,
            domains: handlers,
            events,
            workspace: None,
            policy: WindowPolicy::default(),
        })
    }

    /// Only for tests or a future auxiliary window: the default policy accepts
    /// exactly the `main` window.
    pub fn with_policy(mut self, policy: WindowPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_workspace_port(
        mut self,
        port: Arc<dyn crate::contracts::ports::WorkspacePort>,
    ) -> Self {
        self.workspace = Some(port);
        self
    }

    pub fn event_port(&self) -> &dyn EventPort {
        self.events.as_ref()
    }

    pub fn workspace_port(&self) -> Option<&Arc<dyn crate::contracts::ports::WorkspacePort>> {
        self.workspace.as_ref()
    }

    pub fn policy(&self) -> &WindowPolicy {
        &self.policy
    }

    pub fn registry(&self) -> &DomainRegistry {
        &self.registry
    }

    pub fn coverage(&self) -> Coverage {
        self.registry.coverage()
    }

    /// Entry point used by the Tauri `dispatch` command. `window_label` must be
    /// read from the platform window, never from the request.
    pub fn dispatch(&self, window_label: &str, request: DispatchRequest) -> IpcResult {
        if !is_known_channel(&request.channel) {
            return IpcResult::fail(unknown_channel(&request.channel));
        }
        let window = match VerifiedWindow::verify(window_label, &self.policy) {
            Ok(window) => window,
            Err(error) => return IpcResult::fail(error.detail("channel", request.channel)),
        };
        let ctx = self.context_for(window);
        self.dispatch_verified(&ctx, &request.channel, request.payload)
    }

    /// For already-verified callers (tests, internal jobs). Still enforces the
    /// channel table, registration and cancellation.
    pub fn dispatch_verified(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> IpcResult {
        if !is_known_channel(channel) {
            return IpcResult::fail(unknown_channel(channel));
        }
        let Some(handler) = self.registry.get(channel) else {
            return IpcResult::fail(unavailable(channel));
        };
        if let Err(error) = ctx.cancellation().check() {
            return IpcResult::fail(error);
        }
        match handler.handle(ctx, channel, payload) {
            Ok(outcome) => {
                if matches!(
                    channel,
                    "workspace.create" | "workspace.open" | "workspace.close" | "workspace.switch"
                ) {
                    for domain in &self.domains {
                        domain.workspace_changed();
                    }
                }
                outcome.into()
            }
            Err(error) => IpcResult::fail(error),
        }
    }

    fn context_for(&self, window: VerifiedWindow) -> RequestContext {
        let workspace = self.workspace.as_ref().and_then(|port| port.current());
        RequestContext::new(
            window,
            workspace,
            RequestId::next(),
            crate::contracts::context::CancellationToken::new(),
        )
    }
}

fn unknown_channel(channel: &str) -> AppError {
    AppError::new(
        ErrorCode::NotFound,
        format!("Unknown command channel: {channel}"),
    )
    .detail("channel", channel)
}

fn unavailable(channel: &str) -> AppError {
    AppError::new(
        ErrorCode::Unsupported,
        format!("Command is not available in this build: {channel}"),
    )
    .detail("channel", channel)
    .detail("reason", "not_registered")
}
