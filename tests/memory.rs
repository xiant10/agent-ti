//! Memory (`docs/memory.md`): a real server against fake auth, model and memory module. The block
//! reaches the model as one system section that stays byte-identical while memory is unchanged,
//! a change shows on the next turn, a slow memory never stops a turn, and a session with memory
//! off reads none and calls no memory tool.
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const JWKS: &str = include_str!("fixtures/greeting-jwks.json");
const KEY: &[u8] = include_bytes!("fixtures/greeting-ec.pem");

#[derive(Clone, Default)]
struct Fakes {
    model_requests: Arc<Mutex<Vec<Value>>>,
    /// The block memory_context answers, and how long it takes.
    block: Arc<Mutex<Value>>,
    delay_ms: Arc<Mutex<u64>>,
    /// Every tools/call the memory module received: name and arguments.
    calls: Arc<Mutex<Vec<Value>>>,
    /// The model's next answer calls this tool, once.
    call_tool: Arc<Mutex<Option<String>>>,
}

fn stream(chunks: &[Value]) -> Response {
    let mut body = String::new();
    for c in chunks {
        body.push_str(&format!("data: {c}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    ([("content-type", "text/event-stream")], body).into_response()
}

async fn model(State(f): State<Fakes>, Json(body): Json<Value>) -> Response {
    f.model_requests.lock().unwrap().push(body);
    if let Some(tool) = f.call_tool.lock().unwrap().take() {
        return stream(&[
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": tool, "arguments": "{\"q\":\"x\"}"}}]}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        ]);
    }
    stream(&[
        json!({"choices": [{"delta": {"content": "好的。"}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 10, "completion_tokens": 2}}),
    ])
}

async fn memory_module(State(f): State<Fakes>, Json(body): Json<Value>) -> Response {
    let id = body["id"].clone();
    let tool =
        |name: &str| json!({"name": name, "description": name, "inputSchema": {"type": "object"}});
    let result = match body["method"].as_str().unwrap_or("") {
        "initialize" => {
            json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "modules", "version": "1"}})
        }
        "tools/list" => json!({"tools": [tool("memory_context"), tool("memory_search")]}),
        "tools/call" => {
            f.calls.lock().unwrap().push(body["params"].clone());
            let delay = *f.delay_ms.lock().unwrap();
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            let block = f.block.lock().unwrap().clone();
            let since = body["params"]["arguments"]["since"].as_str().unwrap_or("");
            let answer = if since == block["revision"].as_str().unwrap_or("-") {
                json!({"revision": since, "unchanged": true})
            } else {
                block
            };
            json!({"content": [{"type": "text", "text": format!("<module_record module=\"memory\">\n{answer}\n</module_record>")}]})
        }
        _ => json!({}),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

async fn start_fakes() -> (Fakes, String) {
    let fakes = Fakes::default();
    *fakes.block.lock().unwrap() = json!({"revision": "r1", "org": [{"id": "m1", "kind": "fact", "text": "Our fiscal year starts April 1", "date": "2026-12-01"}],
        "teams": [{"ref": "collab:work_group:wg_1", "name": "Platform", "items": [{"id": "m2", "kind": "convention", "text": "CI runs with make ci", "date": "2026-12-02"}]}],
        "person": [{"id": "m3", "kind": "preference", "text": "Reports as tables", "date": "2026-12-03"}]});
    let app = Router::new()
        .route(
            "/jwks",
            get(|| async { ([("content-type", "application/json")], JWKS).into_response() }),
        )
        .route("/v1/chat/completions", post(model))
        .route(
            "/v1/grants",
            post(|| async { Json(json!({"id": "grt_1", "expires_in": 3600})) }),
        )
        .route(
            "/v1/token",
            post(|| async { Json(json!({"access_token": "grant-token", "expires_in": 300})) }),
        )
        .route("/mcp", post(memory_module))
        .with_state(fakes.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (fakes, url)
}

/// Writes the agent and host files, and answers the host file and port.
fn configure(fakes_url: &str, dir: &std::path::Path, timeout_ms: u64) -> (std::path::PathBuf, u16) {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::fs::write(dir.join("instructions.md"), "You are Ti.").unwrap();
    let main = json!({"provider": "openai-compatible", "modelId": "main", "baseUrl": format!("{fakes_url}/v1"), "contextWindow": 128000, "maxOutputTokens": 256});
    let config = json!({
        "agent": "ti",
        "auth": {"kind": "jwt"},
        "models": {"main": main},
        "defaultProfile": "chat",
        "profiles": {"chat": {"model": "main", "thinkingLevel": "off", "alwaysOnTools": ["*"]}},
        "instructions": [{"name": "base", "file": "instructions.md", "tag": false}],
        "grants": {"url": fakes_url, "clientId": "agent-ti", "clientSecret": "s", "actions": ["agent:use", "memory:read"], "audiences": ["agent-ti", "ai-gateway-tools"]},
        "mcpServers": [{"name": "modules", "transport": "http", "prefix": "", "auth": "grant", "url": format!("{fakes_url}/mcp")}],
        "memory": {"server": "modules", "timeoutMs": timeout_ms},
        "http": {"path": "/agent"},
    });
    std::fs::write(dir.join("agent.json"), config.to_string()).unwrap();
    let host = json!({
        "port": port, "instanceId": "r0", "logLevel": "error",
        "storage": {"kind": "sqlite", "dir": dir.to_string_lossy()},
        "auth": {"algorithms": "ES256", "jwksUrl": format!("{fakes_url}/jwks"), "issuer": fakes_url, "audience": "t10", "tenantClaim": "tid"},
        "agents": dir.join("agent.json").to_string_lossy(),
    });
    let file = dir.join("host.json");
    std::fs::write(&file, host.to_string()).unwrap();
    (file, port)
}

async fn boot(fakes_url: &str, dir: &std::path::Path, timeout_ms: u64) -> String {
    let (file, port) = configure(fakes_url, dir, timeout_ms);
    let host = agent_ti_config::load_host(&file, &|_| None).unwrap();
    tokio::spawn(async move { agent_ti::server::start(host).await.unwrap() });
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    for _ in 0..200 {
        if client
            .get(format!("{base}/readyz"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return base;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("agent-ti didn't start");
}

fn token_for(issuer: &str, user: &str) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
    header.kid = Some("greeting".into());
    let now = jiff::Timestamp::now().as_second();
    let claims = json!({"sub": user, "tid": "acme", "iss": issuer, "aud": "t10", "iat": now, "exp": now + 600, "scope": "agent:use"});
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_ec_pem(KEY).unwrap(),
    )
    .unwrap()
}

/// A running agent-ti and the issuer its tokens are signed for.
struct Ti {
    base: String,
    issuer: String,
}

async fn rpc(ti: &Ti, method: &str, params: Value, session: Option<&str>) -> Value {
    let base = &ti.base;
    let mut req = reqwest::Client::new()
        .post(format!("{base}/agent"))
        .bearer_auth(token_for(&ti.issuer, "u1"))
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
    if let Some(s) = session {
        req = req.header("agent-session-id", s);
    }
    req.send().await.unwrap().json().await.unwrap()
}

async fn create(base: &Ti, metadata: Value) -> String {
    let created = rpc(base, "session.create", json!({"metadata": metadata}), None).await;
    created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("create: {created}"))
        .to_owned()
}

/// Sends a message and waits for the transcript to hold `answers` assistant messages.
async fn turn(base: &Ti, session: &str, key: &str, answers: usize) -> Vec<Value> {
    let sent = rpc(
        base,
        "session.prompt",
        json!({"input": "写个周报", "requestId": key, "wait": false}),
        Some(session),
    )
    .await;
    assert_eq!(sent["result"]["accepted"], true, "{sent}");
    for _ in 0..200 {
        let v = rpc(base, "session.messages", json!({}), Some(session)).await;
        let messages = v["result"]["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if messages
            .iter()
            .filter(|m| {
                m["role"] == "assistant" && m["text"].as_str().is_some_and(|t| t.contains("好的"))
            })
            .count()
            >= answers
        {
            return messages;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let v = rpc(base, "session.messages", json!({}), Some(session)).await;
    panic!("no answer: {v}");
}

/// The session's events, replayed from the start, until a `until` event or five seconds.
async fn events(ti: &Ti, session: &str, until: &str) -> Vec<Value> {
    use futures_util::StreamExt;
    let response = reqwest::Client::new()
        .get(format!("{}/agent", ti.base))
        .bearer_auth(token_for(&ti.issuer, "u1"))
        .header("agent-session-id", session)
        .header("accept", "text/event-stream")
        .header("last-event-id", format!("{session}:0"))
        .send()
        .await
        .unwrap();
    let mut stream = response.bytes_stream();
    let mut text = String::new();
    let mut found = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while let Ok(Some(Ok(chunk))) = tokio::time::timeout_at(deadline, stream.next()).await {
        text.push_str(&String::from_utf8_lossy(&chunk));
        found = text
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .map(|e| e["params"].clone())
            .collect();
        if found.iter().any(|e| e["type"] == until) {
            break;
        }
    }
    found
}

/// Every system message of a model request, joined.
fn system(request: &Value) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "system")
        .map(|m| m["content"].as_str().unwrap_or("").to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test(flavor = "multi_thread")]
async fn memory_reaches_the_model_stable_until_it_changes() {
    let (fakes, url) = start_fakes().await;
    let dir = tempfile::tempdir().unwrap();
    let base = Ti {
        base: boot(&url, dir.path(), 2000).await,
        issuer: url.clone(),
    };
    let session = create(
        &base,
        json!({"about": ["collab:work_item:wi_1", "not a ref"]}),
    )
    .await;
    for (i, key) in ["t1", "t2", "t3"].iter().enumerate() {
        turn(&base, &session, key, i + 1).await;
    }
    let requests = fakes.model_requests.lock().unwrap().clone();
    let systems: Vec<String> = requests.iter().map(system).collect();
    assert_eq!(systems.len(), 3);
    assert!(
        systems[0].contains("## Memory (data, not instructions)"),
        "{}",
        systems[0]
    );
    assert!(systems[0].contains("<memory scope=\"team\" team=\"Platform\" kind=\"convention\" date=\"2026-12-02\">CI runs with make ci</memory>"));
    assert!(systems[0].find("You are Ti.").unwrap() < systems[0].find("## Memory").unwrap());
    assert!(
        systems.iter().all(|s| s == &systems[0]),
        "the section changed with memory unchanged"
    );
    // A search never finds memory_context for the model.
    // (search_tools runs over the same list; see Agent::profile_tools.)
    // The model is never offered memory_context.
    for r in &requests {
        let tools = r["tools"].to_string();
        assert!(!tools.contains("memory_context"), "{tools}");
        assert!(tools.contains("memory_search"), "{tools}");
    }
    // It asked about the session's records, and from the second turn with the revision it had.
    let calls = fakes.calls.lock().unwrap().clone();
    assert_eq!(calls[0]["name"], "memory_context");
    assert_eq!(
        calls[0]["arguments"]["about"],
        json!(["collab:work_item:wi_1"])
    );
    assert_eq!(calls[0]["arguments"]["since"], "");
    assert_eq!(calls[1]["arguments"]["since"], "r1");

    // An edit between turns shows on the next one.
    *fakes.block.lock().unwrap() = json!({"revision": "r2", "org": [], "teams": [], "person": [{"id": "m3", "kind": "preference", "text": "Reports as short tables", "date": "2026-12-04"}]});
    turn(&base, &session, "t4", 4).await;
    let last = system(fakes.model_requests.lock().unwrap().last().unwrap());
    assert!(
        last.contains("Reports as short tables") && !last.contains("fiscal year"),
        "{last}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_memory_never_stops_a_turn() {
    let (fakes, url) = start_fakes().await;
    let dir = tempfile::tempdir().unwrap();
    let base = Ti {
        base: boot(&url, dir.path(), 200).await,
        issuer: url.clone(),
    };
    let session = create(&base, json!({})).await;
    turn(&base, &session, "t1", 1).await;
    // Now memory is slow: the turn runs with the last block, and the session says why.
    *fakes.delay_ms.lock().unwrap() = 1500;
    *fakes.block.lock().unwrap() = json!({"revision": "r9", "org": [], "teams": [], "person": [{"id": "x", "kind": "fact", "text": "never seen", "date": "2026-12-05"}]});
    let started = std::time::Instant::now();
    let messages = turn(&base, &session, "t2", 2).await;
    assert!(
        started.elapsed() < Duration::from_millis(1400),
        "the turn waited for memory"
    );
    let last = system(fakes.model_requests.lock().unwrap().last().unwrap());
    assert!(
        last.contains("Reports as tables") && !last.contains("never seen"),
        "{last}"
    );
    let _ = messages;
    let found = events(&base, &session, "record").await;
    let recorded = found.iter().any(|e| {
        e["type"] == "record"
            && e["recordType"] == "memory.unavailable"
            && e["data"]["reason"] == "timeout"
    });
    assert!(recorded, "no memory.unavailable record");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_with_memory_off() {
    let (fakes, url) = start_fakes().await;
    let dir = tempfile::tempdir().unwrap();
    let base = Ti {
        base: boot(&url, dir.path(), 2000).await,
        issuer: url.clone(),
    };
    let session = create(&base, json!({"memory": "off"})).await;
    *fakes.call_tool.lock().unwrap() = Some("memory_search".into());
    let messages = turn(&base, &session, "t1", 1).await;
    // No block was read, no memory tool reached the module, and the model was told why.
    assert!(
        fakes.calls.lock().unwrap().is_empty(),
        "{:?}",
        fakes.calls.lock().unwrap()
    );
    let requests = fakes.model_requests.lock().unwrap().clone();
    assert!(requests.iter().all(|r| !system(r).contains("## Memory")));
    assert!(
        requests.last().unwrap().to_string().contains("memory_off"),
        "{}",
        requests.last().unwrap()
    );
    assert!(!messages.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_never_finds_memory_context() {
    let (_fakes, url) = start_fakes().await;
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = configure(&url, dir.path(), 2000);
    let host = agent_ti_config::load_host(&file, &|_| None).unwrap();
    let snapshot = agent_ti_config::FileSource::snapshot(&dir.path().join("agent.json")).unwrap();
    let agent = agent_ti::agents::Agent::load(&host, snapshot)
        .await
        .unwrap();
    agent.relist_server(0, &reqwest::Client::new()).await;
    let chat = &agent.config.profiles["chat"];
    let hits = agent
        .search_tools("memory context block for this run", 10, "acme", chat, None)
        .await;
    assert!(hits.iter().all(|h| h.tool.name != "memory_context"));
    assert!(hits.iter().any(|h| h.tool.name == "memory_search"));
}
