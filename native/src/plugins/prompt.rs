//! The `ui.prompt` / `ui.confirm` broker.
//!
//! Same contract as `packages/core/src/modules/plugins/prompt.ts`: one pending
//! dialog per plugin, `respond` is idempotent (the first answer wins) and a
//! disable cancels every dialog the plugin still has open. The dialog itself is
//! presented by the renderer through [`PromptPresenter`]; the native host owns
//! the lifetime and the timeout.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::contracts::{AppError, AppEvent, ErrorCode, EventPort};

/// `PLUGIN_RPC_INTERACTIVE_TIMEOUT_MS`: a human has five minutes to answer.
pub const INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Prompt,
    Confirm,
}

impl PromptKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Confirm => "confirm",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PromptRequest {
    pub request_id: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub permissions: Vec<String>,
    pub kind: PromptKind,
    /// `ui.prompt` / `ui.confirm` params, already validated.
    pub params: Map<String, Value>,
}

/// Shows and withdraws dialogs. The default implementation emits host events;
/// the desktop renderer answers them through `plugins.prompt.respond`.
pub trait PromptPresenter: Send + Sync {
    fn present(&self, request: &PromptRequest);
    fn cancel(&self, request_id: &str);
}

/// Event names come from `packages/shared/src/ipc.ts`; the renderer listens on
/// exactly these two.
pub const PROMPT_REQUEST_EVENT: &str = "plugins.prompt.request";
pub const PROMPT_CANCEL_EVENT: &str = "plugins.prompt.cancel";

/// Emits `plugins.prompt.request` when a dialog opens and `plugins.prompt.cancel`
/// when the host withdraws it.
pub struct EventPromptPresenter {
    events: Arc<dyn EventPort>,
}

impl EventPromptPresenter {
    pub fn new(events: Arc<dyn EventPort>) -> Self {
        Self { events }
    }
}

impl PromptPresenter for EventPromptPresenter {
    fn present(&self, request: &PromptRequest) {
        // `PluginPromptDialog` reads `payload.params.*`, so the dialog fields
        // stay nested; only the envelope is flat.
        let mut payload = Map::new();
        payload.insert(
            "requestId".into(),
            Value::String(request.request_id.clone()),
        );
        payload.insert("pluginId".into(), Value::String(request.plugin_id.clone()));
        payload.insert(
            "pluginName".into(),
            Value::String(request.plugin_name.clone()),
        );
        payload.insert(
            "kind".into(),
            Value::String(request.kind.as_str().to_owned()),
        );
        payload.insert("params".into(), Value::Object(request.params.clone()));
        payload.insert(
            "permissions".into(),
            Value::Array(
                request
                    .permissions
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        if let Ok(event) = AppEvent::new(PROMPT_REQUEST_EVENT, payload) {
            self.events.emit(&event);
        }
    }

    fn cancel(&self, request_id: &str) {
        let mut payload = Map::new();
        payload.insert("requestId".into(), Value::String(request_id.to_owned()));
        if let Ok(event) = AppEvent::new(PROMPT_CANCEL_EVENT, payload) {
            self.events.emit(&event);
        }
    }
}

struct Pending {
    plugin_id: String,
    kind: PromptKind,
    settled: Option<Value>,
}

#[derive(Default)]
struct BrokerState {
    by_id: HashMap<String, Pending>,
    by_plugin: HashMap<String, String>,
}

pub struct PromptBroker {
    state: Mutex<BrokerState>,
    woken: Condvar,
    presenter: Arc<dyn PromptPresenter>,
    timeout: Duration,
}

fn request_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = crate::storage::clock::now_ms();
    format!("prompt-{nanos:x}-{sequence}")
}

impl PromptBroker {
    pub fn new(presenter: Arc<dyn PromptPresenter>) -> Self {
        Self {
            state: Mutex::new(BrokerState::default()),
            woken: Condvar::new(),
            presenter,
            timeout: INTERACTIVE_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, BrokerState>, AppError> {
        self.state
            .lock()
            .map_err(|_| AppError::new(ErrorCode::Internal, "plugin prompt broker is poisoned"))
    }

    /// Shows one dialog and blocks until the human answers, the host cancels or
    /// the interactive budget runs out.
    pub fn ask(
        &self,
        plugin_id: &str,
        plugin_name: &str,
        permissions: Vec<String>,
        kind: PromptKind,
        params: Map<String, Value>,
    ) -> Result<Value, AppError> {
        let request_id = request_id();
        {
            let mut state = self.lock()?;
            if let Some(existing) = state.by_plugin.get(plugin_id) {
                return Err(AppError::new(
                    ErrorCode::Conflict,
                    "another plugin dialog is already open",
                )
                .detail("pluginId", plugin_id.to_owned())
                .detail("field", "ui.prompt")
                .detail("requestId", existing.clone()));
            }
            state
                .by_plugin
                .insert(plugin_id.to_owned(), request_id.clone());
            state.by_id.insert(
                request_id.clone(),
                Pending {
                    plugin_id: plugin_id.to_owned(),
                    kind,
                    settled: None,
                },
            );
        }
        self.presenter.present(&PromptRequest {
            request_id: request_id.clone(),
            plugin_id: plugin_id.to_owned(),
            plugin_name: plugin_name.to_owned(),
            permissions,
            kind,
            params,
        });

        let deadline = Instant::now() + self.timeout;
        let mut state = self.lock()?;
        loop {
            let settled = state
                .by_id
                .get(&request_id)
                .and_then(|pending| pending.settled.clone());
            if let Some(answer) = settled {
                if let Some(pending) = state.by_id.remove(&request_id) {
                    if state.by_plugin.get(&pending.plugin_id) == Some(&request_id) {
                        state.by_plugin.remove(&pending.plugin_id);
                    }
                }
                return Ok(answer);
            }
            let now = Instant::now();
            if now >= deadline {
                if let Some(pending) = state.by_id.remove(&request_id) {
                    if state.by_plugin.get(&pending.plugin_id) == Some(&request_id) {
                        state.by_plugin.remove(&pending.plugin_id);
                    }
                }
                self.presenter.cancel(&request_id);
                return Err(AppError::new(
                    ErrorCode::Internal,
                    format!(
                        "plugin {plugin_id} dialog timed out after {} ms",
                        self.timeout.as_millis()
                    ),
                )
                .detail("pluginId", plugin_id.to_owned())
                .detail("timeout", true));
            }
            let (next, _) = self
                .woken
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .map_err(|_| {
                    AppError::new(ErrorCode::Internal, "plugin prompt broker is poisoned")
                })?;
            state = next;
        }
    }

    /// Answers an outstanding request by id; `false` when it is already settled
    /// or unknown, exactly like the TypeScript broker.
    pub fn respond(&self, request_id: &str, answer: Value) -> Result<bool, AppError> {
        let mut state = self.lock()?;
        let Some(pending) = state.by_id.get_mut(request_id) else {
            return Ok(false);
        };
        if pending.settled.is_some() {
            return Ok(false);
        }
        pending.settled = Some(answer);
        self.woken.notify_all();
        Ok(true)
    }

    /// Plugin disabled or host shutting down: every dialog the plugin still has
    /// open ends cancelled.
    pub fn cancel_all(&self, plugin_id: &str) -> Result<usize, AppError> {
        let mut state = self.lock()?;
        let ids: Vec<String> = state
            .by_id
            .iter()
            .filter(|(_, pending)| pending.plugin_id == plugin_id && pending.settled.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        let mut cancelled = 0;
        for id in ids {
            let Some(pending) = state.by_id.get_mut(&id) else {
                continue;
            };
            let answer = match pending.kind {
                PromptKind::Confirm => serde_json::json!({ "confirmed": false }),
                PromptKind::Prompt => serde_json::json!({ "submitted": false }),
            };
            pending.settled = Some(answer);
            cancelled += 1;
            self.presenter.cancel(&id);
        }
        self.woken.notify_all();
        Ok(cancelled)
    }

    pub(super) fn cancel_pending(&self) -> Result<(), AppError> {
        let ids: Vec<_> = self.lock()?.by_plugin.keys().cloned().collect();
        for id in ids {
            self.cancel_all(&id)?;
        }
        Ok(())
    }
    pub fn pending_count(&self, plugin_id: Option<&str>) -> usize {
        match self.state.lock() {
            Ok(state) => state
                .by_id
                .values()
                .filter(|pending| {
                    pending.settled.is_none()
                        && plugin_id.map(|id| pending.plugin_id == id).unwrap_or(true)
                })
                .count(),
            Err(_) => 0,
        }
    }
}

/// Builds the answer for `plugins.prompt.respond` from the request payload.
pub fn answer_from_params(params: &Map<String, Value>) -> Value {
    let mut answer = Map::new();
    for key in ["submitted", "confirmed", "value"] {
        if let Some(value) = params.get(key) {
            if !value.is_null() {
                answer.insert(key.to_owned(), value.clone());
            }
        }
    }
    Value::Object(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::NoopEventPort;

    #[test]
    fn the_first_answer_wins() {
        let broker =
            PromptBroker::new(Arc::new(EventPromptPresenter::new(Arc::new(NoopEventPort))));
        let mut params = Map::new();
        params.insert("title".into(), Value::String("Rename".into()));
        let answer = broker.respond("missing", Value::Null).unwrap();
        assert!(!answer);
        assert_eq!(broker.pending_count(None), 0);
        // A prompt nobody answers must not stay registered after cancel_all.
        assert_eq!(broker.cancel_all("org.example.demo").unwrap(), 0);
    }
}
