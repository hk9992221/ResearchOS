//! The knowledge domain's [`DomainHandler`]: one entry for eleven channels.

use std::sync::Arc;

use crate::contracts::context::RequestContext;
use crate::contracts::error::{AppError, ErrorCode};
use crate::contracts::payload::{CommandOutcome, Payload};
use crate::contracts::ports::EventPort;
use crate::dispatch::DomainHandler;
use crate::storage::WorkspaceSession;

use super::domain::{Args, Domain};
use super::{notes, project};

/// The pilot channels this module answers. Every one of them reads or writes
/// real workspace state; the rest of `project.*`/`notes.*`/`trash.*` stays
/// unregistered (and therefore `UNSUPPORTED`) on purpose.
pub const CHANNELS: &[&str] = &[
    "project.list",
    "project.get",
    "project.dashboard",
    "project.dashboardTasks",
    "project.activity",
    "notes.list",
    "notes.get",
    "notes.body.get",
    "notes.saveBody",
    "notes.history.list",
    "notes.history.get",
];

pub struct KnowledgeHandler {
    session: Arc<WorkspaceSession>,
    events: Arc<dyn EventPort>,
}

impl KnowledgeHandler {
    pub fn new(session: Arc<WorkspaceSession>, events: Arc<dyn EventPort>) -> Self {
        Self { session, events }
    }
}

impl DomainHandler for KnowledgeHandler {
    fn name(&self) -> &'static str {
        "knowledge"
    }

    fn channels(&self) -> &'static [&'static str] {
        CHANNELS
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        channel: &str,
        payload: Payload,
    ) -> Result<CommandOutcome, AppError> {
        // The workspace comes from the verified request context only; a payload
        // field named `workspace` is ignored like every other injected identity.
        let domain = Domain::attach(&self.session, self.events.as_ref(), ctx)?;
        let args = Args::new(&payload)?;
        let value = match channel {
            "project.list" => project::list(&domain, &args)?,
            "project.get" => project::get(&domain, &args)?,
            "project.dashboard" => project::dashboard(&domain, &args)?,
            "project.dashboardTasks" => project::dashboard_tasks(&domain, &args)?,
            "project.activity" => project::activity(&domain, &args)?,
            "notes.list" => notes::list(&domain, &args)?,
            "notes.get" => notes::get(&domain, &args)?,
            "notes.body.get" => notes::body(&domain, &args)?,
            "notes.saveBody" => notes::save_body(&domain, &args)?,
            "notes.history.list" => notes::history_list(&domain, &args)?,
            "notes.history.get" => notes::history_get(&domain, &args)?,
            other => {
                // The dispatcher only routes declared channels here; this arm
                // exists so a registry bug surfaces as a real error, not a panic.
                return Err(AppError::new(
                    ErrorCode::NotFound,
                    format!("knowledge does not serve {other}"),
                ));
            }
        };
        Ok(CommandOutcome::data(value))
    }
}
