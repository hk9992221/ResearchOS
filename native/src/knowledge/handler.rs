//! Routes only the channels owned by this domain.
use super::domain::{Args, Domain};
use super::{
    confirm, context, database, files, lifecycle, metadata, notes, project, provenance, readiness,
    records, reports, sessions, trash,
};
use crate::contracts::{AppError, CommandOutcome, ErrorCode, EventPort, Payload, RequestContext};
use crate::dispatch::DomainHandler;
use crate::storage::WorkspaceSession;
use std::sync::Arc;
pub const CHANNELS: &[&str] = &[
    "notes.attachments.add",
    "notes.attachments.list",
    "notes.attachments.remove",
    "notes.body.get",
    "notes.create",
    "notes.databases.create",
    "notes.databases.delete",
    "notes.databases.fields.create",
    "notes.databases.fields.delete",
    "notes.databases.fields.list",
    "notes.databases.fields.reorder",
    "notes.databases.fields.update",
    "notes.databases.get",
    "notes.databases.list",
    "notes.databases.records.create",
    "notes.databases.records.delete",
    "notes.databases.records.get",
    "notes.databases.records.list",
    "notes.databases.records.reorder",
    "notes.databases.records.update",
    "notes.databases.update",
    "notes.delete",
    "notes.detach",
    "notes.get",
    "notes.history.get",
    "notes.history.list",
    "notes.linkedRecord",
    "notes.links.outbound",
    "notes.list",
    "notes.promote",
    "notes.reconcile.apply",
    "notes.reconcile.scan",
    "notes.restore",
    "notes.saveBody",
    "notes.tags.add",
    "notes.tags.list",
    "notes.tags.remove",
    "notes.updateMeta",
    "project.activity",
    "project.archive",
    "project.context",
    "project.create",
    "project.dashboard",
    "project.dashboardTasks",
    "project.delete.confirm",
    "project.delete.plan",
    "project.endSession",
    "project.get",
    "project.ideas.quickAdd",
    "project.list",
    "project.notes.quickAdd",
    "project.overview",
    "project.provenance",
    "project.readiness",
    "project.resources",
    "project.resume",
    "project.session",
    "project.stats",
    "project.taskSuggestions",
    "project.tasks.quickAdd",
    "project.unarchive",
    "project.update",
    "trash.empty.confirm",
    "trash.empty.plan",
    "trash.list",
    "trash.purge.confirm",
    "trash.purge.plan",
    "trash.restore",
];
pub struct KnowledgeHandler {
    session: Arc<WorkspaceSession>,
    events: Arc<dyn EventPort>,
    workflows: Arc<dyn DomainHandler>,
    jobs: Option<Arc<crate::services::JobTracker>>,
    tokens: confirm::Tokens,
}
impl KnowledgeHandler {
    pub fn new(session: Arc<WorkspaceSession>, events: Arc<dyn EventPort>) -> Self {
        let workflows = Arc::new(
            crate::workflows::WorkflowHandler::new(session.clone()).with_services(
                events.clone(),
                None,
                None,
            ),
        );
        Self {
            session,
            events,
            workflows,
            jobs: None,
            tokens: confirm::Tokens::default(),
        }
    }
    pub fn with_jobs(mut self, jobs: Arc<crate::services::JobTracker>) -> Self {
        self.jobs = Some(jobs);
        self
    }
    pub fn with_workflows(mut self, workflows: Arc<dyn DomainHandler>) -> Self {
        self.workflows = workflows;
        self
    }
    fn quick_add(
        &self,
        ctx: &RequestContext,
        domain: &Domain,
        args: &Args,
        channel: &str,
    ) -> Result<CommandOutcome, AppError> {
        let pid = args.required_str("projectId")?;
        domain.require_writable(&pid)?;
        let mut input = serde_json::json!({"projectId":pid,"title":args.required_str("title")?});
        let target = if channel == "project.tasks.quickAdd" {
            for key in ["column", "weekPlan"] {
                if let Some(s) = args.opt_str(key)? {
                    input[key] = s.into();
                }
            }
            "kanban.tasks.create"
        } else {
            "ideas.create"
        };
        self.workflows.handle(ctx, target, Payload::Value(input))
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
        ctx.check_cancelled()?;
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
            "project.tasks.quickAdd" | "project.ideas.quickAdd" => {
                return self.quick_add(ctx, &domain, &args, channel)
            }
            "project.notes.quickAdd"
            | "notes.create"
            | "notes.updateMeta"
            | "notes.tags.add"
            | "notes.tags.remove"
            | "notes.tags.list"
            | "notes.delete"
            | "notes.restore"
            | "notes.links.outbound" => metadata::handle(&domain, &args, channel)?,
            "trash.list"
            | "trash.restore"
            | "trash.empty.plan"
            | "trash.empty.confirm"
            | "trash.purge.plan"
            | "trash.purge.confirm" => trash::handle(&domain, &args, channel, &self.tokens)?,
            "project.create"
            | "project.update"
            | "project.archive"
            | "project.unarchive"
            | "project.delete.plan"
            | "project.delete.confirm"
            | "project.stats"
            | "project.session" => {
                lifecycle::handle(&domain, &args, channel, &self.tokens, self.jobs.as_deref())?
            }
            "notes.attachments.add"
            | "notes.attachments.list"
            | "notes.attachments.remove"
            | "notes.reconcile.scan"
            | "notes.reconcile.apply" => files::handle(&domain, &args, channel)?,
            "notes.databases.create"
            | "notes.databases.list"
            | "notes.databases.get"
            | "notes.databases.update"
            | "notes.databases.delete"
            | "notes.databases.fields.create"
            | "notes.databases.fields.list"
            | "notes.databases.fields.update"
            | "notes.databases.fields.delete"
            | "notes.databases.fields.reorder" => database::handle(&domain, &args, channel)?,
            "notes.promote"
            | "notes.linkedRecord"
            | "notes.detach"
            | "notes.databases.records.list"
            | "notes.databases.records.create"
            | "notes.databases.records.update"
            | "notes.databases.records.delete"
            | "notes.databases.records.get"
            | "notes.databases.records.reorder" => records::handle(&domain, &args, channel)?,
            "project.resources" | "project.overview" => reports::handle(&domain, &args, channel)?,
            "project.resume" | "project.endSession" => sessions::handle(&domain, &args, channel)?,
            "project.readiness" | "project.taskSuggestions" => {
                readiness::handle(&domain, &args, channel)?
            }
            "project.context" => context::handle(&domain, &args, channel)?,
            "project.provenance" => provenance::handle(&domain, &args, channel)?,
            other => {
                return Err(AppError::new(
                    ErrorCode::NotFound,
                    format!("knowledge does not serve {other}"),
                ))
            }
        };
        Ok(CommandOutcome::data(value))
    }
}
