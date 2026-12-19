//! Close / switch-workspace / backup flush handshake.
//!
//! Port of `packages/desktop/src/main/flush.ts` with the veto expressed in
//! Rust: Electron used to quit even when the renderer reported a failed flush,
//! which drops drafts. Here a failed or timed-out close flush keeps the window
//! open; only a clean acknowledgement allows the close.
//!
//! Every native flush carries a request id. An old renderer response must
//! never release a newer close, workspace switch or backup.

use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::contracts::{AppError, AppEvent, ErrorCode};

/// Electron's `DEFAULT_FLUSH_TIMEOUT_MS`.
pub const DEFAULT_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Event type the renderer subscribes to (`AppEventPayload<'app.flush'>`).
pub const FLUSH_EVENT: &str = "app.flush";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushReason {
    Close,
    SwitchWorkspace,
    Backup,
}

impl FlushReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::SwitchWorkspace => "switch-workspace",
            Self::Backup => "backup",
        }
    }

    pub fn parse(value: &str) -> Result<Self, AppError> {
        match value {
            "close" => Ok(Self::Close),
            "switch-workspace" => Ok(Self::SwitchWorkspace),
            "backup" => Ok(Self::Backup),
            other => Err(AppError::new(
                ErrorCode::InvalidArgument,
                format!("Unknown flush reason: {other}"),
            )),
        }
    }
}

/// A flush the shell is waiting on. Superseded the moment another request
/// starts, so a late acknowledgement can never release a newer one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlushTicket {
    request_id: String,
    reason: FlushReason,
    deadline: Instant,
}

impl FlushTicket {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn reason(&self) -> FlushReason {
        self.reason
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// The renderer echoes this request id after all registered editors settle.
    pub fn event(&self) -> Result<AppEvent, AppError> {
        let mut payload = Map::new();
        payload.insert(
            "reason".to_owned(),
            Value::String(self.reason.as_str().to_owned()),
        );
        payload.insert(
            "requestId".to_owned(),
            Value::String(self.request_id.clone()),
        );
        AppEvent::new(FLUSH_EVENT, payload)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acknowledgement {
    /// No flush was pending.
    Idle,
    /// The pending flush resolved.
    Accepted { reason: FlushReason, failed: bool },
    /// A late or mismatched acknowledgement; the pending flush is untouched.
    Stale { reason: FlushReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushExpiry {
    /// No flush was pending.
    Idle,
    /// The pending flush is still inside its deadline.
    Waiting,
    /// The pending flush timed out and was cleared.
    Expired { reason: FlushReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseRefusal {
    /// The renderer flushed but reported an unsaved draft.
    FlushFailed,
    /// The renderer never acknowledged in time.
    FlushTimedOut,
    /// The acknowledgement did not belong to the close request.
    UnexpectedAcknowledgement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseVerdict {
    /// The close flush was clean; the window may close.
    Allow,
    /// Keep the window open. The caller must not fall back to closing.
    Refuse(CloseRefusal),
}

#[derive(Debug, Default)]
pub struct FlushCoordinator {
    pending: Option<FlushTicket>,
    timeout: Duration,
}

impl FlushCoordinator {
    pub fn new() -> Self {
        Self::with_timeout(DEFAULT_FLUSH_TIMEOUT)
    }

    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            pending: None,
            timeout,
        }
    }

    pub fn pending(&self) -> Option<&FlushTicket> {
        self.pending.as_ref()
    }

    /// Starts a flush, superseding any pending one. The caller emits
    /// [`FlushTicket::event`] afterwards.
    pub fn request(
        &mut self,
        reason: FlushReason,
        request_id: impl Into<String>,
        now: Instant,
    ) -> FlushTicket {
        let ticket = FlushTicket {
            request_id: request_id.into(),
            reason,
            deadline: now + self.timeout,
        };
        self.pending = Some(ticket.clone());
        ticket
    }

    /// Only a matching id within the deadline can resolve a pending flush.
    pub fn acknowledge(&mut self, request_id: Option<&str>, failed: bool) -> Acknowledgement {
        let Some(ticket) = self.pending.as_ref() else {
            return Acknowledgement::Idle;
        };
        if request_id != Some(ticket.request_id()) || Instant::now() >= ticket.deadline() {
            return Acknowledgement::Stale {
                reason: ticket.reason(),
            };
        }
        let reason = ticket.reason();
        self.pending = None;
        Acknowledgement::Accepted { reason, failed }
    }

    /// Clears a pending flush once its deadline passed. Call on a timer tick;
    /// an expired close must keep the window open.
    pub fn expire(&mut self, now: Instant) -> FlushExpiry {
        let Some(ticket) = self.pending.as_ref() else {
            return FlushExpiry::Idle;
        };
        if now < ticket.deadline() {
            return FlushExpiry::Waiting;
        }
        let reason = ticket.reason();
        self.pending = None;
        FlushExpiry::Expired { reason }
    }

    /// Drops the pending flush without a verdict (window destroyed, workspace
    /// gone). Never used to release a close.
    pub fn cancel(&mut self) -> Option<FlushTicket> {
        self.pending.take()
    }

    /// The close window handler's acknowledgement path. `None` means the
    /// acknowledgement was not for a pending close and must be ignored.
    pub fn resolve_close(
        &mut self,
        request_id: Option<&str>,
        failed: bool,
    ) -> Option<CloseVerdict> {
        if self.pending()?.reason() != FlushReason::Close {
            return None;
        }
        match self.acknowledge(request_id, failed) {
            Acknowledgement::Accepted {
                reason: FlushReason::Close,
                failed: false,
            } => Some(CloseVerdict::Allow),
            Acknowledgement::Accepted {
                reason: FlushReason::Close,
                failed: true,
            } => Some(CloseVerdict::Refuse(CloseRefusal::FlushFailed)),
            Acknowledgement::Accepted { .. } | Acknowledgement::Stale { .. } => Some(
                CloseVerdict::Refuse(CloseRefusal::UnexpectedAcknowledgement),
            ),
            Acknowledgement::Idle => None,
        }
    }

    /// The timer path for a pending close. `None` means no close was pending.
    pub fn resolve_close_timeout(&mut self, now: Instant) -> Option<CloseVerdict> {
        if self.pending()?.reason() != FlushReason::Close {
            return None;
        }
        match self.expire(now) {
            FlushExpiry::Expired {
                reason: FlushReason::Close,
            } => Some(CloseVerdict::Refuse(CloseRefusal::FlushTimedOut)),
            FlushExpiry::Expired { .. } => Some(CloseVerdict::Refuse(
                CloseRefusal::UnexpectedAcknowledgement,
            )),
            FlushExpiry::Idle | FlushExpiry::Waiting => None,
        }
    }
}

/// Validates an `app.flush` request payload (`{reason, requestId?, failed?}`)
/// for the handler. Legacy unnumbered messages cannot release a native ticket.
pub fn parse_ack_payload(value: &Value) -> Result<(FlushReason, Option<String>, bool), AppError> {
    let object = value
        .as_object()
        .ok_or_else(|| AppError::new(ErrorCode::InvalidArgument, "Invalid command payload"))?;
    let reason = object
        .get("reason")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                .detail("field", "reason")
        })?;
    let reason = FlushReason::parse(reason)?;
    let request_id = match object.get("requestId") {
        None => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        Some(_) => {
            return Err(
                AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                    .detail("field", "requestId"),
            )
        }
    };
    let failed = match object.get("failed") {
        None => false,
        Some(Value::Bool(failed)) => *failed,
        Some(_) => {
            return Err(
                AppError::new(ErrorCode::InvalidArgument, "Invalid command payload")
                    .detail("field", "failed"),
            )
        }
    };
    Ok((reason, request_id, failed))
}
