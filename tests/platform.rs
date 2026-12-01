//! A platform-only host (`auth.platformOnly`), as the SRE agent runs: only a platform admin's own
//! tenantless token gets in, as tenant `platform`, and a refused platform grant stops the turn
//! before any model call, saying why.
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const JWKS: &str = include_str!("fixtures/greeting-jwks.json");
const KEY: &[u8] = include_bytes!("fixtures/greeting-ec.pem");

#[derive(Clone, Default)]
struct Fakes {
    /// What `POST /v1/grants` answers with: None creates a grant, Some(code) refuses with 403.
    refuse: Arc<Mutex<Option<&'static str>>>,
    subjects: Arc<Mutex<Vec<String>>>,
    model_calls: Arc<Mutex<u32>>,
    /// The tool names each model call offered.
    offered: Arc<Mutex<Vec<Vec<String>>>>,
    /// The Authorization header of each MCP request to the fake t10-ops.
    ops_auth: Arc<Mutex<Vec<String>>>,
}

async fn token(Json(body): Json<Value>) -> impl IntoResponse {
    match body["grant_type"].as_str() {
        Some("client_credentials") => Json(json!({"access_token": "service", "expires_in": 300})),
        _ => Json(json!({"access_token": "delegated", "expires_in": 300})),
    }
}

async fn grants(State(f): State<Fakes>, Json(body): Json<Value>) -> impl IntoResponse {
    f.subjects
        .lock()
        .unwrap()
        .push(body["subject_token"].as_str().unwrap_or("").into());
    match *f.refuse.lock().unwrap() {
        Some(code) => (StatusCode::FORBIDDEN, Json(json!({"error": code}))),
        None => (StatusCode::CREATED, Json(json!({"id": "grt_1"}))),
    }
}

async fn extend(State(f): State<Fakes>) -> impl IntoResponse {
    match *f.refuse.lock().unwrap() {
        Some(code) => (StatusCode::FORBIDDEN, Json(json!({"error": code}))),
        None => (StatusCode::OK, Json(json!({"id": "grt_1"}))),
    }
}

async fn model(State(f): State<Fakes>, Json(body): Json<Value>) -> impl IntoResponse {
    *f.model_calls.lock().unwrap() += 1;
    let names = body["tools"].as_array().into_iter().flatten();
    let names = names.filter_map(|t| t["function"]["name"].as_str().map(str::to_owned));
    f.offered.lock().unwrap().push(names.collect());
    (StatusCode::SERVICE_UNAVAILABLE, "not in this test")
}

/// t10-ops's MCP: like the real one, it answers nothing without a person's token, not even
/// `initialize`, since its 401 is what starts an MCP client's sign-in.
async fn ops(
    State(f): State<Fakes>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    f.ops_auth.lock().unwrap().push(auth.clone());
    if auth != "Bearer delegated" {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let result = match body["method"].as_str() {
        Some("initialize") => {
            json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}},
                                     "serverInfo": {"name": "t10-ops", "version": "1"}})
        }
        Some("tools/list") => json!({"tools": [{"name": "ops_overview", "description": "What runs",
                                                "inputSchema": {"type": "object"}}]}),
        _ => return StatusCode::ACCEPTED.into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result})).into_response()
}

async fn fakes() -> (String, Fakes) {
    let f = Fakes::default();
    let app = Router::new()
        .route(
            "/jwks",
            get(|| async { ([("content-type", "application/json")], JWKS) }),
        )
        .route("/v1/token", post(token))
        .route("/v1/grants", post(grants))
        .route("/v1/grants/{id}/extend", post(extend))
        .route("/v1/chat/completions", post(model))
        .route("/mcp", post(ops))
        .with_state(f.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, f)
}

fn host(
    dir: &Path,
    fakes: &str,
    port: u16,
    agent: Value,
    platform_only: bool,
) -> agent_ti_config::HostConfig {
    std::fs::write(dir.join("base.md"), "You are the SRE agent.").unwrap();
    std::fs::write(dir.join("agent.json"), agent.to_string()).unwrap();
    let host = json!({
        "port": port, "instanceId": "sre-0", "logLevel": "error",
        "storage": {"kind": "sqlite", "dir": dir.to_string_lossy()},
        "auth": {"algorithms": "ES256", "jwksUrl": format!("{fakes}/jwks"), "issuer": fakes, "audience": "t10",
                 "tenantClaim": "tid", "platformOnly": platform_only},
        "agents": dir.join("agent.json").to_string_lossy(),
    });
    std::fs::write(dir.join("host.json"), host.to_string()).unwrap();
    agent_ti_config::load_host(&dir.join("host.json"), &agent_ti_config::process_env).unwrap()
}

fn agent(fakes: &str) -> Value {
    json!({
        "agent": "sre",
        "models": {"main": {"provider": "openai-compatible", "modelId": "m", "baseUrl": format!("{fakes}/v1")}},
        "defaultProfile": "chat",
        "profiles": {"chat": {"model": "main", "alwaysOnTools": ["ops_overview"]}},
        "instructions": [{"name": "base", "file": "base.md", "tag": false}],
        "grants": {"url": fakes, "clientId": "agent-sre", "clientSecret": "s",
                   "actions": "ops:read,ops:content", "audiences": "t10-ops,ai-gateway-llm"},
        "http": {"path": "/agent"},
        "mcpServers": [{"name": "ops", "transport": "http", "url": format!("{fakes}/mcp"), "auth": "grant", "prefix": ""}],
    })
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn sign(issuer: &str, tenant: Option<&str>) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
    header.kid = Some("greeting".into());
    let now = jiff::Timestamp::now().as_second();
    let mut claims = json!({"sub": "usr_root", "iss": issuer, "aud": "t10", "iat": now, "exp": now + 600, "sid": "s1"});
    if let Some(t) = tenant {
        claims["tid"] = json!(t);
    }
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_ec_pem(KEY).unwrap(),
    )
    .unwrap()
}

async fn rpc(
    base: &str,
    token: &str,
    method: &str,
    params: Value,
    session: Option<&str>,
) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .post(format!("{base}/agent"))
        .bearer_auth(token)
        .header("agent-name", "sre")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
    if let Some(s) = session {
        req = req.header("agent-session-id", s);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(json!({})))
}

async fn boot(platform_only: bool) -> (String, String, Fakes) {
    let (url, f) = fakes().await;
    let dir = tempfile::tempdir().unwrap().keep();
    let port = free_port();
    let host = host(&dir, &url, port, agent(&url), platform_only);
    tokio::spawn(async move { agent_ti::server::start(host).await.unwrap() });
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..200 {
        if reqwest::get(format!("{base}/readyz"))
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return (base, url, f);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("agent-ti didn't start");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_tenantless_token_gets_in_and_the_grant_comes_from_it() {
    let (base, issuer, f) = boot(true).await;

    let (status, _) = rpc(
        &base,
        &sign(&issuer, Some("ten_acme")),
        "session.create",
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, 401, "a tenant's token reached a platform-only host");

    let admin = sign(&issuer, None);
    let (status, created) = rpc(&base, &admin, "session.create", json!({}), None).await;
    assert_eq!(status, 200, "{created}");
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let (status, body) = rpc(
        &base,
        &admin,
        "session.prompt",
        json!({"input": "Is t10 healthy?", "requestId": "r1"}),
        Some(&session),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        f.subjects.lock().unwrap().as_slice(),
        [admin],
        "the grant wasn't made from the person's own token"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_platform_grant_stops_the_turn_before_the_model() {
    let (base, issuer, f) = boot(true).await;
    let admin = sign(&issuer, None);
    let (_, created) = rpc(&base, &admin, "session.create", json!({}), None).await;
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();

    for code in ["mfa_needed", "forbidden"] {
        *f.refuse.lock().unwrap() = Some(code);
        let (status, body) = rpc(
            &base,
            &admin,
            "session.prompt",
            json!({"input": "Why did it fail?", "requestId": code}),
            Some(&session),
        )
        .await;
        assert_eq!(status, 403, "{body}");
        assert!(
            body.to_string().contains(code),
            "the answer doesn't name {code}: {body}"
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        *f.model_calls.lock().unwrap(),
        0,
        "a refused grant still reached the model"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_platform_only_host_refuses_tenant_features_and_needs_the_tenant_claim() {
    let (url, _) = fakes().await;
    let dir = tempfile::tempdir().unwrap().keep();
    let mut with_skills = agent(&url);
    with_skills["tenantSkills"] = json!({"url": "http://t10-agent-control:18010"});
    let host = host(&dir, &url, free_port(), with_skills, true);
    let err = agent_ti::server::start(host).await.unwrap_err().to_string();
    assert!(
        err.contains("tenantSkills") && err.contains("platform-only"),
        "{err}"
    );

    let dir = tempfile::tempdir().unwrap().keep();
    let file = json!({
        "storage": {"kind": "sqlite", "dir": dir.to_string_lossy()},
        "auth": {"algorithms": "ES256", "jwksUrl": "http://auth-server:18000/jwks", "issuer": "t10", "audience": "t10", "platformOnly": true},
        "agents": dir.join("agent.json").to_string_lossy(),
    });
    std::fs::write(dir.join("host.json"), file.to_string()).unwrap();
    let err = agent_ti_config::load_host(&dir.join("host.json"), &agent_ti_config::process_env)
        .unwrap_err();
    assert!(err.to_string().contains("tenantClaim"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_lists_only_for_a_person_is_listed_with_the_runs_grant() {
    let (base, issuer, f) = boot(true).await;
    let admin = sign(&issuer, None);
    let (_, created) = rpc(&base, &admin, "session.create", json!({}), None).await;
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let (status, body) = rpc(
        &base,
        &admin,
        "session.prompt",
        json!({"input": "Is t10 healthy?", "requestId": "r1"}),
        Some(&session),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    for _ in 0..100 {
        if !f.offered.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let offered = f.offered.lock().unwrap().clone();
    assert!(
        offered
            .first()
            .is_some_and(|t| t.iter().any(|n| n == "ops_overview")),
        "the first turn wasn't offered t10-ops's tools: {offered:?}, ops saw {:?}",
        f.ops_auth.lock().unwrap()
    );
    assert!(
        f.ops_auth
            .lock()
            .unwrap()
            .iter()
            .any(|a| a == "Bearer delegated"),
        "t10-ops was never listed with the grant"
    );
}
