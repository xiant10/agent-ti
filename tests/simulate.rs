//! Simulated sessions (openspec change improve-agent-setup): a draft session is simulated for
//! good, and a teammate's simulated test session may name a draft author and an observer, who
//! reads it and does nothing else. A real server against a fake auth service.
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
static ISSUER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[derive(Clone, Default)]
struct Fakes {
    model_requests: Arc<Mutex<Vec<Value>>>,
}

async fn model(State(f): State<Fakes>, Json(body): Json<Value>) -> Response {
    f.model_requests.lock().unwrap().push(body);
    let body = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices": [{"delta": {"content": "看到了。"}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 10, "completion_tokens": 2}})
    );
    ([("content-type", "text/event-stream")], body).into_response()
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

/// Starts agent-ti whose model entry declares `input`, or none.
async fn boot(fakes_url: &str, dir: &std::path::Path) -> String {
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
        "profiles": {"chat": {"model": "main", "thinkingLevel": "off"}},
        "instructions": [{"name": "base", "file": "instructions.md", "tag": false}],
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

fn token_for(user: &str) -> String {
    let issuer = ISSUER.get().unwrap();
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
    header.kid = Some("greeting".into());
    let now = jiff::Timestamp::now().as_second();
    let mut claims = json!({"sub": user, "tid": "acme", "iss": issuer, "aud": "t10", "iat": now, "exp": now + 600, "scope": "agent:use"});
    // An agent account's runs come from t10-automations on a grant; a teammate's test firing's
    // grant is simulated.
    if user.starts_with("acc_") {
        claims["sim"] = json!(true);
    }
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_ec_pem(KEY).unwrap(),
    )
    .unwrap()
}

/// The HTTP status and the JSON-RPC answer.
async fn rpc(
    base: &str,
    user: &str,
    method: &str,
    params: Value,
    session: Option<&str>,
) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .post(format!("{base}/agent"))
        .bearer_auth(token_for(user))
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
    if let Some(s) = session {
        req = req.header("agent-session-id", s);
    }
    let response = req.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap())
}

async fn booted() -> String {
    let (_fakes, url) = start_fakes().await;
    ISSUER.get_or_init(|| url.clone());
    let dir = tempfile::tempdir().unwrap().keep();
    boot(&url, &dir).await
}

/// One server for every case: the token issuer is the fake's address, fixed once per process.
#[tokio::test]
async fn simulated_sessions() {
    let base = booted().await;
    a_draft_session_is_simulated_for_good(&base).await;
    a_person_cant_borrow_the_fields(&base).await;
    the_observer_reads_a_teammates_test_session_and_nothing_else(&base).await;
}

async fn a_draft_session_is_simulated_for_good(base: &str) {
    let (status, created) = rpc(
        base,
        "usr_ada",
        "session.create",
        json!({"metadata": {"configDraft": true, "simulate": false}}),
        None,
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let (_, got) = rpc(base, "usr_ada", "session.get", json!({}), Some(&id)).await;
    assert_eq!(got["result"]["metadata"]["simulate"], json!(true), "{got}");

    let (status, _) = rpc(
        base,
        "usr_ada",
        "session.update",
        json!({"metadata": {"simulate": false}}),
        Some(&id),
    )
    .await;
    assert_eq!(status, 400);
    let (status, _) = rpc(
        base,
        "usr_ada",
        "session.update",
        json!({"metadata": {"configDraft": false}}),
        Some(&id),
    )
    .await;
    assert_eq!(status, 400);
    // A title change leaves the fixed keys as they were.
    let (status, updated) = rpc(
        base,
        "usr_ada",
        "session.update",
        json!({"title": "Try it"}),
        Some(&id),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    let (_, got) = rpc(base, "usr_ada", "session.get", json!({}), Some(&id)).await;
    assert_eq!(got["result"]["metadata"]["simulate"], json!(true));
    assert_eq!(got["result"]["metadata"]["configDraft"], json!(true));

    let (_, plain) = rpc(base, "usr_ada", "session.create", json!({}), None).await;
    let plain = plain["result"]["sessionId"].as_str().unwrap().to_owned();
    let (_, got) = rpc(base, "usr_ada", "session.get", json!({}), Some(&plain)).await;
    assert!(got["result"]["metadata"].get("simulate").is_none(), "{got}");
}

async fn a_person_cant_borrow_the_fields(base: &str) {
    let (_, created) = rpc(base, "usr_ada", "session.create", json!({"metadata": {"configDraft": true, "draftAuthor": "usr_admin", "observer": "usr_eve"}}), None).await;
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let (_, got) = rpc(base, "usr_ada", "session.get", json!({}), Some(&id)).await;
    let metadata = &got["result"]["metadata"];
    assert!(
        metadata.get("draftAuthor").is_none() && metadata.get("observer").is_none(),
        "{metadata}"
    );
    let (status, _) = rpc(base, "usr_eve", "session.get", json!({}), Some(&id)).await;
    assert_eq!(status, 404);
}

async fn the_observer_reads_a_teammates_test_session_and_nothing_else(base: &str) {
    let (status, created) = rpc(base, "acc_lead", "session.create", json!({"metadata": {"configDraft": true, "draftAuthor": "usr_admin", "observer": "usr_admin"}}), None).await;
    assert_eq!(status, 200, "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let (status, got) = rpc(base, "usr_admin", "session.get", json!({}), Some(&id)).await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["result"]["metadata"]["observer"], json!("usr_admin"));
    let (status, _) = rpc(base, "usr_admin", "session.messages", json!({}), Some(&id)).await;
    assert_eq!(status, 200);
    let stream = reqwest::Client::new()
        .get(format!("{base}/agent"))
        .bearer_auth(token_for("usr_admin"))
        .header("agent-session-id", &id)
        .header("accept", "text/event-stream")
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status().as_u16(), 200);
    drop(stream);

    // Reading is all: no prompt, no change, and nobody else reads it.
    let (status, _) = rpc(
        base,
        "usr_admin",
        "session.prompt",
        json!({"input": [{"type": "text", "text": "hi"}]}),
        Some(&id),
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = rpc(
        base,
        "usr_admin",
        "session.update",
        json!({"title": "x"}),
        Some(&id),
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = rpc(base, "usr_eve", "session.get", json!({}), Some(&id)).await;
    assert_eq!(status, 404);
    let other = reqwest::Client::new()
        .get(format!("{base}/agent"))
        .bearer_auth(token_for("usr_eve"))
        .header("agent-session-id", &id)
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .unwrap();
    assert_eq!(other.status().as_u16(), 404);
}
