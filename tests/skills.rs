//! Skills on a real server, against a fake auth service and model: `load_skill` returns a skill's
//! instructions and runs no workflow, a `query` changes nothing, an old `flow.json` is ignored, the
//! skills RPCs carry no flow, `skills.checkFlow` is gone, and a session's events, snapshot and read
//! say nothing about flows. Skill workflows were removed (workspace change `retire-skill-flows`).
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const JWKS: &str = include_str!("fixtures/greeting-jwks.json");
const KEY: &[u8] = include_bytes!("fixtures/greeting-ec.pem");
static ISSUER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[derive(Clone, Default)]
struct Fakes {
    model_requests: Arc<Mutex<Vec<Value>>>,
}

fn sse(chunks: &[Value]) -> Response {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str(&format!("data: {chunk}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    ([("content-type", "text/event-stream")], body).into_response()
}

/// The first round loads the weather skill with a `query`; the next answers with the tool result.
async fn model(State(f): State<Fakes>, Json(body): Json<Value>) -> Response {
    f.model_requests.lock().unwrap().push(body.clone());
    let after_tool = body["messages"]
        .as_array()
        .and_then(|m| m.last())
        .is_some_and(|m| m["role"] == "tool");
    let usage = json!({"prompt_tokens": 10, "completion_tokens": 2});
    if after_tool {
        return sse(&[
            json!({"choices": [{"delta": {"content": "Sunny."}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}], "usage": usage}),
        ]);
    }
    let arguments = json!({"name": "weather", "query": "weather in Paris"}).to_string();
    sse(&[
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "load_skill", "arguments": arguments}}]}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}], "usage": usage}),
    ])
}

async fn start_fakes() -> (Fakes, String) {
    let fakes = Fakes::default();
    let app = Router::new()
        .route(
            "/jwks",
            get(|| async { ([("content-type", "application/json")], JWKS).into_response() }),
        )
        .route("/v1/chat/completions", post(model))
        .with_state(fakes.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (fakes, url)
}

/// Starts agent-ti with one built-in skill, `weather`, which still has a `flow.json` beside it.
async fn boot(fakes_url: &str, dir: &std::path::Path) -> String {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::fs::write(dir.join("instructions.md"), "You are Ti.").unwrap();
    let weather = dir.join("skills").join("weather");
    std::fs::create_dir_all(&weather).unwrap();
    std::fs::write(
        weather.join("SKILL.md"),
        "---\nname: weather\ndescription: Weather forecasts\nkeywords: [weather]\n---\nResolve the place, then call the forecast tool.",
    )
    .unwrap();
    let flow = json!({
        "id": "weather", "title": "Weather", "mode": "deterministic",
        "nodes": [
            {"id": "start", "kind": "start"},
            {"id": "extract", "kind": "extract", "extract": {"place": {"fallbackInput": true}}},
            {"id": "reply", "kind": "llm_reply"}
        ],
        "edges": [
            {"id": "e1", "source": "start", "target": "extract"},
            {"id": "e2", "source": "extract", "target": "reply"}
        ]
    });
    std::fs::write(weather.join("flow.json"), flow.to_string()).unwrap();
    let config = json!({
        "agent": "ti",
        "auth": {"kind": "jwt"},
        "models": {"main": {"provider": "openai-compatible", "modelId": "main", "baseUrl": format!("{fakes_url}/v1"), "contextWindow": 128000, "maxOutputTokens": 256}},
        "defaultProfile": "chat",
        "profiles": {"chat": {"model": "main", "thinkingLevel": "off"}},
        "instructions": [{"name": "base", "file": "instructions.md", "tag": false}],
        "skillsDir": "skills",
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

fn token() -> String {
    let issuer = ISSUER.get().unwrap();
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
    header.kid = Some("greeting".into());
    let now = jiff::Timestamp::now().as_second();
    let claims = json!({"sub": "u1", "tid": "acme", "iss": issuer, "aud": "t10", "iat": now, "exp": now + 600, "scope": "agent:use"});
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_ec_pem(KEY).unwrap(),
    )
    .unwrap()
}

/// The HTTP status and the JSON-RPC answer.
async fn rpc(base: &str, method: &str, params: Value, session: Option<&str>) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .post(format!("{base}/agent"))
        .bearer_auth(token())
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
    if let Some(s) = session {
        req = req.header("agent-session-id", s);
    }
    let response = req.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap())
}

/// The session's events, replayed from the start, until `until` is seen or a second passes.
async fn events(base: &str, session: &str, until: &str) -> Vec<Value> {
    let response = reqwest::Client::new()
        .get(format!("{base}/agent"))
        .bearer_auth(token())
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

#[tokio::test]
async fn loading_a_skill_runs_no_workflow() {
    let (fakes, fakes_url) = start_fakes().await;
    let _ = ISSUER.set(fakes_url.clone());
    let dir = tempfile::tempdir().unwrap();
    let base = boot(&fakes_url, dir.path()).await;

    // The skills RPCs carry no flow, and the old flow.json isn't a reference file.
    let (_, listed) = rpc(&base, "skills.list", json!({}), None).await;
    let skills = listed["result"]["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 1, "{listed}");
    assert!(skills[0].get("flow").is_none(), "{listed}");
    let (_, got) = rpc(&base, "skills.get", json!({"skill": "weather"}), None).await;
    assert!(got["result"]["skill"].get("flow").is_none(), "{got}");
    assert_eq!(got["result"]["skill"]["files"], json!([]), "{got}");

    // skills.checkFlow answers as any unknown method does.
    let (unknown_status, unknown) = rpc(&base, "skills.nothing", json!({}), None).await;
    let (status, checked) = rpc(
        &base,
        "skills.checkFlow",
        json!({"skill": "weather", "flow": {"id": "weather", "nodes": [{"id": "start", "kind": "start"}], "edges": []}}),
        None,
    )
    .await;
    assert_eq!(status, unknown_status, "{checked}");
    assert_eq!(
        checked["error"]["code"], unknown["error"]["code"],
        "{checked}"
    );

    // A turn whose model loads the skill with a query.
    let (_, created) = rpc(&base, "session.create", json!({}), None).await;
    let session = created["result"]["sessionId"].as_str().unwrap().to_string();
    let (status, prompted) = rpc(
        &base,
        "session.prompt",
        json!({"input": "What's the weather in Paris?", "requestId": "r1", "wait": false}),
        Some(&session),
    )
    .await;
    assert_eq!(status, 200, "{prompted}");
    let mut answered = false;
    for _ in 0..200 {
        let (_, read) = rpc(&base, "session.messages", json!({}), Some(&session)).await;
        if read["result"]["messages"].to_string().contains("Sunny.") {
            answered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(answered, "no answer");

    // The query changed nothing: the tool result is the skill's instructions, with no flow output.
    let requests = fakes.model_requests.lock().unwrap().clone();
    let tool_result = requests.last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "tool")
        .unwrap()["content"]
        .to_string();
    assert!(
        tool_result.contains("Resolve the place, then call the forecast tool."),
        "{tool_result}"
    );
    assert!(!tool_result.contains("flow_evidence"), "{tool_result}");
    assert!(!tool_result.contains("flow_needs_input"), "{tool_result}");
    // load_skill no longer offers a query.
    let offered = requests[0]["tools"].to_string();
    assert!(offered.contains("load_skill"), "{offered}");
    assert!(!offered.contains("deterministic flow"), "{offered}");

    // The session's events and reads say nothing about flows.
    let seen = events(&base, &session, "run.finished").await;
    assert!(
        seen.iter().any(|e| e["type"] == "tool.finished"),
        "{seen:?}"
    );
    assert!(
        !seen.iter().any(|e| e["type"] == "flow.updated"),
        "{seen:?}"
    );
    assert!(seen.iter().all(|e| e.get("flow").is_none()), "{seen:?}");
    let (_, read) = rpc(&base, "session.get", json!({}), Some(&session)).await;
    assert!(read["result"].get("flow").is_none(), "{read}");
}
