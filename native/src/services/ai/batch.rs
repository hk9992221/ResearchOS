//! One JSONL file per homogeneous set of requests. A workspace journal holds
//! remote IDs and unclaimed replies, never API keys or the request text.
use super::*;
use crate::storage::DbHandle;
use rusqlite::OptionalExtension;
use std::{sync::Arc, thread};

type Db = Arc<DbHandle>;

fn installed(db: &Db) -> Result<bool> {
    with(db, |c| {
        c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ai_batch_mode')", [], |r| r.get(0))
    })
}

pub(super) fn check_provider_edit(db: &Db, pid: &str) -> Result<()> {
    if installed(db)?
        && with(db, |c| {
            c.query_row(
        "SELECT EXISTS(SELECT 1 FROM ai_batch_job WHERE provider=? AND state NOT IN ('consumed','dismissed','failed'))",
        [pid],|r|r.get::<_,bool>(0))
        })?
    {
        return Err(conflict("请先处理该供应商的 Batch 任务"));
    }
    Ok(())
}

fn supports(p: &Value) -> bool {
    matches!(
        p["protocol"].as_str(),
        Some("openai_chat" | "openai_responses")
    )
}

pub(super) fn enabled(db: &Db, p: &Value, search: bool) -> Result<bool> {
    if !supports(p) || !installed(db)? {
        return Ok(false);
    }
    with(db, |c| {
        c.query_row(
            "SELECT EXISTS(SELECT 1 FROM ai_batch_mode WHERE provider=? AND base=? AND protocol=? AND (NOT ? OR include_search))",
            params![
                p["id"].as_str(),
                p["baseUrl"].as_str(),
                p["protocol"].as_str(),search
            ],
            |r| r.get(0),
        )
    })
}

pub(super) fn set(db: &Db, p: &Value, on: bool, search: bool) -> Result {
    if !supports(p) {
        return Err(invalid("此协议不支持 OpenAI Batch"));
    }
    let pid = required(p, "id")?;
    with(db, |c| {
        let tx = c.unchecked_transaction()?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS ai_batch_mode (
            provider TEXT PRIMARY KEY REFERENCES providers(id) ON DELETE CASCADE,
            base TEXT NOT NULL, protocol TEXT NOT NULL, include_search INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS ai_batch_job (
            id TEXT PRIMARY KEY, provider TEXT NOT NULL, base TEXT NOT NULL, protocol TEXT NOT NULL,
            model TEXT NOT NULL, endpoint TEXT NOT NULL, count INTEGER NOT NULL, fingerprint TEXT NOT NULL,
            remote TEXT, state TEXT NOT NULL, created TEXT NOT NULL, result TEXT, error TEXT,
            next_poll INTEGER NOT NULL DEFAULT 0);
            CREATE INDEX IF NOT EXISTS ai_batch_lookup ON ai_batch_job(fingerprint,state);")?;
        tx.execute("DELETE FROM ai_batch_mode WHERE provider=?", [pid])?;
        if on {
            tx.execute(
                "INSERT INTO ai_batch_mode VALUES(?,?,?,?)",
                params![pid, p["baseUrl"].as_str(), p["protocol"].as_str(), search],
            )?;
        }
        tx.commit()
    })?;
    Ok(json!({"enabled":on}))
}

pub(super) fn status(db: &Db) -> Result {
    if !installed(db)? {
        return Ok(json!({"enabled":[],"search":[],"jobs":[]}));
    }
    let modes=rows(db, "SELECT provider,include_search FROM ai_batch_mode m JOIN providers p ON p.id=m.provider AND p.base_url=m.base AND p.protocol=m.protocol", [], |r| Ok(json!([r.get::<_,String>(0)?,r.get::<_,bool>(1)?])))?;
    let on = modes.iter().map(|m| &m[0]).collect::<Vec<_>>();
    let search = modes
        .iter()
        .filter(|m| m[1] == true)
        .map(|m| &m[0])
        .collect::<Vec<_>>();
    let jobs = rows(
        db,
        "SELECT id,provider,model,count,state,created,remote,error FROM ai_batch_job
        WHERE state NOT IN ('consumed','dismissed') ORDER BY created DESC",
        [],
        |r| {
            let text = |n| r.get::<_, Option<String>>(n);
            Ok(
                json!({"id":text(0)?,"providerId":text(1)?,"model":text(2)?,"count":r.get::<_,i64>(3)?,
            "state":text(4)?,"createdAt":text(5)?,"remoteId":text(6)?,"error":text(7)?}),
            )
        },
    )?;
    Ok(json!({"enabled":on,"search":search,"jobs":jobs}))
}

fn token(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 256
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .ok_or_else(|| ai_error("无效的 Batch 文件或任务 ID"))
}

fn encode(path: &str, bodies: &[Value]) -> Result<Vec<u8>> {
    let mut lines = Vec::new();
    let mut count = 0;
    for (i, body) in bodies.iter().enumerate() {
        count += if path == "embeddings" {
            body["input"].as_array().map_or(1, Vec::len)
        } else {
            1
        };
        if count > 50_000 || body["model"] != bodies[0]["model"] {
            return Err(invalid("Batch 超出请求上限或模型不一致"));
        }
        let row = json!({"custom_id":format!("r{i}"),"method":"POST","url":format!("/v1/{path}"),"body":body});
        serde_json::to_writer(&mut lines, &row).map_err(internal)?;
        lines.push(b'\n');
        if lines.len() > 200_000_000 {
            return Err(invalid("Batch 输入文件超过 200 MB"));
        }
    }
    Ok(lines)
}

fn upload(p: &Value, lines: &[u8]) -> Result<String> {
    let boundary = format!("researchos-{}", id());
    let mut data = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"requests.jsonl\"\r\nContent-Type: application/jsonl\r\n\r\n").into_bytes();
    data.extend_from_slice(lines);
    data.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let reply = gateway::send(
        p,
        "files",
        Some(&data),
        &format!("multipart/form-data; boundary={boundary}"),
        1024 * 1024,
    )?;
    let file: Value =
        serde_json::from_slice(&reply).map_err(|_| ai_error("Batch 文件上传响应无效"))?;
    // Some compatible Files endpoints wrap the file object in data.
    let object = if file["id"].is_null() {
        &file["data"]
    } else {
        &file
    };
    Ok(token(&object["id"])?.to_owned())
}

fn read_file(p: &Value, file: &Value, slots: &mut [Value]) -> Result<()> {
    if file.is_null() {
        return Ok(());
    }
    let path = format!("files/{}/content", token(file)?);
    let data = gateway::send(p, &path, None, "application/json", 256 * 1024 * 1024)?;
    for line in data
        .split(|&b| b == b'\n')
        .filter(|v| !v.iter().all(u8::is_ascii_whitespace))
    {
        let row: Value =
            serde_json::from_slice(line).map_err(|_| ai_error("无法读取 Batch 输出 JSONL"))?;
        let slot = row["custom_id"]
            .as_str()
            .and_then(|s| s.strip_prefix('r'))
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|n| slots.get_mut(n))
            .filter(|v| v.is_null())
            .ok_or_else(|| ai_error("Batch 输出 ID 无效或重复"))?;
        let reply = &row["response"];
        *slot =
            if row["error"].is_null() && reply["status_code"] == 200 && reply["body"].is_object() {
                json!({"body":reply["body"]})
            } else {
                let code = row["error"]["code"]
                    .as_str()
                    .or(reply["body"]["error"]["code"].as_str())
                    .unwrap_or("request_failed");
                json!({"error":code.chars().take(100).collect::<String>()})
            };
    }
    Ok(())
}

fn poll(p: &Value, remote: &str, count: usize) -> Result<Option<Value>> {
    let response = gateway::request(p, &format!("batches/{remote}"), None)?;
    if response["id"] != remote {
        return Err(ai_error("Batch 响应 ID 不一致"));
    }
    match response["status"].as_str() {
        Some("validating" | "in_progress" | "finalizing" | "cancelling") => return Ok(None),
        Some("completed" | "expired" | "cancelled") => {}
        Some("failed") => {
            let code = response["errors"]["data"][0]["code"]
                .as_str()
                .unwrap_or("validation_failed");
            return Err(ai_error(&format!("Batch 失败 ({code})")));
        }
        _ => return Err(ai_error("Batch 状态无效")),
    }
    let mut slots = vec![Value::Null; count];
    read_file(p, &response["output_file_id"], &mut slots)?;
    read_file(p, &response["error_file_id"], &mut slots)?;
    if !slots.iter().any(|v| v["body"].is_object()) {
        let why = slots
            .first()
            .and_then(|v| v["error"].as_str())
            .or(response["status"].as_str())
            .unwrap_or("missing_output");
        return Err(ai_error(&format!("Batch 无可用结果 ({why})")));
    }
    Ok(Some(Value::Array(slots)))
}

fn fail(db: &Db, key: &str, state: &str, error: &AppError) -> Result<()> {
    with(db, |c| {
        c.execute("UPDATE ai_batch_job SET state=?,error=? WHERE id=? AND state IN ('submitting','running')",
        params![state,error.message(),key])
    })?;
    Ok(())
}

fn provider_for(db: &Db, key: &str) -> Result<Value> {
    with(db, |c| {
        c.query_row(
            &format!(
                "{PROVIDER_SQL} WHERE enabled=1 AND EXISTS (
        SELECT 1 FROM ai_batch_job j WHERE j.id=? AND providers.id=j.provider
        AND providers.base_url=j.base AND providers.protocol=j.protocol)"
            ),
            [key],
            provider_row,
        )
    })
    .map_err(|_| AppError::new(ErrorCode::SecretUnavailable, "请恢复原 Batch 供应商配置"))
}

// A short lease prevents duplicate downloads when reopening a workspace.
fn tick(db: &Db, key: &str) -> Result<()> {
    let Some((remote, count)) = with(db, |c| {
        c.query_row(
        "UPDATE ai_batch_job SET next_poll=unixepoch()+180 WHERE id=? AND state='running' AND next_poll<=unixepoch() RETURNING remote,count",
        [key], |r| Ok((r.get::<_,String>(0)?,r.get::<_,usize>(1)?))).optional()
    })?
    else {
        return Ok(());
    };
    let outcome = provider_for(db, key).and_then(|p| {
        if !(1..=50_000).contains(&count) {
            return Err(invalid("Batch 请求数无效"));
        }
        poll(&p, token(&json!(remote))?, count)
    });
    match outcome {
        Ok(Some(value)) => {
            let data = value.to_string();
            with(db, |c| {
                c.execute("UPDATE ai_batch_job SET state='ready',result=?,error=NULL WHERE id=? AND state='running'",params![data,key])
            })?;
        }
        Err(e)
            if e.code() != ErrorCode::ExternalUnavailable
                && e.code() != ErrorCode::SecretUnavailable
                && !matches!(
                    e.details()
                        .and_then(|d| d.get("httpStatus"))
                        .and_then(Value::as_u64),
                    Some(401 | 403 | 408 | 429 | 500..=599)
                ) =>
        {
            fail(db, key, "failed", &e)?
        }
        other => {
            let message = other.err().map(|e| e.message().to_owned());
            let delay = if message.is_some() { 60 } else { 20 };
            with(db, |c| {
                c.execute("UPDATE ai_batch_job SET next_poll=unixepoch()+?,error=? WHERE id=? AND state='running'",params![delay,message,key])
            })?;
        }
    }
    Ok(())
}

pub(crate) fn resume(s: &Arc<WorkspaceSession>) {
    let Some(workspace) = s.current() else { return };
    let session = Arc::downgrade(s);
    let Ok(db) = global(s) else { return };
    if !installed(&db).unwrap_or(false) {
        return;
    }
    let weak = Arc::downgrade(&db);
    let _ = thread::Builder::new()
        .name("batch-recovery".into())
        .spawn(move || {
            let Some(db) = weak.upgrade() else { return };
            let Ok(keys) = rows(
                &db,
                "SELECT id FROM ai_batch_job WHERE state='running'",
                [],
                |r| Ok(json!(r.get::<_, String>(0)?)),
            ) else {
                return;
            };
            drop(db);
            let mut pending = keys;
            while !pending.is_empty() {
                let Some(db) = weak.upgrade() else { return };
                pending.retain(|v| {
                    if !session
                        .upgrade()
                        .is_some_and(|s| s.ensure_generation(&workspace).is_ok())
                    {
                        return false;
                    }
                    let Some(key) = v.as_str() else { return false };
                    tick(&db, key).is_ok()
                        && with(&db, |c| {
                            c.query_row(
                                "SELECT state='running' FROM ai_batch_job WHERE id=?",
                                [key],
                                |r| r.get(0),
                            )
                        })
                        .unwrap_or(false)
                });
                drop(db);
                if !pending.is_empty() {
                    thread::sleep(Duration::from_secs(20));
                }
            }
        });
}

pub(super) fn dismiss(db: &Db, key: &str) -> Result {
    let (state, remote) = with(db, |c| {
        c.query_row(
            "SELECT state,remote FROM ai_batch_job WHERE id=?",
            [key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
    })?;
    if state == "running" {
        let p = provider_for(db, key)?;
        let remote = json!(remote);
        let path = format!("batches/{}/cancel", token(&remote)?);
        gateway::request(&p, &path, Some(json!({})))?;
    }
    let n = with(db, |c| {
        c.execute("UPDATE ai_batch_job SET state='dismissed',result=NULL WHERE id=? AND state=? AND (state!='submitting' OR unixepoch(created)<unixepoch()-300)",params![key,state])
    })?;
    if n == 0 {
        return Err(conflict("Batch 状态已变化或正在提交"));
    }
    Ok(json!({"dismissed":true}))
}

fn start(db: &Db, p: &Value, path: &str, bodies: &[Value]) -> Result<String> {
    let lines = encode(path, bodies)?;
    let fingerprint = crate::storage::sha256::hex_digest(
        json!([
            p["id"],
            p["protocol"],
            p["baseUrl"],
            crate::storage::sha256::hex_digest(&lines)
        ])
        .to_string()
        .as_bytes(),
    );
    let key = id();
    let old = with(db, |c| {
        let tx = c.unchecked_transaction()?;
        let existing=tx.query_row("SELECT id,state FROM ai_batch_job WHERE fingerprint=? AND state IN ('running','ready','unknown','submitting')",
            [&fingerprint],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
        if existing.is_none() {
            tx.execute("DELETE FROM ai_batch_job WHERE state IN ('consumed','dismissed') AND unixepoch(created)<unixepoch()-86400",[])?;
            tx.execute("INSERT INTO ai_batch_job(id,provider,base,protocol,model,endpoint,count,fingerprint,state,created) VALUES(?,?,?,?,?,?,?,?,'submitting',?)",
                params![key,p["id"].as_str(),p["baseUrl"].as_str(),p["protocol"].as_str(),bodies[0]["model"].as_str(),path,bodies.len(),fingerprint,now_timestamp()])?;
        }
        tx.commit()?;
        Ok(existing)
    })?;
    if let Some((k, state)) = old {
        return match state.as_str() {
            "unknown" | "submitting" => Err(conflict("Batch 尚未确认提交，请先在 AI 设置中核对")),
            _ => Ok(k),
        };
    }
    let input = upload(p, &lines).inspect_err(|e| {
        let _ = fail(db, &key, "failed", e);
    })?;
    let payload = json!({"input_file_id":input,"endpoint":format!("/v1/{path}"),"completion_window":"24h","metadata":{"researchos_id":key}});
    provider_for(db, &key).inspect_err(|e| {
        let _ = fail(db, &key, "failed", e);
    })?;
    let remote = gateway::request(p, "batches", Some(payload))
        .and_then(|v| Ok(token(&v["id"])?.to_owned()))
        .inspect_err(|e| {
            let status = e
                .details()
                .and_then(|d| d.get("httpStatus"))
                .and_then(Value::as_u64);
            let _ = fail(
                db,
                &key,
                if matches!(status, Some(400..=499)) {
                    "failed"
                } else {
                    "unknown"
                },
                e,
            );
        })?;
    with(db, |c| {
        c.execute(
            "UPDATE ai_batch_job SET state='running',remote=? WHERE id=?",
            params![remote, key],
        )
    })?;
    Ok(key)
}

pub(super) fn run(
    db: &Db,
    p: &Value,
    path: &str,
    bodies: &[Value],
    check: impl Fn() -> Result<()>,
) -> Result<Vec<Result>> {
    if bodies.is_empty() {
        return Ok(Vec::new());
    }
    check()?;
    let key = start(db, p, path, bodies)?;
    let mut next = Instant::now();
    loop {
        if let Err(err) = check() {
            if err.code() == ErrorCode::Interrupted {
                let _ = dismiss(db, &key);
            }
            return Err(err);
        }
        if Instant::now() >= next {
            tick(db, &key)?;
            next = Instant::now() + Duration::from_secs(20);
        }
        let (state, raw, err) = with(db, |c| {
            c.query_row(
                "SELECT state,result,error FROM ai_batch_job WHERE id=?",
                [&key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
        })?;
        match state.as_str() {
            "running" => thread::sleep(Duration::from_secs(2)),
            "ready" => {
                check()?;
                let slots: Vec<Value> =
                    serde_json::from_str(raw.as_deref().unwrap_or("")).map_err(internal)?;
                if slots.len() != bodies.len() {
                    return Err(ai_error("Batch 返回数量不匹配"));
                }
                let claimed = with(db, |c| {
                    c.execute("UPDATE ai_batch_job SET state='consumed',result=NULL WHERE id=? AND state='ready'",[&key])
                })?;
                if claimed == 0 {
                    return Err(conflict("Batch 结果已被取用或移除"));
                }
                return Ok(slots
                    .into_iter()
                    .map(|mut v| {
                        if v["body"].is_object() {
                            Ok(v["body"].take())
                        } else {
                            Err(AppError::new(
                                ErrorCode::AiOutputInvalid,
                                format!(
                                    "Batch 请求失败 ({})",
                                    v["error"].as_str().unwrap_or("missing_output")
                                ),
                            ))
                        }
                    })
                    .collect());
            }
            "dismissed" => return Err(AppError::new(ErrorCode::Interrupted, "Batch 已取消")),
            _ => return Err(ai_error(err.as_deref().unwrap_or("Batch 已结束"))),
        }
    }
}
