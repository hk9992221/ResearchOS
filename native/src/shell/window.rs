//! Window lifecycle: the close flush, and the flush handshake A1 waits on
//! before it drops a workspace.
//!
//! The close request is the one place that can lose a draft. Tauri's close is
//! preventable, so:
//!
//! 1. `CloseRequested` → if no clean acknowledgement is recorded, prevent the
//!    close and emit `app.flush {reason:'close'}` (once; a second click while
//!    waiting reuses the same ticket instead of restarting the deadline).
//! 2. The renderer flushes its editors and calls `app.flush`.
//! 3. A clean acknowledgement sets `allow_next` and closes the window; a failed
//!    acknowledgement keeps it open. A timeout keeps it open once, then arms
//!    an escape hatch: an explicit second close is allowed (logged as possibly
//!    losing renderer state) so a wedged renderer cannot trap the user.
//!
//! Switch-workspace and backup use the same machine, but their confirmations
//! are consumed by an in-process waiter ([`await_flush`]) instead of the close
//! path. A waiter only trusts an acknowledgement that matches the ticket it
//! started with; everything else is a failure, so A1 keeps the old workspace
//! handles rather than guessing.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::contracts::{AppError, ErrorCode, RequestId};

use super::flush::{
    Acknowledgement, CloseRefusal, CloseVerdict, FlushCoordinator, FlushExpiry, FlushReason,
    FlushTicket, DEFAULT_FLUSH_TIMEOUT,
};
use super::host::ShellHost;

/// Grace period added to the watchdog so the renderer's acknowledgement is
/// always processed before the timeout is declared.
const WATCHDOG_GRACE: Duration = Duration::from_millis(50);

/// Outcome of one flush ticket, for A1's `FlushPort` adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushVerdict {
    /// The renderer confirmed this exact request.
    Accepted,
    /// The renderer confirmed but reported that a save failed.
    Failed,
    /// No confirmation arrived before the ticket's deadline.
    TimedOut,
    /// Another flush replaced this ticket; its acknowledgement can never come.
    Stale,
}

/// How many refused close attempts the user may retry before the next explicit
/// close escapes. Three keeps a transient save error fixable while still
/// guaranteeing a way out of a renderer that cannot save at all.
const CLOSE_REFUSAL_LIMIT: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseRequest {
    /// A clean close was acknowledged; let the window close.
    Allow,
    /// The previous close flush timed out, or failed repeatedly, and the user
    /// asked again: keeping the window open would trap them.
    AllowAfterTimeout,
    /// The same request has already been emitted. Prevent the duplicate click.
    Pending,
    /// The close is deferred; the caller prevents it and emits the event.
    Wait(FlushTicket),
}

#[derive(Debug, Clone)]
struct AcceptedAck {
    request_id: String,
    failed: bool,
}

#[derive(Debug)]
struct CloseState {
    coordinator: FlushCoordinator,
    allow_next: bool,
    /// Set when a close flush timed out or kept failing; the next explicit
    /// close escapes instead of trapping the user for good.
    escape_after_timeout: bool,
    /// Consecutive close attempts the renderer refused with "unsaved". After
    /// [`CLOSE_REFUSAL_LIMIT`] the next explicit close escapes, because a
    /// renderer that can never save must not make the window unclosable.
    close_refusals: u32,
    /// Request ids with a live `await_flush` call. Only these acknowledgements
    /// are kept; the close path (which has no waiter) must not grow a queue.
    waiters: Vec<String>,
    acks: Vec<AcceptedAck>,
}

impl Default for CloseState {
    fn default() -> Self {
        Self {
            coordinator: FlushCoordinator::new(),
            allow_next: false,
            escape_after_timeout: false,
            close_refusals: 0,
            waiters: Vec::new(),
            acks: Vec::new(),
        }
    }
}

pub struct ShellState {
    inner: Mutex<CloseState>,
    wake: Condvar,
}

impl Default for ShellState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellState {
    pub fn new() -> Self {
        Self::with_timeout(DEFAULT_FLUSH_TIMEOUT)
    }

    /// Shorter deadlines are for tests; production always uses
    /// [`DEFAULT_FLUSH_TIMEOUT`] so a slow editor flush is not cut off early.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            inner: Mutex::new(CloseState {
                coordinator: FlushCoordinator::with_timeout(timeout),
                ..CloseState::default()
            }),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, CloseState> {
        // A panic while holding the lock must not wedge the window forever.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Called from `WindowEvent::CloseRequested`.
    pub fn on_close_requested(&self, now: Instant) -> CloseRequest {
        let mut state = self.lock();
        if state.allow_next {
            state.allow_next = false;
            state.close_refusals = 0;
            return CloseRequest::Allow;
        }
        if state.escape_after_timeout {
            state.escape_after_timeout = false;
            return CloseRequest::AllowAfterTimeout;
        }
        if let Some(ticket) = state.coordinator.pending() {
            if ticket.reason() == FlushReason::Close {
                if now >= ticket.deadline() {
                    // The watchdog may not have run yet; settle the timeout
                    // here so the user's second close is not a third wait.
                    state.coordinator.resolve_close_timeout(now);
                    return CloseRequest::AllowAfterTimeout;
                }
                return CloseRequest::Pending;
            }
        }
        let ticket = state.coordinator.request(
            FlushReason::Close,
            RequestId::next().as_str().to_owned(),
            now,
        );
        CloseRequest::Wait(ticket)
    }

    /// Acknowledges a close flush. `Some(Allow)` also arms the next
    /// `CloseRequested`, which is what lets `close_main_window` through.
    pub fn acknowledge_close(
        &self,
        request_id: Option<&str>,
        failed: bool,
    ) -> Option<CloseVerdict> {
        let mut state = self.lock();
        let verdict = state.coordinator.resolve_close(request_id, failed);
        if let Some(CloseVerdict::Allow) = verdict {
            state.allow_next = true;
            state.close_refusals = 0;
        } else if verdict == Some(CloseVerdict::Refuse(CloseRefusal::FlushFailed)) {
            state.close_refusals += 1;
            if state.close_refusals >= CLOSE_REFUSAL_LIMIT {
                state.escape_after_timeout = true;
            }
        }
        verdict
    }

    /// Clears the armed close after `close_main_window` failed.
    pub fn clear_allow(&self) {
        self.lock().allow_next = false;
    }

    /// Timer path. Returns the refusal verdict once the close flush timed out.
    /// Expiry clears the pending request, so a late acknowledgement cannot
    /// revive it; a waiter, if any, sees the deadline on its own clock.
    /// A timeout arms the escape hatch: the next explicit close is allowed.
    pub fn expire_close(&self, now: Instant) -> Option<CloseVerdict> {
        let mut state = self.lock();
        let verdict = state.coordinator.resolve_close_timeout(now);
        if let Some(CloseVerdict::Refuse(CloseRefusal::FlushTimedOut)) = verdict {
            state.escape_after_timeout = true;
        }
        verdict
    }

    /// Clears an expired switch/backup request so a late acknowledgement cannot
    /// succeed after the waiter has given up.
    pub fn expire(&self, now: Instant) -> FlushExpiry {
        self.lock().coordinator.expire(now)
    }

    /// Starts switch-workspace / backup flushes. The ticket's event still has
    /// to be emitted; [`begin_flush`] does both.
    pub fn request_flush(
        &self,
        reason: FlushReason,
        request_id: impl Into<String>,
        now: Instant,
    ) -> FlushTicket {
        self.lock().coordinator.request(reason, request_id, now)
    }

    pub fn acknowledge(&self, request_id: Option<&str>, failed: bool) -> Acknowledgement {
        let mut state = self.lock();
        let pending = state.coordinator.pending().cloned();
        let acknowledgement = state.coordinator.acknowledge(request_id, failed);
        if let (Acknowledgement::Accepted { failed, .. }, Some(ticket)) =
            (&acknowledgement, pending)
        {
            self.record(&mut state, ticket.request_id().to_owned(), *failed);
        }
        acknowledgement
    }

    pub fn pending(&self) -> Option<FlushTicket> {
        self.lock().coordinator.pending().cloned()
    }

    /// Waits for `ticket` and classifies the outcome. A stale acknowledgement
    /// (one for another request) never resolves this wait; a ticket replaced by
    /// a newer flush resolves as [`FlushVerdict::Stale`] immediately.
    pub fn await_verdict(&self, ticket: &FlushTicket) -> FlushVerdict {
        let request_id = ticket.request_id().to_owned();
        let deadline = ticket.deadline();
        let mut guard = self.lock();
        if !guard.waiters.iter().any(|waiter| waiter == &request_id) {
            guard.waiters.push(request_id.clone());
        }

        loop {
            if let Some(index) = guard
                .acks
                .iter()
                .position(|ack| ack.request_id == request_id)
            {
                let ack = guard.acks.remove(index);
                guard.waiters.retain(|waiter| waiter != &request_id);
                return if ack.failed {
                    FlushVerdict::Failed
                } else {
                    FlushVerdict::Accepted
                };
            }

            match guard.coordinator.pending() {
                Some(pending) if pending.request_id() == request_id => {}
                Some(_) => {
                    guard.waiters.retain(|waiter| waiter != &request_id);
                    return FlushVerdict::Stale;
                }
                None => {
                    // Nothing is pending and no acknowledgement was recorded:
                    // this request can no longer be confirmed.
                    guard.waiters.retain(|waiter| waiter != &request_id);
                    return FlushVerdict::Stale;
                }
            }

            let now = Instant::now();
            if now >= deadline {
                guard.waiters.retain(|waiter| waiter != &request_id);
                guard.coordinator.expire(now);
                return FlushVerdict::TimedOut;
            }
            let (next, _) = self
                .wake
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next;
        }
    }

    fn record(&self, state: &mut CloseState, request_id: String, failed: bool) {
        // Recorded even before a waiter arrives: the renderer can answer faster
        // than `await_flush` starts. Keep this queue bounded for cancelled callers.
        const KEEP_ACKS: usize = 16;
        state.acks.push(AcceptedAck { request_id, failed });
        if state.acks.len() > KEEP_ACKS {
            state.acks.remove(0);
        }
        self.wake.notify_all();
    }
}

/// Emits the flush event for a switch-workspace / backup handshake.
pub fn begin_flush(
    state: &ShellState,
    host: &dyn ShellHost,
    reason: FlushReason,
) -> Result<FlushTicket, AppError> {
    let ticket = state.request_flush(
        reason,
        RequestId::next().as_str().to_owned(),
        Instant::now(),
    );
    host.emit(&ticket.event()?);
    Ok(ticket)
}

/// Blocks until `ticket` is acknowledged or its deadline passes.
///
/// `Ok(())` means the renderer confirmed the flush for exactly this request id.
/// A failed acknowledgement and a timeout are both `Err`, so A1 keeps the old
/// workspace and its handles instead of proceeding on a guess.
pub fn await_flush(state: &ShellState, ticket: &FlushTicket) -> Result<(), AppError> {
    match state.await_verdict(ticket) {
        FlushVerdict::Accepted => Ok(()),
        FlushVerdict::Failed => Err(flush_failed(ticket.reason())),
        FlushVerdict::TimedOut => Err(flush_timed_out(ticket.reason())),
        FlushVerdict::Stale => Err(flush_stale(ticket.reason())),
    }
}

impl From<crate::storage::FlushReason> for FlushReason {
    fn from(reason: crate::storage::FlushReason) -> Self {
        // Releasing a workspace leaves the app running. Only an OS close
        // request may use the Close ticket that calls close_main_window.
        match reason {
            crate::storage::FlushReason::Close | crate::storage::FlushReason::SwitchWorkspace => {
                Self::SwitchWorkspace
            }
        }
    }
}

/// Blocking `FlushPort` for A1: start the handshake, then wait for its
/// confirmation. `workspace.open` (switch) and `workspace.close` call this
/// before they drop handles.
pub struct ShellFlush {
    state: Arc<ShellState>,
    host: Arc<dyn ShellHost>,
}

impl ShellFlush {
    pub fn new(state: Arc<ShellState>, host: Arc<dyn ShellHost>) -> Self {
        Self { state, host }
    }
}

impl crate::storage::FlushPort for ShellFlush {
    fn confirm(&self, reason: crate::storage::FlushReason) -> Result<(), AppError> {
        let ticket = begin_flush(&self.state, self.host.as_ref(), reason.into())?;
        await_flush(&self.state, &ticket)
    }
}

fn flush_failed(reason: FlushReason) -> AppError {
    // Legacy parity: backup failures are `INVALID_ARGUMENT` with a message the
    // renderer tests for, and the renderer branches on both code and text.
    match reason {
        FlushReason::Backup => AppError::new(
            ErrorCode::InvalidArgument,
            "Unsaved changes: the renderer reported a failed backup flush",
        )
        .detail("reason", reason.as_str()),
        _ => AppError::new(
            ErrorCode::Interrupted,
            format!("The renderer reported a failed {} flush", reason.as_str()),
        )
        .detail("reason", reason.as_str()),
    }
}

fn flush_stale(reason: FlushReason) -> AppError {
    AppError::new(
        ErrorCode::Conflict,
        format!("The {} flush was superseded", reason.as_str()),
    )
    .detail("reason", reason.as_str())
}

fn flush_timed_out(reason: FlushReason) -> AppError {
    match reason {
        FlushReason::Backup => AppError::new(
            ErrorCode::InvalidArgument,
            "Unsaved changes: the backup flush did not complete in time",
        )
        .detail("reason", reason.as_str()),
        _ => AppError::new(
            ErrorCode::Interrupted,
            format!("The {} flush did not complete in time", reason.as_str()),
        )
        .detail("reason", reason.as_str()),
    }
}

/// Tauri adapter for `WindowEvent::CloseRequested`.
///
/// A0 wires this in `lib.rs` with `app.manage(Arc::new(ShellState::new()))` and
/// `app.on_window_event(|window, event| ...)`. The watchdog keeps the window
/// open on timeout: closing without a confirmed flush loses drafts.
pub fn handle_close_requested(window: &tauri::Window, api: &tauri::CloseRequestApi) {
    use tauri::{Emitter, Manager};

    let state = Arc::clone(&window.app_handle().state::<Arc<ShellState>>());
    match state.on_close_requested(Instant::now()) {
        CloseRequest::Allow => {}
        CloseRequest::Pending => api.prevent_close(),
        CloseRequest::AllowAfterTimeout => {
            // Nothing in this process is unsaved (preferences are written
            // atomically); only the renderer could still hold state.
            eprintln!(
                "researchos-native: closing after a refused or timed-out flush; unsaved renderer state may be lost"
            );
        }
        CloseRequest::Wait(ticket) => {
            api.prevent_close();
            match ticket.event() {
                Ok(event) => {
                    if let Err(error) = window.emit(&event.channel(), event.to_json()) {
                        eprintln!("researchos-native: failed to emit close flush request: {error}");
                    }
                }
                Err(error) => {
                    eprintln!("researchos-native: cannot build the close flush event: {error}");
                }
            }

            let deadline = ticket.deadline();
            std::thread::spawn(move || {
                let wait = deadline.saturating_duration_since(Instant::now()) + WATCHDOG_GRACE;
                std::thread::sleep(wait);
                if let Some(CloseVerdict::Refuse(refusal)) = state.expire_close(Instant::now()) {
                    eprintln!(
                        "researchos-native: close refused, flush did not finish ({refusal:?})"
                    );
                }
            });
        }
    }
}
