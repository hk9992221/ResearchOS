//! Model configuration and invocation use the same workspace database. Role
//! resolution is deliberately per call so edits take effect without reopening.
use super::{
    credentials::{provider_key_ref, secrets},
    db::*,
    now_timestamp,
};
use crate::{
    contracts::{AppError, CommandOutcome, ErrorCode},
    storage::WorkspaceSession,
};
use rusqlite::{params, Row};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
mod batch;
mod gateway;
pub(crate) use batch::resume;
pub use gateway::{chat, embed, rerank};
pub(crate) use gateway::{chat_now, index_embeddings, ChatModel};
fn ai_error(message: &str) -> AppError {
    AppError::new(ErrorCode::AiUnavailable, message)
}
fn capabilities(protocol: &str) -> Result {
    match protocol {
        "openai_chat" => Ok(json!(["chat", "embedding", "rerank"])),
        "openai_responses" | "gemini" => Ok(json!(["chat", "embedding"])),
        "anthropic" => Ok(json!(["chat"])),
        _ => Err(invalid("Unknown provider protocol")),
    }
}
fn capability(role: &str) -> Result<&'static str> {
    match role {
        "chat_main" => Ok("chat"),
        "embedding" => Ok("embedding"),
        "rerank" => Ok("rerank"),
        _ => Err(invalid("Unknown model role")),
    }
}
fn local(url: &str) -> Result<bool> {
    let parsed = url::Url::parse(url).map_err(|_| invalid("Invalid provider URL"))?;
    let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(parsed.scheme() == "https" || loopback && parsed.scheme() == "http")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.host().is_none()
    {
        return Err(invalid(
            "Use HTTPS or a local HTTP endpoint without embedded credentials",
        ));
    }
    Ok(loopback)
}
fn provider_row(r: &Row<'_>) -> rusqlite::Result<Value> {
    let text = |n| r.get::<_, Option<String>>(n);
    Ok(
        json!({"id":text(0)?,"name":text(1)?,"protocol":text(2)?,"baseUrl":text(3)?,"hasKey":!text(4)?.unwrap_or_default().is_empty(),"enabled":r.get::<_,bool>(5)?,
    "createdAt":text(6)?,"updatedAt":text(7)?,"lastTestedAt":text(8)?,"lastTestOk":r.get::<_,Option<bool>>(9)?,"lastTestLatencyMs":r.get::<_,Option<i64>>(10)?,"lastTestModelCount":r.get::<_,Option<i64>>(11)?,
    "lastTestError":text(12)?,"modelsFetchedAt":text(13)?,"modelsError":text(14)?}),
    )
}
const PROVIDER_SQL:&str="SELECT id,name,protocol,base_url,api_key_ref,enabled,created_at,updated_at,last_tested_at,last_test_ok,last_test_latency_ms,last_test_model_count,last_test_error,models_fetched_at,models_fetch_error FROM providers";
fn provider(s: &WorkspaceSession, id: &str) -> Result {
    with(&global(s)?, |c| {
        c.query_row(&format!("{PROVIDER_SQL} WHERE id=?1"), [id], provider_row)
    })
}
fn openai(protocol: &str) -> bool {
    matches!(protocol, "openai_chat" | "openai_responses")
}

// A pasted operation URL identifies the same API root. Never strip a tenant
// prefix or allow credentials to follow a different host, port or scheme.
fn provider_base(value: &str, protocol: &str) -> Result<String> {
    local(value)?;
    let mut url = url::Url::parse(value).map_err(|_| invalid("Invalid provider URL"))?;
    if openai(protocol) {
        let path = url.path().trim_end_matches('/');
        for suffix in [
            "/chat/completions",
            "/responses",
            "/embeddings",
            "/embedding",
            "/rerank",
            "/models",
        ] {
            if let Some(base) = path.strip_suffix(suffix).filter(|b| b.ends_with("/v1")) {
                let base = base.to_owned();
                url.set_path(&base);
                break;
            }
        }
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn save_provider(s: &WorkspaceSession, req: &Value, create: bool) -> Result {
    let provider_id = if create {
        id()
    } else {
        required(req, "providerId")?.to_string()
    };
    let db = global(s)?;
    let patch = &req[if create { "provider" } else { "patch" }];
    let fields = patch
        .as_object()
        .ok_or_else(|| invalid("Expected provider fields"))?;
    for (key, v) in fields {
        match key.as_str() {
            "enabled" if v.is_boolean() => {}
            "clearKey" if !create && v.is_boolean() => {}
            "apiKey" | "name" | "protocol" | "baseUrl" if v.is_string() => {}
            _ => return Err(invalid("Invalid provider field")),
        }
    }
    let mut data = if create {
        json!({"enabled":true})
    } else {
        provider(s, &provider_id)?
    };
    let previous_url = data["baseUrl"].as_str().unwrap_or_default().to_owned();
    let previous_protocol = data["protocol"].as_str().unwrap_or_default().to_owned();
    for key in ["name", "protocol", "baseUrl", "enabled"] {
        if let Some(v) = patch.get(key) {
            data[key] = v.clone()
        }
    }
    let name = required(&data, "name")?;
    let protocol = required(&data, "protocol")?;
    let caps = capabilities(protocol)?;
    let base = provider_base(required(&data, "baseUrl")?, protocol)?;
    let changed = !create && (previous_url != base || previous_protocol != protocol);
    let reauthorize = changed
        && (provider_base(&previous_url, &previous_protocol)
            .ok()
            .as_ref()
            != Some(&base)
            || previous_protocol != protocol && !(openai(&previous_protocol) && openai(protocol)));
    if changed {
        batch::check_provider_edit(&db, &provider_id)?;
    }
    let is_local = local(&base)?;
    let enabled = data["enabled"]
        .as_bool()
        .ok_or_else(|| invalid("Expected enabled flag"))?;
    let new = patch["apiKey"]
        .as_str()
        .map(str::trim)
        .filter(|k| !k.is_empty());
    let clear = patch["clearKey"] == true;
    let prior = data["hasKey"] == true;
    if prior && reauthorize && !clear && new.is_none() {
        return Err(
            invalid("服务地址或鉴权方式已变更，请重新输入 API Key").detail("field", "apiKey")
        );
    }
    if clear && new.is_some() {
        return Err(invalid("Cannot set and clear a key together"));
    }
    let has_key = new.is_some() || prior && !clear;
    if enabled && !is_local && !has_key {
        return Err(invalid("Provide a key before enabling a remote model"));
    }
    let entry = provider_key_ref(&provider_id)?;
    let stamp = now_timestamp();
    let old = if prior && (clear || new.is_some()) {
        secrets().get(&entry)?
    } else {
        None
    };
    if let Some(k) = new {
        secrets().set(&entry, k)?;
    } else if clear && prior {
        secrets().delete(&entry)?;
    }
    let saved = with(&db, |c| {
        let tx = c.unchecked_transaction()?;
        let reference = if has_key { entry.account.as_str() } else { "" };
        if create {
            tx.execute("INSERT INTO providers(id,name,protocol,base_url,api_key_ref,enabled,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?7)",params![provider_id,name,protocol,base,reference,enabled,stamp])?;
        } else {
            tx.execute("UPDATE providers SET name=?2,protocol=?3,base_url=?4,api_key_ref=?5,enabled=?6,updated_at=?7,last_test_ok=NULL,last_test_error=NULL WHERE id=?1",params![provider_id,name,protocol,base,reference,enabled,stamp])?;
            if changed && !reauthorize {
                tx.execute(
                    "UPDATE provider_models SET capabilities=?2 WHERE provider_id=?1",
                    params![provider_id, caps.to_string()],
                )?;
            }
            if reauthorize {
                tx.execute(
                    "DELETE FROM provider_models WHERE provider_id=?1",
                    [&provider_id],
                )?;
            }
        }
        tx.commit()
    });
    if let Err(e) = saved {
        if let Some(v) = old {
            secrets().set(&entry, &v)?
        } else if new.is_some() {
            secrets().delete(&entry)?;
        }
        return Err(e);
    }
    provider(s, &provider_id)
}
fn model_row(r: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"providerId":r.get::<_,String>(0)?,"modelId":r.get::<_,String>(1)?,"displayName":r.get::<_,String>(2)?,
      "capabilities":parse(r.get(3)?),"source":if r.get::<_,String>(4)?=="manual"{"manual"}else{"upstream"},"available":r.get::<_,bool>(5)?,"lastSeenAt":r.get::<_,String>(6)?}),
    )
}
fn models(s: &WorkspaceSession, pid: &str) -> Result<Vec<Value>> {
    rows(&global(s)?,"SELECT provider_id,model_id,display_name,capabilities,source,available,last_seen_at FROM provider_models WHERE provider_id=?1 ORDER BY display_name,model_id",[pid],model_row)
}
fn role_row(r: &Row<'_>) -> rusqlite::Result<Value> {
    let role: String = r.get(0)?;
    let cap = capability(&role).unwrap_or("chat");
    let problem = if !r.get::<_, bool>(5)? {
        Some("provider_disabled")
    } else if !r.get::<_, Option<bool>>(6)?.unwrap_or(false) {
        Some("model_unavailable")
    } else if !parse(r.get(7)?)
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == cap))
    {
        Some("capability_missing")
    } else {
        None
    };
    Ok(
        json!({"role":role,"requiredCapability":cap,"assignment":{"role":role,"providerId":r.get::<_,String>(1)?,"modelId":r.get::<_,String>(2)?,"updatedAt":r.get::<_,String>(3)?},
        "providerName":r.get::<_,String>(4)?,"problem":problem,"resolved":problem.is_none()}),
    )
}
const ROLES: [&str; 3] = ["chat_main", "embedding", "rerank"];
fn roles(s: &WorkspaceSession) -> Result<Vec<Value>> {
    let existing=rows(&global(s)?,"SELECT r.role,r.provider_id,r.model_id,r.updated_at,p.name,p.enabled,m.available,m.capabilities FROM role_assignments r JOIN providers p ON p.id=r.provider_id LEFT JOIN provider_models m ON m.provider_id=r.provider_id AND m.model_id=r.model_id",[],role_row)?;
    Ok(ROLES.iter().map(|&name|existing.iter().find(|v|v["role"]==name).cloned().unwrap_or_else(||json!({"role":name,"requiredCapability":capability(name).unwrap_or("chat"),"assignment":null,"providerName":null,"resolved":false,"problem":"role_unassigned"}))).collect())
}
fn resolve(s: &WorkspaceSession, role: &str) -> Result<(Value, String)> {
    capability(role)?;
    let row = roles(s)?
        .into_iter()
        .find(|v| v["role"] == role && v["resolved"] == true)
        .ok_or_else(|| ai_error("No available model for this role"))?;
    let p = provider(s, required(&row["assignment"], "providerId")?)?;
    Ok((p, required(&row["assignment"], "modelId")?.to_string()))
}
fn profile(p: &Value, model: &str) -> Value {
    json!({"providerId":p["id"],"providerName":p["name"],"protocol":p["protocol"],"modelId":model})
}
pub fn availability(s: &WorkspaceSession) -> Result {
    let mut profiles = serde_json::Map::new();
    let mut missing = Vec::new();
    for role in ROLES {
        if let Ok((p, m)) = resolve(s, role) {
            let mut info = profile(&p, &m);
            if role == "embedding" {
                let fingerprint = crate::storage::sha256::hex_digest(
                    format!(
                        "researchos/embedding-profile/v1|{}|{m}",
                        required(&p, "id")?
                    )
                    .as_bytes(),
                );
                info["profileId"] = json!(fingerprint);
                info["dim"] = Value::Null;
            }
            profiles.insert(role.to_string(), info);
        } else {
            missing.push(role)
        }
    }
    let chat = profiles.contains_key("chat_main");
    let rerank = profiles.contains_key("rerank");
    Ok(
        json!({"available":chat,"chat":chat,"embedding":profiles.contains_key("embedding"),"rerank":rerank,
      "rerankReason":if rerank{None}else{Some("rerank_unavailable")},"missingRoles":missing,"reason":if chat{None}else{Some("role_unassigned")},"chatProfile":profiles.get("chat_main"),"embeddingProfile":profiles.get("embedding"),"probe":null}),
    )
}

fn secret(s: &WorkspaceSession, cmd: &str, input: &Value) -> Result {
    let pid = required(input, "providerId")?;
    let entry = provider_key_ref(pid)?;
    let store = secrets();
    let found = provider(s, pid);
    if cmd != "ai.secrets.status" {
        let info = found.as_ref().map_err(|e| e.clone())?;
        let mut patch = json!({});
        if cmd == "ai.secrets.set" {
            patch["apiKey"] = json!(required(input, "apiKey")?);
        } else {
            patch["clearKey"] = json!(true);
            if !local(required(info, "baseUrl")?)? {
                patch["enabled"] = json!(false)
            }
        }
        save_provider(s, &json!({"providerId":pid,"patch":patch}), false)?;
    } else if found.is_err() || found.as_ref().is_ok_and(|r| r["hasKey"] != true) {
        return Ok(
            json!({"ref":entry.account,"available":false,"store":if found.is_ok(){"keyring"}else{"unavailable"}}),
        );
    }
    match store.get(&entry) {
        Ok(key) => Ok(json!({"ref":entry.account,"available":key.is_some(),"store":"keyring"})),
        Err(err) if err.code() == ErrorCode::SecretUnavailable => {
            Ok(json!({"ref":entry.account,"available":false,"store":"unavailable"}))
        }
        Err(e) => Err(e),
    }
}
fn probe(s: &WorkspaceSession, role: &str) -> Result {
    let start = Instant::now();
    let mut info = json!({"role":role,"checkedAt":now_timestamp(),"providerId":null,"providerName":null,"protocol":null,"modelId":null,"errorKind":null,"message":null});
    let check = resolve(s, role).and_then(|(p, m)| {
        for (k, v) in profile(&p, &m).as_object().unwrap() {
            info[k] = v.clone()
        }
        match role {
            "embedding" => embed(s, &["ok".into()]).map(|_| ()),
            "rerank" => rerank(s, "ok", &["ok".into()]).map(|_| ()),
            _ => chat_now(
                s,
                &json!({"messages":[{"role":"user","content":"Reply OK"}],"maxOutputTokens":16}),
            )
            .map(|_| ()),
        }
    });
    info["latencyMs"] = json!(start.elapsed().as_millis());
    info["ok"] = json!(check.is_ok());
    if let Err(e) = check {
        info["errorKind"] = json!(if info["providerId"].is_null() {
            "role_unassigned"
        } else if e.code() == ErrorCode::SecretUnavailable {
            "secret_unavailable"
        } else {
            "network"
        });
        info["message"] = json!(e.message());
    }
    Ok(info)
}
fn output_row(row: &Row<'_>) -> rusqlite::Result<Value> {
    let string = |i| row.get::<_, Option<String>>(i);
    let mut refs = parse(string(10)?);
    if let Some(items) = refs.as_array_mut() {
        for item in items {
            if let Some(m) = item.as_object_mut() {
                for (a, b) in [("entity_type", "entityType"), ("entity_id", "entityId")] {
                    if let Some(v) = m.remove(a) {
                        m.insert(b.into(), v);
                    }
                }
            }
        }
    }
    Ok(
        json!({"id":string(0)?,"taskKind":string(1)?,"entityType":string(2)?,"entityId":string(3)?,"status":string(4)?,"contentMd":string(5)?,"providerId":string(6)?,"providerName":string(7)?,"protocol":string(8)?,"modelId":string(9)?,"sourceRefs":refs,"parameters":parse(string(11)?),"usage":parse(string(12)?),"humanEdited":row.get::<_,bool>(13)?,"createdAt":string(14)?,"confirmedAt":string(15)?,"promptVersion":string(16)?}),
    )
}
fn outputs(s: &WorkspaceSession, cmd: &str, req: &Value) -> Result {
    let pid = required(req, "projectId")?;
    let db = project(s, pid, !matches!(cmd, "ai.outputs.get" | "ai.outputs.list"))?;
    let select="SELECT id,task_kind,entity_type,entity_id,status,content_md,provider_id,provider_name,protocol,model_id,source_refs,parameters,usage,human_edited,created_at,confirmed_at,prompt_version FROM ai_outputs";
    if cmd == "ai.outputs.list" {
        let mut items=rows(&db,&format!("{select} WHERE (?1 IS NULL OR entity_type=?1) AND (?2 IS NULL OR entity_id=?2) AND (?3 IS NULL OR task_kind=?3) AND (?4 IS NULL OR status=?4) ORDER BY created_at DESC,id DESC"),
            params![req["entityType"].as_str(),req["entityId"].as_str(),req["taskKind"].as_str(),req["status"].as_str()],output_row)?;
        let total = items.len();
        let offset = req["offset"].as_u64().unwrap_or(0) as usize;
        let limit = req["limit"].as_u64().unwrap_or(50).min(500) as usize;
        let page: Vec<_> = items
            .drain(..)
            .skip(offset)
            .take(limit)
            .map(|mut row| {
                row["projectId"] = json!(pid);
                row
            })
            .collect();
        return Ok(json!({"items":page,"total":total}));
    }
    let id = required(req, "outputId")?;
    let stamp = now_timestamp();
    if cmd == "ai.outputs.discard" {
        let n = with(&db, |c| {
            c.execute(
                "DELETE FROM ai_outputs WHERE id=?1 AND status='draft'",
                [id],
            )
        })?;
        if n == 0 {
            return Err(conflict("Only existing drafts can be discarded"));
        }
        return Ok(json!({"discarded":true,"at":stamp}));
    }
    if matches!(cmd, "ai.outputs.update" | "ai.outputs.confirm") {
        if cmd.ends_with("update") {
            required(req, "contentMd")?;
        }
        let confirm = cmd.ends_with("confirm");
        let n = with(&db, |c| {
            c.execute("UPDATE ai_outputs SET content_md=COALESCE(?2,content_md),human_edited=CASE WHEN ?2 IS NULL OR ?2=content_md THEN human_edited ELSE 1 END,status=CASE WHEN ?3 THEN 'confirmed' ELSE status END,confirmed_at=CASE WHEN ?3 THEN ?4 ELSE NULL END WHERE id=?1 AND status='draft'",params![id,req["contentMd"].as_str(),confirm,stamp])
        })?;
        if n != 1 {
            return Err(conflict("Output was already resolved"));
        }
    }
    let mut out = with(&db, |c| {
        c.query_row(&format!("{select} WHERE id=?1"), [id], output_row)
    })?;
    out["projectId"] = json!(pid);
    Ok(out)
}
pub(super) fn command(s: &WorkspaceSession, cmd: &str, r: &Value) -> Result<CommandOutcome> {
    let data = CommandOutcome::Data;
    let allowed: &[&str] = match cmd {
        "ai.availability" => &["refresh"],
        "ai.batch.status" => &[],
        "ai.batch.set" => &["providerId", "enabled", "includeSearch"],
        "ai.batch.dismiss" => &["id"],
        "ai.chat" => &["role", "messages", "temperature", "maxOutputTokens"],
        "ai.probe" | "ai.roles.clear" => &["role"],
        "ai.providers.create" => &["provider"],
        "ai.providers.update" => &["providerId", "patch"],
        "ai.providers.list" | "ai.roles.list" => &[],
        "ai.providers.delete"
        | "ai.providers.test"
        | "ai.secrets.status"
        | "ai.secrets.delete"
        | "ai.models.refresh" => &["providerId"],
        "ai.secrets.set" => &["providerId", "apiKey"],
        "ai.models.addManual" => &["providerId", "modelId", "displayName"],
        "ai.models.list" => &["providerId", "capability", "includeUnavailable"],
        "ai.models.remove" => &["providerId", "modelId"],
        "ai.roles.set" => &["role", "providerId", "modelId"],
        "ai.outputs.confirm" | "ai.outputs.update" => &["projectId", "outputId", "contentMd"],
        "ai.outputs.get" | "ai.outputs.discard" => &["projectId", "outputId"],
        "ai.outputs.list" => &[
            "projectId",
            "entityType",
            "entityId",
            "taskKind",
            "status",
            "limit",
            "offset",
        ],
        _ => return Err(invalid("Unexpected AI command")),
    };
    if !r.is_null()
        && !r
            .as_object()
            .is_some_and(|map| map.keys().all(|key| allowed.contains(&key.as_str())))
    {
        return Err(invalid("Unexpected AI arguments"));
    }
    for k in ["includeUnavailable", "refresh", "includeSearch"] {
        if r.get(k).is_some_and(|v| !v.is_boolean()) {
            return Err(invalid("Expected boolean"));
        }
    }
    if cmd.starts_with("ai.secrets.") {
        return secret(s, cmd, r).map(data);
    }
    if cmd.starts_with("ai.outputs.") {
        return outputs(s, cmd, r).map(data);
    }
    let db = global(s)?;
    let stamp = now_timestamp();
    let pid = || required(r, "providerId");
    let model = || required(r, "modelId");
    let role = || required(r, "role");
    let result = match cmd {
        "ai.batch.status" => batch::status(&db)?,
        "ai.batch.set" => batch::set(
            &db,
            &provider(s, pid()?)?,
            r["enabled"]
                .as_bool()
                .ok_or_else(|| invalid("Expected enabled flag"))?,
            r["includeSearch"] == true,
        )?,
        "ai.batch.dismiss" => batch::dismiss(&db, required(r, "id")?)?,
        "ai.providers.create" | "ai.providers.update" => {
            save_provider(s, r, cmd.ends_with("create"))?
        }
        "ai.providers.list" => Value::Array(rows(
            &db,
            &format!("{PROVIDER_SQL} ORDER BY created_at,id"),
            [],
            provider_row,
        )?),
        "ai.providers.delete" => {
            let id = pid()?;
            let p = provider(s, id)?;
            batch::check_provider_edit(&db, id)?;
            let removed = with(&db, |c| {
                c.execute("DELETE FROM providers WHERE id=?1", [id])
            })?;
            if p["hasKey"] == true {
                secrets().delete(&provider_key_ref(id)?)?;
            }
            json!({"deleted":removed!=0})
        }
        "ai.providers.test" => {
            let id = pid()?;
            let p = provider(s, id)?;
            let started = Instant::now();
            let res = gateway::list(&p);
            let count = res.as_ref().map_or(0, Vec::len);
            let elapsed = started.elapsed().as_millis() as i64;
            let err = res.as_ref().err().map(|e| e.message());
            with(&db, |c| {
                c.execute("UPDATE providers SET last_tested_at=?2,last_test_ok=?3,last_test_latency_ms=?4,last_test_model_count=?5,last_test_error=?6 WHERE id=?1",params![id,stamp,res.is_ok(),elapsed,count,err])
            })?;
            json!({"ok":res.is_ok(),"latencyMs":elapsed,"testedAt":stamp,"modelCount":count,"errorKind":err.map(|_|"network"),"error":err})
        }
        "ai.models.list" => {
            let mut values = models(s, pid()?)?;
            values.retain(|row| {
                (row["available"] == true || r["includeUnavailable"] == true)
                    && (r["capability"].is_null()
                        || row["capabilities"]
                            .as_array()
                            .is_some_and(|a| a.contains(&r["capability"])))
            });
            json!(values)
        }
        "ai.models.addManual" => {
            let (id, model) = (pid()?, model()?);
            let p = provider(s, id)?;
            let caps = capabilities(required(&p, "protocol")?)?;
            with(&db, |c| {
                c.execute("INSERT INTO provider_models(provider_id,model_id,display_name,capabilities,source,available,first_seen_at,last_seen_at) VALUES(?1,?2,?3,?4,'manual',1,?5,?5) ON CONFLICT(provider_id,model_id) DO UPDATE SET source='manual',display_name=excluded.display_name,available=1,last_seen_at=excluded.last_seen_at",params![id,model,r["displayName"].as_str().unwrap_or(model),caps.to_string(),stamp])
            })?;
            return Ok(CommandOutcome::Empty);
        }
        "ai.models.remove" => {
            let (id, model) = (pid()?, model()?);
            let n = with(&db, |c| {
                c.execute("DELETE FROM provider_models WHERE provider_id=?1 AND model_id=?2 AND source='manual' AND NOT EXISTS(SELECT 1 FROM role_assignments WHERE provider_id=?1 AND model_id=?2)",params![id,model])
            })?;
            if n == 0 {
                return Err(conflict("Only an unassigned manual model can be removed"));
            }
            return Ok(CommandOutcome::Empty);
        }
        "ai.models.refresh" => {
            let id = pid()?;
            let p = provider(s, id)?;
            let upstream = gateway::list(&p)?;
            let caps = capabilities(required(&p, "protocol")?)?.to_string();
            let (added, removed) = with(&db, |c| {
                let tx = c.unchecked_transaction()?;
                let mut added = 0;
                let old=tx.query_row("SELECT count(*) FROM provider_models WHERE provider_id=?1 AND source='listed' AND available=1",[id],|r|r.get::<_,i64>(0))?;
                tx.execute("UPDATE provider_models SET available=0 WHERE provider_id=?1 AND source='listed'",[id])?;
                for (key, name) in &upstream {
                    let n=tx.execute("INSERT OR IGNORE INTO provider_models(provider_id,model_id,display_name,capabilities,source,first_seen_at,last_seen_at) VALUES(?1,?2,?3,?4,'listed',?5,?5)",params![id,key,name,caps,stamp])?;
                    added += n as i64;
                    tx.execute("UPDATE provider_models SET available=1,last_seen_at=?3,display_name=?4 WHERE provider_id=?1 AND model_id=?2 AND source='listed'",params![id,key,stamp,name])?;
                }
                let seen=tx.query_row("SELECT count(*) FROM provider_models WHERE provider_id=?1 AND source='listed' AND available=1",[id],|r|r.get::<_,i64>(0))?;
                tx.execute(
                    "UPDATE providers SET models_fetched_at=?2,models_fetch_error=NULL WHERE id=?1",
                    params![id, stamp],
                )?;
                tx.commit()?;
                Ok((added, (old + added - seen).max(0)))
            })?;
            json!({"providerId":id,"added":added,"markedUnavailable":removed,"total":upstream.len(),"fetchedAt":stamp,"warning":null})
        }
        "ai.roles.list" => json!(roles(s)?),
        "ai.roles.clear" => {
            let name = role()?;
            capability(name)?;
            with(&db, |c| {
                c.execute("DELETE FROM role_assignments WHERE role=?1", [name])
            })?;
            return Ok(CommandOutcome::Empty);
        }
        "ai.roles.set" => {
            let (name, id, m) = (role()?, pid()?, model()?);
            let cap = capability(name)?;
            let p = provider(s, id)?;
            if p["enabled"] != true
                || !models(s, id)?.iter().any(|v| {
                    v["modelId"] == m
                        && v["available"] == true
                        && v["capabilities"]
                            .as_array()
                            .is_some_and(|arr| arr.iter().any(|v| v == cap))
                })
            {
                return Err(ai_error(
                    "This provider or model cannot serve the selected role",
                ));
            }
            let previous = resolve(s, name).ok();
            with(&db, |c| {
                c.execute("INSERT INTO role_assignments(role,provider_id,model_id,updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(role) DO UPDATE SET provider_id=excluded.provider_id,model_id=excluded.model_id,updated_at=excluded.updated_at",params![name,id,m,stamp])
            })?;
            json!({"assignment":{"role":name,"providerId":id,"modelId":m,"updatedAt":stamp},"reindexRequired":name=="embedding"&&!previous.is_some_and(|(p,k)|p["id"]==id&&k==m)})
        }
        "ai.availability" => availability(s)?,
        "ai.probe" => probe(s, r["role"].as_str().unwrap_or("chat_main"))?,
        "ai.chat" => chat(s, r)?,
        _ => return Err(missing("Unknown AI command")),
    };
    Ok(data(result))
}
