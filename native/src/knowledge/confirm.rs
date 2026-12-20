//! Five-minute, one-use desktop confirmations, scoped to a workspace generation.
use super::domain::Domain;
use super::support::Result;
use crate::contracts::{AppError, ErrorCode, WorkspaceId};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
#[derive(Default)]
pub struct Tokens(Mutex<HashMap<String, Plan>>);
pub struct Plan {
    gen: WorkspaceId,
    kind: String,
    pub pid: String,
    pub impact: Value,
    issued: Instant,
}
impl Tokens {
    pub fn issue(&self, d: &Domain, kind: &str, pid: &str, impact: Value) -> String {
        let key = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let mut state = self.0.lock().unwrap_or_else(|v| v.into_inner());
        state.retain(|_, plan| plan.issued.elapsed() < Duration::from_secs(300));
        state.insert(
            key.clone(),
            Plan {
                gen: d.generation().clone(),
                kind: kind.into(),
                pid: pid.into(),
                impact,
                issued: Instant::now(),
            },
        );
        key
    }
    pub fn take(&self, d: &Domain, token: &str, kind: &str, pid: Option<&str>) -> Result<Plan> {
        let mut state = self.0.lock().unwrap_or_else(|v| v.into_inner());
        state.retain(|_, plan| plan.issued.elapsed() < Duration::from_secs(300));
        let plan = state.get(token).ok_or_else(|| {
            AppError::new(
                ErrorCode::UserConfirmationRequired,
                "confirmation is missing, expired or already used",
            )
        })?;
        if plan.gen != *d.generation() || plan.kind != kind || pid.is_some_and(|id| id != plan.pid)
        {
            return Err(mismatch());
        }
        state.remove(token).ok_or_else(mismatch)
    }
}
pub fn mismatch() -> AppError {
    AppError::new(
        ErrorCode::ConfirmationScopeMismatch,
        "confirmation scope has changed",
    )
}
