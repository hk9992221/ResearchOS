//! Translate only the explicitly supported plugin methods. Never dispatch an
//! arbitrary channel or take a window, user or workspace from plugin input.
use super::*;
use crate::contracts::{
    CancellationToken, CommandOutcome, Payload, RequestContext, RequestId, VerifiedWindow,
    WindowPolicy, MAIN_WINDOW_LABEL,
};
use crate::dispatch::DomainRegistry;
use serde_json::json;

fn invoke(
    registry: &DomainRegistry,
    ctx: &RequestContext,
    channel: &str,
    args: Value,
) -> Result<Value, AppError> {
    let handler = registry
        .get(channel)
        .ok_or_else(|| unavailable("domain service", channel))?;
    match handler.handle(ctx, channel, Payload::Value(args))? {
        CommandOutcome::Data(v) => Ok(v),
        CommandOutcome::Empty => Ok(Value::Null),
    }
}
fn selected(value: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| value.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}
impl RpcRouter {
    pub(super) fn invoke_domain(
        &self,
        registry: &DomainRegistry,
        workspace: &WorkspaceId,
        method: &str,
        map: &Map<String, Value>,
    ) -> Result<Value, AppError> {
        let ctx = RequestContext::new(
            VerifiedWindow::verify(MAIN_WINDOW_LABEL, &WindowPolicy::default())?,
            Some(workspace.clone()),
            RequestId::next(),
            CancellationToken::new(),
        );
        let run = |channel: &str, args: Value| invoke(registry, &ctx, channel, args);
        let mut input = Value::Object(map.clone());
        let db = |op: &str, v: &Value| {
            crate::knowledge::plugin_query(
                &self.store.session,
                self.deps.events.as_ref(),
                &ctx,
                op,
                v,
            )
        };
        let pid = input["projectId"].clone();
        let channel = match method {
            "relations.page" | "relations.list" | "relations.add" | "relations.remove" => {
                return db(method, &input)
            }
            "notes.list" => {
                if let Some(query) = map.get("query") {
                    input["q"] = query.clone()
                }
                "notes.list"
            }
            "notes.get"
            | "notes.create"
            | "notes.saveBody"
            | "ideas.list"
            | "ideas.get"
            | "ideas.create"
            | "experiments.get"
            | "experiments.list"
            | "experiments.runs.list"
            | "kanban.tasks.list"
            | "kanban.tasks.create"
            | "kanban.tasks.update"
            | "weekly.reports.list"
            | "search.query" => method,
            "notes.updateMeta" => {
                let note = input["noteId"].clone();
                let patch = selected(&input["patch"], &["title", "description"]);
                let tags = input["patch"].get("tags");
                if tags.is_some_and(|v| {
                    v.as_array().is_none_or(|names| {
                        names.len() > 50
                            || names.iter().any(|n| {
                                n.as_str()
                                    .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 64)
                            })
                    })
                }) {
                    return Err(invalid("invalid note tags", "tags"));
                }
                if patch != json!({}) || tags.is_none() {
                    let updated = run(
                        "notes.updateMeta",
                        json!({"projectId":pid,"noteId":note,"patch":patch}),
                    )?;
                    if tags.is_none() {
                        return Ok(updated);
                    }
                }
                if let Some(tags) = tags.filter(|v| v.as_array().is_some_and(|t| !t.is_empty())) {
                    run(
                        "notes.tags.add",
                        json!({"projectId":pid,"noteId":note,"tags":tags}),
                    )?;
                }
                return run("notes.get", json!({"projectId":pid,"noteId":note}));
            }
            "databases.get" => "notes.databases.get",
            "databases.create" => "notes.databases.create",
            "databases.list" => "notes.databases.list",
            "records.list" => "notes.databases.records.list",
            "records.create" => "notes.databases.records.create",
            "records.get" | "records.update" | "records.delete" => {
                let database = db("database_for_record", &input)?;
                input["databaseId"] = database;
                match method {
                    "records.update" => {
                        let patch = selected(&input, &["title", "values"]);
                        input = json!({"projectId":pid,"recordId":input["recordId"],"databaseId":input["databaseId"],"patch":patch});
                        "notes.databases.records.update"
                    }
                    "records.delete" => "notes.databases.records.delete",
                    _ => "notes.databases.records.get",
                }
            }
            "activity.list" => {
                let mut filter = selected(&input, &["eventTypes", "limit"]);
                if let Some(kind) = map.get("entityType") {
                    filter["entityTypes"] = json!([kind]);
                }
                input = json!({"projectId":pid,"filter":filter});
                "project.activity"
            }
            "ideas.update" => {
                let patch = selected(&input["patch"], &["title", "description"]);
                if let Some(status) = input["patch"].get("status") {
                    let mut change =
                        json!({"projectId":pid,"ideaId":input["ideaId"],"status":status});
                    if let Some(reason) = input["patch"].get("rejectionReason") {
                        change["rejectionReason"] = reason.clone();
                    }
                    let changed = run("ideas.changeStatus", change)?;
                    if patch == json!({}) {
                        return Ok(changed);
                    }
                }
                input["patch"] = patch;
                "ideas.update"
            }
            "evidence.create" => {
                let mut args = selected(&input, &["projectId", "ideaId", "content", "direction"]);
                args["source"] = json!({"type":input["sourceType"].as_str().unwrap_or("note"),"id":input["sourceId"]});
                input = args;
                "ideas.evidence.create"
            }
            "evidence.list" => "ideas.evidence.list",
            "ai.summarize" | "ai.complete" => {
                let summary = method == "ai.summarize";
                let prompt = text_field(map, if summary { "text" } else { "prompt" }, 100000)?;
                let field = if summary { "instruction" } else { "system" };
                let mut system = if map.contains_key(field) {
                    text_field(map, field, if summary { 1000 } else { 10000 })?
                } else {
                    String::new()
                };
                if summary {
                    system = format!("Summarize the supplied text. {system}")
                } else if input["jsonMode"] == true {
                    system.push_str("\nReturn only valid JSON.")
                }
                let mut messages = vec![];
                if !system.is_empty() {
                    messages.push(json!({"role":"system","content":system}))
                }
                messages.push(json!({"role":"user","content":prompt}));
                let mut request = json!({"role":"chat_main","messages":messages});
                if let Some(limit) = map.get("maxOutputTokens") {
                    if !matches!(limit.as_u64(), Some(1..=8192)) {
                        return Err(invalid("invalid token limit", "maxOutputTokens"));
                    }
                    request["maxOutputTokens"] = limit.clone();
                }
                if registry.get("ai.chat").is_none() {
                    return Err(AppError::new(
                        ErrorCode::AiUnavailable,
                        "AI gateway is not configured",
                    ));
                }
                let result = run("ai.chat", request)?;
                let name = result
                    .get("model")
                    .or_else(|| result.get("modelId"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return Ok(
                    json!({(if summary{"summary"}else{"text"}):result["content"],"model":name}),
                );
            }
            _ => return Err(unavailable("plugin domain", method)),
        };
        run(channel, input)
    }
}
