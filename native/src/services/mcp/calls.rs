use super::*;
use crate::contracts::context::{
    CancellationToken, RequestId, VerifiedWindow, WindowPolicy, MAIN_WINDOW_LABEL,
};

pub(super) fn digest(v: &Value) -> String {
    fn canonical(v: &Value) -> String {
        match v {
            Value::Array(vs) => format!(
                "[{}]",
                vs.iter().map(canonical).collect::<Vec<_>>().join(",")
            ),
            Value::Object(map) => {
                let mut pairs: Vec<_> = map.iter().collect();
                pairs.sort_unstable_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
                format!(
                    "{{{}}}",
                    pairs
                        .into_iter()
                        .map(|(k, x)| format!("{}:{}", json!(k), canonical(x)))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            }
            _ => v.to_string(),
        }
    }
    crate::storage::sha256::hex_digest(canonical(v).as_bytes())
}
fn validate(t: &Value, a: &Value) -> Result<()> {
    static VALIDATORS: OnceLock<Mutex<HashMap<String, Arc<jsonschema::Validator>>>> =
        OnceLock::new();
    let name = required(t, "name")?;
    let validator = {
        let mut cache = lock(VALIDATORS.get_or_init(Mutex::default));
        if let Some(value) = cache.get(name) {
            value.clone()
        } else {
            let value = Arc::new(jsonschema::validator_for(&t["inputSchema"]).map_err(internal)?);
            cache.insert(name.to_string(), value.clone());
            value
        }
    };
    validator
        .validate(a)
        .map_err(|e| invalid("Invalid tool arguments").detail("field", e.instance_path.to_string()))
}
fn tool_error(e: AppError) -> Value {
    let mut body = json!(e.to_shape());
    body["error"] = body.clone();
    json!({"isError":true,"structuredContent":body,"content":[{"type":"text","text":format!("{}: {}",e.code().as_str(),e.message())}]})
}
fn ok(v: Value, replayed: bool) -> Value {
    let mut result =
        json!({"structuredContent":v,"content":[{"type":"text","text":v.to_string()}]});
    if replayed {
        result["_meta"] = json!({"replayed":true})
    }
    result
}
impl Host {
    pub(super) fn rpc(&self, g: &WorkspaceId, client: &str, request: &Value) -> Value {
        let id = &request["id"];
        let error = |code: i32, message: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}});
        if request["jsonrpc"] != "2.0"
            || !request["method"].is_string()
            || !(id.is_null() || id.is_string() || id.is_number())
        {
            return error(-32600, "Invalid Request");
        }
        let method = request["method"].as_str().unwrap_or_default();
        if request.get("id").is_none() {
            return if method.starts_with("notifications/") {
                Value::Null
            } else {
                error(-32600, "Missing request id")
            };
        }
        let params = &request["params"];
        let Ok(cfg) = Config::load(&self.session, g) else {
            return error(-32603, "Workspace closed");
        };
        if !(cfg.enabled && cfg.http) {
            return error(-32603, "MCP is disabled");
        }
        let result = match method {
            "initialize" => {
                let protocol = params["protocolVersion"]
                    .as_str()
                    .filter(|p| PROTOCOLS.contains(p))
                    .unwrap_or(PROTOCOLS[0]);
                json!({"protocolVersion":protocol,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"researchos","version":VERSION}})
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools":list(cfg.read,false)}),
            "tools/call" => self
                .call(g, client, &cfg, params)
                .unwrap_or_else(tool_error),
            _ => return error(-32601, "Method not found"),
        };
        json!({"jsonrpc":"2.0","id":id,"result":result})
    }
    fn limit(&self, client: &str, name: &str, read: bool) -> Result<()> {
        if matches!(
            name,
            "server_status" | "job_get" | "job_list" | "confirmation_get" | "confirmation_list"
        ) {
            return Ok(());
        }
        let (burst, rate) = if read { (30.0, 5.) } else { (10., 1.) };
        let mut buckets = lock(&self.limits);
        let (balance, last) = buckets
            .entry((client.to_string(), read))
            .or_insert((burst, Instant::now()));
        *balance = (*balance + last.elapsed().as_secs_f64() * rate).min(burst);
        *last = Instant::now();
        if *balance < 1. {
            return Err(
                AppError::new(ErrorCode::RateLimited, "Too many tool calls").detail(
                    "retry_after_ms",
                    ((1. - *balance) * 1000. / rate).ceil() as i64,
                ),
            );
        }
        *balance -= 1.;
        Ok(())
    }
    pub(super) fn check_project(
        &self,
        g: &WorkspaceId,
        name: &str,
        a: &Value,
        write: bool,
    ) -> Result<()> {
        let Some(pid) = a["project_id"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let state = with(&self.db(g)?, |c| {
            c.query_row("SELECT status FROM projects WHERE id=?1", [pid], |r| {
                r.get::<_, String>(0)
            })
        })?;
        if write
            && state == "archived"
            && !matches!(
                name,
                "project_unarchive" | "project_delete" | "project_export" | "paper_save_bibtex"
            )
        {
            return Err(AppError::new(
                ErrorCode::ArchivedReadOnly,
                "Project is archived",
            ));
        }
        Ok(())
    }
    fn call(&self, g: &WorkspaceId, client: &str, cfg: &Config, p: &Value) -> Result {
        let name = required(p, "name")?;
        let tool = catalog()
            .iter()
            .find(|t| t["name"] == name)
            .ok_or_else(|| missing("Unknown MCP tool"))?;
        let read = reads(tool);
        if cfg.read && !read {
            return Err(AppError::new(
                ErrorCode::AccessModeReadOnly,
                "MCP is read-only",
            ));
        }
        let mut a = p.get("arguments").cloned().unwrap_or_else(|| json!({}));
        if !a.is_object() {
            return Err(invalid("Expected tool arguments"));
        }
        if !read && a.get("idempotency_key").is_none() && p["_meta"]["idempotencyKey"].is_string() {
            a["idempotency_key"] = p["_meta"]["idempotencyKey"].clone()
        }
        validate(tool, &a)?;
        self.limit(client, name, read)?;
        self.check_project(g, name, &a, !read)?;
        if read {
            return Ok(ok(self.route(g, client, tool, &a)?, false));
        }
        let key = required(&a, "idempotency_key")?.to_owned();
        if let Some(m) = a.as_object_mut() {
            m.remove("idempotency_key");
        }
        let db = self.db(g)?;
        let hash = digest(&a);
        let now = now_timestamp();
        let old = with(&db, |c| {
            let tx = c.unchecked_transaction()?;
            tx.execute("DELETE FROM mcp_idempotency WHERE expires_at<=?1", [&now])?;
            let n=tx.execute("INSERT OR IGNORE INTO mcp_idempotency(client_id,key,tool,args_hash,state,created_at,expires_at) VALUES(?1,?2,?3,?4,'pending',?5,?6)",params![client,key,name,hash,now,timestamp(86400)])?;
            let value = if n == 1 {
                None
            } else {
                tx.query_row("SELECT tool,args_hash,state,result_json FROM mcp_idempotency WHERE client_id=?1 AND key=?2",params![client,key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?))).optional()?
            };
            tx.commit()?;
            Ok(value)
        })?;
        if let Some((tool, prior, state, data)) = old {
            if tool != name || hash != prior {
                return Err(conflict(
                    "Idempotency key already used for different arguments",
                ));
            }
            if state == "pending" {
                return Err(conflict("Request already in progress"));
            }
            return Ok(ok(parse(data), true));
        }
        let result = if tool["requiresConfirmation"] == true {
            self.request(g, client, tool, &a, &hash)
        } else {
            self.route(g, client, tool, &a)
        };
        match result {
            Ok(v) => {
                with(&db, |c| {
                    c.execute("UPDATE mcp_idempotency SET state='completed',result_json=?1 WHERE client_id=?2 AND key=?3 AND args_hash=?4 AND state='pending'",params![v.to_string(),client,key,hash])
                })?;
                Ok(ok(v, false))
            }
            Err(e) => {
                with(&db, |c| {
                    c.execute("DELETE FROM mcp_idempotency WHERE client_id=?1 AND key=?2 AND state='pending'",params![client,key])
                })?;
                Err(e)
            }
        }
    }
    /// Some desktop queries run synchronously. MCP gives these the same
    /// cancellable, durable job handles as background desktop operations.
    pub(super) fn defer(
        &self,
        g: &WorkspaceId,
        client: &str,
        tool: &Value,
        channel: &'static str,
        mut args: Value,
        transform: impl FnOnce(Value) -> Result + Send + 'static,
    ) -> Result {
        use crate::{
            contracts::{JobRequest, JobState},
            services::JobProgressPort,
        };
        let name = required(tool, "name")?;
        let handler = self
            .registry
            .get()
            .and_then(Weak::upgrade)
            .and_then(|reg| reg.get(channel).cloned())
            .ok_or_else(|| missing("Operation unavailable"))?;
        let ctx = RequestContext::new(
            VerifiedWindow::verify(MAIN_WINDOW_LABEL, &WindowPolicy::default())?,
            Some(g.clone()),
            RequestId::next(),
            CancellationToken::new(),
        )
        .with_mcp(client, name, reads(tool));
        let id = self.jobs.start(
            &ctx,
            JobRequest {
                kind: name.to_string(),
                payload: args.as_object().cloned().unwrap_or_default(),
            },
        )?;
        let key = id.as_str().to_owned();
        if channel == "experiments.series" {
            args["jobId"] = json!(key)
        }
        let jobs = self.jobs.clone();
        let session = self.session.clone();
        let generation = g.clone();
        let spawn = std::thread::Builder::new()
            .name(format!("mcp-{name}"))
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result {
                        jobs.report(&key, 5., "开始处理")?;
                        session
                            .ensure_generation(&generation)
                            .map_err(|e| to_app_error(&e))?;
                        let reply = handler.handle(&ctx, channel, Payload::Value(args))?;
                        jobs.report(&key, 85., "整理结果")?;
                        let value = match reply {
                            CommandOutcome::Data(v) => v,
                            CommandOutcome::Empty => Value::Null,
                        };
                        let result = transform(value)?;
                        session
                            .ensure_generation(&generation)
                            .map_err(|e| to_app_error(&e))?;
                        Ok(result)
                    }))
                    .unwrap_or_else(|_| Err(internal("Job failed unexpectedly")));
                match result {
                    Ok(value) => {
                        let _ = jobs.complete_with_result(&key, value);
                    }
                    Err(e) => {
                        let _ = jobs.complete(&key, JobState::Failed, Some(e));
                    }
                }
            });
        if let Err(e) = spawn {
            let error = internal(e);
            self.jobs
                .complete(id.as_str(), JobState::Failed, Some(error.clone()))?;
            return Err(error);
        }
        Ok(json!({"status":"job","job_id":id.as_str(),"poll_after_ms":500}))
    }
    pub(super) fn invoke(
        &self,
        g: &WorkspaceId,
        client: &str,
        tool: &str,
        channel: &'static str,
        args: Value,
    ) -> Result {
        self.session
            .ensure_generation(g)
            .map_err(|e| to_app_error(&e))?;
        let registry = self
            .registry
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| internal("Dispatcher shutting down"))?;
        let handler = registry.get(channel).ok_or_else(|| {
            AppError::new(
                ErrorCode::Unsupported,
                format!("Unavailable desktop operation {channel}"),
            )
        })?;
        let window = VerifiedWindow::verify(MAIN_WINDOW_LABEL, &WindowPolicy::default())?;
        let read = catalog()
            .iter()
            .find(|v| v["name"] == tool)
            .is_some_and(reads);
        let ctx = RequestContext::new(
            window,
            Some(g.clone()),
            RequestId::next(),
            CancellationToken::new(),
        )
        .with_mcp(client, tool, read);
        let payload = if args.is_null() {
            Payload::Absent
        } else {
            Payload::Value(args)
        };
        let result = handler.handle(&ctx, channel, payload)?;
        self.session
            .ensure_generation(g)
            .map_err(|e| to_app_error(&e))?;
        Ok(match result {
            CommandOutcome::Data(v) => v,
            CommandOutcome::Empty => Value::Null,
        })
    }
}
