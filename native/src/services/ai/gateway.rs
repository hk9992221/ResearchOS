use super::*;
fn net_error(_: ureq::Error) -> AppError {
    AppError::new(
        ErrorCode::ExternalUnavailable,
        "Could not reach model endpoint",
    )
    .detail("kind", "network")
}
pub(super) fn request(p: &Value, path: &str, payload: Option<Value>) -> Result {
    let data = payload.map(|body| body.to_string());
    let bytes = send(
        p,
        path,
        data.as_deref().map(str::as_bytes),
        "application/json",
        32 * 1024 * 1024,
    )?;
    serde_json::from_slice(&bytes)
        .map_err(|_| AppError::new(ErrorCode::AiOutputInvalid, "Model response was not JSON"))
}

pub(super) fn send(
    p: &Value,
    path: &str,
    payload: Option<&[u8]>,
    content_type: &str,
    limit: u64,
) -> Result<Vec<u8>> {
    let protocol = required(p, "protocol")?;
    let url = required(p, "baseUrl")?;
    let loopback = local(url)?;
    if std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() && !loopback {
        return Err(ai_error(
            "Only local model servers are allowed in an isolated run",
        ));
    }
    let secret = if p["hasKey"] == true {
        secrets().get(&provider_key_ref(required(p, "id")?)?)?
    } else {
        None
    };
    if !loopback && secret.is_none() {
        return Err(AppError::new(
            ErrorCode::SecretUnavailable,
            "Model key is not available",
        ));
    }
    let mut headers = vec![
        ("Accept", "*/*".to_owned()),
        ("Content-Type", content_type.to_owned()),
    ];
    if protocol == "anthropic" {
        headers.push(("anthropic-version", "2023-06-01".to_owned()))
    }
    if let Some(key) = secret {
        headers.push(match protocol {
            "gemini" => ("x-goog-api-key", key),
            "anthropic" => ("x-api-key", key),
            _ => ("Authorization", format!("Bearer {key}")),
        })
    }
    let endpoint = format!("{url}/{path}");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(120)))
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = if let Some(body) = payload {
        let mut post = agent.post(&endpoint);
        for (key, value) in headers {
            post = post.header(key, value)
        }
        post.send(body)
    } else {
        let mut get = agent.get(&endpoint);
        for (key, value) in headers {
            get = get.header(key, value)
        }
        get.call()
    }
    .map_err(net_error)?;
    if !response.status().is_success() {
        let n = response.status().as_u16();
        let kind = match n {
            401 | 403 => "auth",
            429 => "rate_limited",
            404 => "model_not_found",
            400..=499 => "invalid_request",
            _ => "server_error",
        };
        return Err(ai_error(&format!("Model server returned HTTP {n}"))
            .detail("kind", kind)
            .detail("httpStatus", n));
    }
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(net_error)
}
pub(super) fn list(p: &Value) -> Result<Vec<(String, String)>> {
    let data = request(p, "models", None)?;
    let rows = data["data"]
        .as_array()
        .or_else(|| data["models"].as_array())
        .ok_or_else(|| ai_error("Model catalog is missing"))?;
    let mut models = Vec::new();
    for item in rows {
        let Some(id) = item["id"].as_str().or_else(|| item["name"].as_str()) else {
            continue;
        };
        let id = id.strip_prefix("models/").unwrap_or(id);
        if !id.is_empty() {
            models.push((
                id.to_owned(),
                item["displayName"]
                    .as_str()
                    .or_else(|| item["display_name"].as_str())
                    .unwrap_or(id)
                    .to_owned(),
            ))
        }
    }
    Ok(models)
}
fn model_path(model: &str, method: &str) -> Result<String> {
    if !model
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        return Err(invalid("Invalid Gemini model name"));
    }
    Ok(format!("models/{model}:{method}"))
}
pub fn chat(s: &WorkspaceSession, args: &Value) -> Result {
    let role = args["role"].as_str().unwrap_or("chat_main");
    if role != "chat_main" {
        return Err(invalid("Expected a chat model"));
    }
    let workspace = current(s)?;
    ChatModel::current(s)?
        .many(std::slice::from_ref(args), || {
            s.ensure_generation(&workspace)
                .map_err(|e| crate::storage::session::to_app_error(&e))
        })?
        .remove(0)
}

pub(crate) fn chat_now(s: &WorkspaceSession, args: &Value) -> Result {
    let mut model = ChatModel::current(s)?;
    model.batch = None;
    model.chat(args)
}

/// Pin the provider, model and delivery mode before dispatch.
pub(crate) struct ChatModel {
    batch: Option<std::sync::Arc<crate::storage::DbHandle>>,
    provider: Value,
    model: String,
}

impl ChatModel {
    pub(crate) fn current(s: &WorkspaceSession) -> Result<Self> {
        let db = global(s)?;
        let (provider, model) = resolve(s, "chat_main")?;
        let batch = batch::enabled(&db, &provider, false)?.then_some(db);
        Ok(Self {
            provider,
            model,
            batch,
        })
    }

    pub(crate) fn for_search(s: &WorkspaceSession) -> Result<Self> {
        let mut model = Self::current(s)?;
        if let Some(db) = &model.batch {
            if !batch::enabled(db, &model.provider, true)? {
                model.batch = None;
            }
        }
        Ok(model)
    }

    pub(crate) fn label(&self) -> String {
        format!(
            "{} · {}",
            self.provider["name"].as_str().unwrap_or_default(),
            self.model
        )
    }

    pub(crate) fn fingerprint(&self) -> String {
        let binding = json!([
            profile(&self.provider, &self.model),
            self.provider["baseUrl"]
        ]);
        crate::storage::sha256::hex_digest(binding.to_string().as_bytes())
    }

    pub(crate) fn chat(self, args: &Value) -> Result {
        self.many(std::slice::from_ref(args), || Ok(()))?.remove(0)
    }

    pub(crate) fn is_batch(&self) -> bool {
        self.batch.is_some()
    }

    pub(crate) fn many(
        &self,
        requests: &[Value],
        check: impl Fn() -> Result<()>,
    ) -> Result<Vec<Result>> {
        let p = &self.provider;
        let m = &self.model;
        if requests.is_empty() {
            return Ok(vec![]);
        }
        let Some(db) = &self.batch else {
            return Ok(requests
                .iter()
                .map(|args| {
                    check()?;
                    let (path, body) = chat_body(p, m, args)?;
                    chat_reply(p, m, request(p, &path, Some(body))?)
                })
                .collect());
        };
        let mut bodies = Vec::with_capacity(requests.len());
        let mut path = String::new();
        for args in requests {
            let (endpoint, body) = chat_body(p, m, args)?;
            path = endpoint;
            bodies.push(body);
        }
        let replies = batch::run(db, p, &path, &bodies, check)?;
        Ok(replies
            .into_iter()
            .map(|item| item.and_then(|raw| chat_reply(p, m, raw)))
            .collect())
    }
}

fn chat_body(p: &Value, m: &str, args: &Value) -> Result<(String, Value)> {
    let messages = args["messages"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| invalid("Expected chat messages"))?;
    if !messages.iter().all(|msg| {
        matches!(msg["role"].as_str(), Some("system" | "user" | "assistant"))
            && msg["content"].is_string()
    }) {
        return Err(invalid("Invalid message"));
    }
    let system = messages
        .iter()
        .filter(|v| v["role"] == "system")
        .filter_map(|v| v["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let actual: Vec<_> = messages.iter().filter(|v| v["role"] != "system").collect();
    let protocol = required(p, "protocol")?;
    let (path, mut body) = match protocol {
        "anthropic" => (
            "messages".into(),
            json!({"model":m,"system":system,"messages":actual,"max_tokens":args["maxOutputTokens"].as_u64().unwrap_or(4096)}),
        ),
        "openai_responses" => ("responses".into(), json!({"model":m,"input":messages})),
        "gemini" => {
            let contents:Vec<_>=actual.iter().map(|v|json!({"role":if v["role"]=="assistant"{"model"}else{"user"},"parts":[{"text":v["content"]}]})).collect();
            let mut data = json!({"contents":contents,"generationConfig":{}});
            if !system.is_empty() {
                data["systemInstruction"] = json!({"parts":[{"text":system}]})
            }
            (model_path(m, "generateContent")?, data)
        }
        _ => (
            "chat/completions".into(),
            json!({"model":m,"messages":messages}),
        ),
    };
    if let Some(t) = args["temperature"].as_f64() {
        if protocol == "gemini" {
            body["generationConfig"]["temperature"] = json!(t)
        } else {
            body["temperature"] = json!(t)
        }
    }
    if let Some(n) = args["maxOutputTokens"].as_u64() {
        match protocol {
            "gemini" => body["generationConfig"]["maxOutputTokens"] = json!(n),
            "openai_responses" => body["max_output_tokens"] = json!(n),
            _ => body["max_tokens"] = json!(n),
        }
    }
    Ok((path, body))
}
fn chat_reply(p: &Value, m: &str, raw: Value) -> Result {
    let protocol = required(p, "protocol")?;
    let choice = &raw["choices"][0];
    let gem = &raw["candidates"][0];
    let join_text = |v: &Value| -> String {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["text"].as_str())
            .collect::<Vec<_>>()
            .join("")
    };
    let (text, reason) = match protocol {
        "gemini" => (join_text(&gem["content"]["parts"]), &gem["finishReason"]),
        "anthropic" => (join_text(&raw["content"]), &raw["stop_reason"]),
        "openai_responses" => (
            raw["output_text"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| {
                    raw["output"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|v| join_text(&v["content"]))
                        .collect()
                }),
            &raw["status"],
        ),
        _ => (
            choice["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            &choice["finish_reason"],
        ),
    };
    if text.is_empty() {
        return Err(AppError::new(
            ErrorCode::AiOutputInvalid,
            "Missing response text",
        ));
    }
    let usage = &raw["usage"];
    let tokens = &raw["usageMetadata"];
    let mut answer = profile(p, m);
    answer["content"] = json!(text);
    answer["finishReason"] = reason.clone();
    answer["attempts"] = json!(1);
    answer["streamed"] = json!(false);
    answer["usage"] = json!({"inputTokens":usage["prompt_tokens"].as_u64().or(usage["input_tokens"].as_u64()).or(tokens["promptTokenCount"].as_u64()).unwrap_or(0),
        "outputTokens":usage["completion_tokens"].as_u64().or(usage["output_tokens"].as_u64()).or(tokens["candidatesTokenCount"].as_u64()).unwrap_or(0)});
    Ok(answer)
}
pub fn embed(s: &WorkspaceSession, input: &[String]) -> Result<Vec<Vec<f32>>> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let (p, m) = resolve(s, "embedding")?;
    let gem = p["protocol"] == "gemini";
    let result = if gem {
        let batch: Vec<_> = input
            .iter()
            .map(|v| json!({"model":format!("models/{m}"),"content":{"parts":[{"text":v}]}}))
            .collect();
        request(
            &p,
            &model_path(&m, "batchEmbedContents")?,
            Some(json!({"requests":batch})),
        )?
    } else {
        request(&p, "embeddings", Some(json!({"model":m,"input":input})))?
    };
    embedding_reply(result, gem, input.len())
}

pub(crate) fn index_embeddings(
    s: &WorkspaceSession,
    inputs: &[String],
    search: bool,
    check: impl Fn() -> Result<()>,
) -> Result<Vec<Vec<f32>>> {
    if inputs.is_empty() {
        return Ok(vec![]);
    }
    let db = global(s)?;
    let (p, m) = resolve(s, "embedding")?;
    let mut vectors = Vec::with_capacity(inputs.len());
    if batch::enabled(&db, &p, search)? {
        // Limit each output file as embedding replies can be much larger than their input.
        for segment in inputs.chunks(1024) {
            let bodies = segment
                .chunks(32)
                .map(|group| json!({"model":m,"input":group}))
                .collect::<Vec<_>>();
            for (reply, group) in batch::run(&db, &p, "embeddings", &bodies, &check)?
                .into_iter()
                .zip(segment.chunks(32))
            {
                vectors.extend(embedding_reply(reply?, false, group.len())?);
            }
        }
    } else {
        for group in inputs.chunks(32) {
            check()?;
            vectors.extend(embed(s, group)?);
        }
    }
    Ok(vectors)
}

fn embedding_reply(result: Value, gem: bool, count: usize) -> Result<Vec<Vec<f32>>> {
    let array = result[if gem { "embeddings" } else { "data" }]
        .as_array()
        .filter(|a| a.len() == count)
        .ok_or_else(|| ai_error("Unexpected embedding count"))?;
    let mut values = vec![Vec::new(); count];
    for (i, row) in array.iter().enumerate() {
        let idx = row["index"].as_u64().unwrap_or(i as u64) as usize;
        let slot = values
            .get_mut(idx)
            .filter(|v| v.is_empty())
            .ok_or_else(|| ai_error("Invalid embedding index"))?;
        *slot = serde_json::from_value(row[if gem { "values" } else { "embedding" }].clone())
            .map_err(|_| ai_error("Invalid embedding"))?;
    }
    if values.iter().any(|v: &Vec<f32>| {
        v.is_empty() || v.len() != values[0].len() || v.iter().any(|n| !n.is_finite())
    }) {
        return Err(ai_error("Invalid embedding size"));
    }
    Ok(values)
}
pub fn rerank(s: &WorkspaceSession, query: &str, documents: &[String]) -> Result<Vec<f64>> {
    if documents.is_empty() {
        return Ok(Vec::new());
    }
    let (p, m) = resolve(s, "rerank")?;
    let r = request(
        &p,
        "rerank",
        Some(json!({"model":m,"query":query,"documents":documents,"top_n":documents.len()})),
    )?;
    let results = r["results"]
        .as_array()
        .or(r["data"].as_array())
        .ok_or_else(|| ai_error("Invalid rerank response"))?;
    let mut scores = vec![None; documents.len()];
    for row in results {
        let index = row["index"]
            .as_u64()
            .ok_or_else(|| ai_error("Missing rank index"))? as usize;
        let item = scores
            .get_mut(index)
            .ok_or_else(|| ai_error("Invalid rank index"))?;
        *item = row["relevance_score"].as_f64().or(row["score"].as_f64());
    }
    scores
        .into_iter()
        .map(|v| v.ok_or_else(|| ai_error("Missing score")))
        .collect()
}
