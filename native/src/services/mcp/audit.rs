use super::*;
const CONF:&str="SELECT id,tool,title,summary,note,impact_json,project_id,client_id,state,created_at,expires_at,resolved_at,resolved_by,result_json,error_code,trace_id FROM mcp_confirmation";
const JOB:&str="SELECT id,tool,project_id,client_id,state,progress,stage,read_only,params_json,result_json,error_json,created_at,started_at,finished_at,trace_id FROM mcp_job";
fn confirmation(r: &Row<'_>) -> rusqlite::Result<Value> {
    let text = |n| r.get::<_, Option<String>>(n);
    Ok(
        json!({"id":text(0)?,"tool":text(1)?,"title":text(2)?,"summary":text(3)?,"note":text(4)?,"impact":parse(text(5)?),"projectId":text(6)?,"clientId":text(7)?,"state":text(8)?,"createdAt":text(9)?,"expiresAt":text(10)?,"resolvedAt":text(11)?,"resolvedBy":text(12)?,"result":parse(text(13)?),"errorCode":text(14)?,"traceId":text(15)?}),
    )
}
fn list_rows(
    db: &Arc<DbHandle>,
    query: &str,
    a: &Value,
    client: Option<&str>,
    map: fn(&Row<'_>) -> rusqlite::Result<Value>,
) -> Result {
    let limit = a
        .get("limit")
        .map_or(Some(50), |v| v.as_i64().filter(|n| (1..=200).contains(n)))
        .ok_or_else(|| invalid("Invalid limit"))?;
    let state = a.get("state").map(|_| required(a, "state")).transpose()?;
    let states = if query == JOB {
        &["queued", "running", "succeeded", "failed", "cancelled"][..]
    } else {
        &[
            "requested",
            "approved",
            "executing",
            "executed",
            "failed",
            "denied",
            "expired",
            "cancelled",
        ][..]
    };
    if state.is_some_and(|v| !states.contains(&v)) {
        return Err(invalid("Invalid state"));
    }
    let project = a
        .get("projectId")
        .map(|_| required(a, "projectId"))
        .transpose()?;
    Ok(Value::Array(rows(db,&format!("{query} WHERE (?1 IS NULL OR client_id=?1) AND (?2 IS NULL OR project_id=?2) AND (?3 IS NULL OR state=?3) ORDER BY created_at DESC,id DESC LIMIT ?4"),params![client,project,state,limit],map)?))
}
fn scrub(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(scrub).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .filter_map(|(k, v)| {
                    let key = k.to_ascii_lowercase();
                    if [
                        "token",
                        "secret",
                        "password",
                        "recovery",
                        "access_key",
                        "accesskey",
                        "api_key",
                        "apikey",
                        "credential",
                        "authorization",
                    ]
                    .iter()
                    .any(|p| key.contains(p))
                    {
                        return None;
                    }
                    Some((k.clone(), scrub(v)))
                })
                .collect(),
        ),
        _ => v.clone(),
    }
}
impl Host {
    pub(super) fn days(&self) -> i64 {
        self.session
            .current()
            .and_then(|g| setting(&self.session, &g, "mcp.retention_days").ok())
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
            .filter(|d| (1..=3650).contains(d))
            .unwrap_or(30)
    }
    pub(super) fn recover(&self, g: &WorkspaceId) -> Result<()> {
        let cutoff = timestamp(-86400 * self.days());
        let stamp = now_timestamp();
        with(&self.db(g)?, |c| {
            let tx = c.unchecked_transaction()?;
            tx.execute("UPDATE mcp_job SET state='failed',finished_at=?1,error_json=?2 WHERE state IN ('running','queued') AND client_id<>'desktop'",params![stamp,json!({"code":"INTERRUPTED","message":"Workspace was closed"}).to_string()])?;
            tx.execute("UPDATE mcp_confirmation SET state='failed',error_code='INTERRUPTED',resolved_at=?1 WHERE state IN ('executing','approved') OR (state='requested' AND tool LIKE 'backup_%')",[&stamp])?;
            tx.execute("UPDATE mcp_confirmation SET state='expired',resolved_at=?1 WHERE state='requested' AND expires_at<=?1",[&stamp])?;
            tx.execute("DELETE FROM mcp_confirmation WHERE resolved_at<?1 AND state NOT IN ('requested','executing','approved')",[&cutoff])?;
            tx.execute("DELETE FROM mcp_job WHERE finished_at<?1 AND state IN ('succeeded','failed','cancelled')",[&cutoff])?;
            tx.execute("DELETE FROM mcp_idempotency WHERE expires_at<=?1", [&stamp])?;
            tx.commit()
        })
    }
    pub(super) fn jobs(
        &self,
        g: &WorkspaceId,
        key: &str,
        a: &Value,
        client: Option<&str>,
    ) -> Result {
        let db = self.db(g)?;
        if key == "mcp.jobs.list" {
            return list_rows(&db, JOB, a, client, super::super::commands::job_row);
        }
        let id = required(a, "id")?;
        let get = || {
            with(&db, |c| {
                c.query_row(
                    &format!("{JOB} WHERE id=?1 AND (?2 IS NULL OR client_id=?2)"),
                    params![id, client],
                    super::super::commands::job_row,
                )
            })
        };
        let row = get()?;
        if key.ends_with(".cancel") {
            if !matches!(row["state"].as_str(), Some("running" | "queued")) {
                return Err(conflict("Job has already finished"));
            }
            self.jobs.cancel(id)?;
            return get();
        }
        Ok(row)
    }
    fn expire(&self, db: &Arc<DbHandle>) -> Result<()> {
        let now = now_timestamp();
        with(db, |c| {
            c.execute("UPDATE mcp_confirmation SET state='expired',resolved_at=?1 WHERE state='requested' AND expires_at<=?1",[&now])
        })?;
        lock(&self.pending).retain(|_, (_, _, expiry)| expiry.as_str() > now.as_str());
        Ok(())
    }
    fn publish(&self) {
        event(self.events.as_ref(), "mcp.confirmations.changed", json!({}));
        if let Ok(status) = self.status() {
            event(
                self.events.as_ref(),
                "mcp.status.changed",
                json!({"status":status}),
            )
        }
    }
    pub(super) fn request(
        &self,
        g: &WorkspaceId,
        client: &str,
        tool: &Value,
        a: &Value,
        hash: &str,
    ) -> Result {
        let db = self.db(g)?;
        self.expire(&db)?;
        let handle = id();
        let name = required(tool, "name")?;
        let ttl = setting(&self.session, g, "mcp.confirmation_ttl_seconds")?
            .as_i64()
            .filter(|n| (60..=86400).contains(n))
            .unwrap_or(900);
        let expires = timestamp(ttl);
        let safe = scrub(a);
        let sensitive = &safe != a || name.starts_with("backup_");
        let impact = self.preview(g, client, name, a, &safe)?;
        if name == "paper_sync_apply" && impact["changed"] == false {
            return Ok(impact);
        }
        if name == "trash_empty" && a["dry_run"] == true {
            return Ok(
                json!({"status":"dry_run","counts":impact["counts"],"oldest_deleted_at":impact["oldest_deleted_at"]}),
            );
        }
        if a["dry_run"] == true {
            return Ok(json!({"status":"dry_run","project_id":a["project_id"],"impact":impact}));
        }
        let title = required(tool, "title")?;
        let summary = required(tool, "description")?;
        if sensitive {
            let mut cache = lock(&self.pending);
            if cache.len() >= 128 {
                return Err(AppError::new(
                    ErrorCode::LimitExceeded,
                    "Too many pending requests",
                ));
            }
            cache.insert(handle.clone(), (g.clone(), a.clone(), expires.clone()));
        }
        let project = a["project_id"]
            .as_str()
            .or_else(|| impact["project_id"].as_str());
        let inserted = with(&db, |c| {
            c.execute("INSERT INTO mcp_confirmation(id,tool,args_json,args_hash,title,summary,impact_json,project_id,client_id,state,created_at,expires_at,trace_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'requested',?10,?11,?12)",params![handle,name,safe.to_string(),hash,title,summary,impact.to_string(),project,client,now_timestamp(),expires,id()])
        });
        if let Err(e) = inserted {
            lock(&self.pending).remove(&handle);
            return Err(e);
        }
        self.publish();
        Ok(
            json!({"status":"pending","poll_after_ms":2000,"requires_in_app":true,"confirmation_id":handle,"expires_at":expires,"title":title,"summary":summary,"impact":impact,"project_id":project}),
        )
    }
    pub(super) fn confirmations(
        &self,
        g: &WorkspaceId,
        key: &str,
        a: &Value,
        client: Option<&str>,
    ) -> Result {
        let db = self.db(g)?;
        self.expire(&db)?;
        if key == "mcp.confirmations.list" {
            return list_rows(&db, CONF, a, client, confirmation);
        }
        let id = required(a, "id")?;
        let one = || {
            with(&db, |c| {
                c.query_row(
                    &format!("{CONF} WHERE id=?1 AND (?2 IS NULL OR client_id=?2)"),
                    params![id, client],
                    confirmation,
                )
            })
        };
        let row = one()?;
        if key == "mcp.confirmations.get" {
            return Ok(row);
        }
        if client.is_some() && key != "mcp.confirmations.cancel" {
            return Err(AppError::new(
                ErrorCode::Forbidden,
                "Desktop approval required",
            ));
        }
        let next = match key {
            "mcp.confirmations.approve" => "executing",
            "mcp.confirmations.reject" => "denied",
            "mcp.confirmations.cancel" => "cancelled",
            _ => return Err(invalid("Invalid confirmation action")),
        };
        let note = a
            .get("note")
            .map_or(Some(""), Value::as_str)
            .filter(|s| s.chars().count() <= 2000)
            .ok_or_else(|| invalid("Invalid approval note"))?;
        let actor = client.unwrap_or("user");
        let count = with(&db, |c| {
            c.execute("UPDATE mcp_confirmation SET state=?1,note=?2,resolved_at=?3,resolved_by=?4 WHERE id=?5 AND state='requested' AND expires_at>?3 AND (?6 IS NULL OR client_id=?6)",params![next,note,now_timestamp(),actor,id,client])
        })?;
        if count != 1 {
            return Err(conflict("Confirmation has expired or been resolved"));
        }
        let memory = lock(&self.pending).remove(id);
        if next == "executing" {
            let run = || -> Result {
                let (raw, hash) = with(&db, |c| {
                    c.query_row(
                        "SELECT args_json,args_hash FROM mcp_confirmation WHERE id=?1",
                        [id],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                })?;
                let args = memory
                    .filter(|(generation, _, _)| generation == g)
                    .map_or_else(|| parse(Some(raw)), |(_, v, _)| v);
                let tool = required(&row, "tool")?;
                let owner = required(&row, "clientId")?;
                if calls::digest(&args) != hash {
                    return Err(AppError::new(
                        ErrorCode::ConfirmationScopeMismatch,
                        "Request arguments have changed or expired",
                    ));
                }
                if Config::load(&self.session, g)?.read {
                    return Err(AppError::new(
                        ErrorCode::AccessModeReadOnly,
                        "Read-only MCP mode",
                    ));
                }
                if owner != "local"
                    && !with(&db, |c| {
                        c.query_row(
                            "SELECT EXISTS(SELECT 1 FROM mcp_client WHERE id=?1 AND enabled=1)",
                            [owner],
                            |r| r.get::<_, bool>(0),
                        )
                    })?
                {
                    return Err(AppError::new(ErrorCode::Forbidden, "MCP client revoked"));
                }
                let def = catalog()
                    .iter()
                    .find(|v| v["name"] == tool && v["requiresConfirmation"] == true)
                    .ok_or_else(|| invalid("Unknown confirmation tool"))?;
                self.check_project(g, tool, &args, true)?;
                self.approve(g, owner, def, &args, &row["impact"], &scrub(&args))
            };
            let (state, data, code) = match run() {
                Ok(v) => ("executed", Some(scrub(&v).to_string()), None),
                Err(e) => ("failed", None, Some(e.code().as_str())),
            };
            with(&db, |c| {
                c.execute("UPDATE mcp_confirmation SET state=?1,result_json=?2,error_code=?3 WHERE id=?4 AND state='executing'",params![state,data,code,id])
            })?;
        }
        self.publish();
        one()
    }
}
