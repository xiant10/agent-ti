//! Images in a conversation (`docs/api.md`, "Images"): a real server against a fake auth service
//! and model. What a prompt may carry, what reaches the model, the window of image-bearing
//! messages, the transcript's image IDs and `session.image`, and the `images` capability.
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine;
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
async fn boot(fakes_url: &str, dir: &std::path::Path, input: Option<Value>) -> String {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::fs::write(dir.join("instructions.md"), "You are Ti.").unwrap();
    let mut main = json!({"provider": "openai-compatible", "modelId": "main", "baseUrl": format!("{fakes_url}/v1"), "contextWindow": 128000, "maxOutputTokens": 256});
    if let Some(input) = input {
        main["input"] = input;
    }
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
    let claims = json!({"sub": user, "tid": "acme", "iss": issuer, "aud": "t10", "iat": now, "exp": now + 600, "scope": "agent:use"});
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

/// A tiny PNG's bytes, made distinct by `n`, as base64.
fn png(n: u8) -> String {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.extend([n; 24]);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn image(data: &str, mime: &str) -> Value {
    json!({"type": "image", "data": data, "mimeType": mime})
}

async fn prompt(base: &str, session: &str, key: &str, input: Value) -> (u16, Value) {
    rpc(
        base,
        "u1",
        "session.prompt",
        json!({"input": input, "requestId": key, "wait": false}),
        Some(session),
    )
    .await
}

/// Waits until the transcript holds `answers` assistant messages, and returns it.
async fn answered(base: &str, session: &str, answers: usize) -> Vec<Value> {
    for _ in 0..200 {
        let (_, v) = rpc(base, "u1", "session.messages", json!({}), Some(session)).await;
        let messages = v["result"]["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if messages.iter().filter(|m| m["role"] == "assistant").count() >= answers {
            return messages;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no answer");
}

/// The last model request's last user message's content.
fn last_user(fakes: &Fakes) -> Value {
    let requests = fakes.model_requests.lock().unwrap();
    let messages = requests.last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone();
    messages.iter().rev().find(|m| m["role"] == "user").unwrap()["content"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_about_an_image() {
    let (fakes, url) = start_fakes().await;
    ISSUER.set(url.clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let base = boot(&url, dir.path(), Some(json!(["text", "image"]))).await;

    let (_, created) = rpc(&base, "u1", "session.create", json!({}), None).await;
    assert!(
        created["result"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("images"))
    );
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();

    // Text first, then the image, as a data URL.
    let first = png(1);
    let (status, _) = prompt(
        &base,
        &session,
        "p1",
        json!([{"type": "text", "text": "这个报错是什么意思?"}, image(&first, "image/png")]),
    )
    .await;
    assert_eq!(status, 200);
    let messages = answered(&base, &session, 1).await;
    let content = last_user(&fakes);
    assert_eq!(
        content[0],
        json!({"type": "text", "text": "这个报错是什么意思?"})
    );
    assert_eq!(
        content[1]["image_url"]["url"],
        format!("data:image/png;base64,{first}")
    );

    // The transcript names the image, and its owner reads it back.
    let user = messages.iter().find(|m| m["role"] == "user").unwrap();
    assert_eq!(user["images"], 1);
    let id = user["imageIds"][0].as_str().unwrap().to_owned();
    let (status, read) = rpc(
        &base,
        "u1",
        "session.image",
        json!({"imageId": id}),
        Some(&session),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        read["result"],
        json!({"mimeType": "image/png", "data": first})
    );
    // Nobody else does, and no other ID answers.
    let (status, _) = rpc(
        &base,
        "u2",
        "session.image",
        json!({"imageId": id}),
        Some(&session),
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = rpc(
        &base,
        "u1",
        "session.image",
        json!({"imageId": "nope"}),
        Some(&session),
    )
    .await;
    assert_eq!(status, 404);

    // Limits: five images, a type that isn't an image, and data over 5 MB.
    let five: Vec<Value> = (0..5).map(|n| image(&png(n), "image/png")).collect();
    let (status, refused) = prompt(&base, &session, "p2", json!(five)).await;
    assert_eq!(status, 400);
    assert!(refused["error"]["message"].as_str().unwrap().contains("4"));
    let (status, refused) = prompt(
        &base,
        &session,
        "p3",
        json!([image(&png(1), "application/pdf")]),
    )
    .await;
    assert_eq!(status, 400);
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("image/png")
    );
    let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 5 * 1024 * 1024 + 1]);
    let (status, _) = prompt(&base, &session, "p4", json!([image(&big, "image/jpeg")])).await;
    assert_eq!(status, 400);
    // Nothing of a refused prompt was kept.
    let (_, v) = rpc(&base, "u1", "session.messages", json!({}), Some(&session)).await;
    assert_eq!(v["result"]["messages"].as_array().unwrap().len(), 2);

    // An image alone is a message. Four more image-bearing messages: the model sees the images
    // of the latest three, and notes for the older two.
    for n in 2..=5u8 {
        let (status, _) = prompt(
            &base,
            &session,
            &format!("img{n}"),
            json!([image(&png(n), "image/png")]),
        )
        .await;
        assert_eq!(status, 200);
        answered(&base, &session, n as usize).await;
    }
    let requests = fakes.model_requests.lock().unwrap().clone();
    let last = requests.last().unwrap()["messages"].as_array().unwrap();
    let users: Vec<&Value> = last.iter().filter(|m| m["role"] == "user").collect();
    let images: usize = users
        .iter()
        .filter_map(|m| m["content"].as_array())
        .map(|parts| parts.iter().filter(|p| p["type"] == "image_url").count())
        .sum();
    assert_eq!(images, 3);
    assert_eq!(
        users[0]["content"],
        "这个报错是什么意思?\n[image omitted: image/png]"
    );
    assert_eq!(users[1]["content"], "[image omitted: image/png]");
    assert_eq!(
        users[4]["content"][0]["image_url"]["url"],
        format!("data:image/png;base64,{}", png(5))
    );

    // An agent whose model reads no images says so, and refuses them.
    let other = tempfile::tempdir().unwrap();
    let text_only = boot(&url, other.path(), None).await;
    let (_, created) = rpc(&text_only, "u1", "session.create", json!({}), None).await;
    assert!(
        !created["result"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("images"))
    );
    let session = created["result"]["sessionId"].as_str().unwrap();
    let (status, refused) = prompt(
        &text_only,
        session,
        "t1",
        json!([image(&png(1), "image/png")]),
    )
    .await;
    assert_eq!(status, 400);
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("doesn't read images")
    );
}
