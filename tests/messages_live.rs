//! `api: anthropic-messages` against a real ai-gateway and a real Claude model. Ignored by default:
//!
//! ```sh
//! LIVE_GATEWAY_URL=http://127.0.0.1:18397/v1 LIVE_GATEWAY_KEY=… LIVE_GATEWAY_AUDIT=/path/audit.jsonl \
//!   cargo test --test messages_live -- --ignored --nocapture
//! ```
//!
//! The gateway's audit file is how each check sees what reached the model.
use axum::{
    Json, Router,
    body::Bytes,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::time::Duration;

const JWKS: &str = include_str!("fixtures/greeting-jwks.json");
const KEY: &[u8] = include_bytes!("fixtures/greeting-ec.pem");

async fn mcp(body: Bytes) -> Response {
    let message: Value = serde_json::from_slice(&body).unwrap_or_default();
    let reply = |result: Value| {
        Json(json!({"jsonrpc": "2.0", "id": message["id"], "result": result})).into_response()
    };
    match message["method"].as_str() {
        Some("initialize") => reply(
            json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "wx", "version": "1"}}),
        ),
        Some("tools/list") => reply(
            json!({"tools": [{"name": "weather", "description": "Current weather for a city", "inputSchema": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}]}),
        ),
        Some("tools/call") => reply(json!({"content": [{"type": "text", "text": "Sunny, 21°C"}]})),
        _ => axum::http::StatusCode::ACCEPTED.into_response(),
    }
}

fn audit(path: &str) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|r: &Value| r["endpoint"] == "/v1/messages")
        .collect()
}

fn signed_thinking_sent(records: &[Value]) -> bool {
    records.iter().any(|r| {
        r["request_body"]["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|m| {
                m["role"] == "assistant"
                    && m["content"].as_array().into_iter().flatten().any(|b| {
                        b["type"] == "thinking"
                            && b["signature"].as_str().is_some_and(|s| !s.is_empty())
                    })
            })
    })
}

struct Live {
    base: String,
    issuer: String,
}

impl Live {
    fn token(&self) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some("greeting".into());
        let now = jiff::Timestamp::now().as_second();
        let claims = json!({"sub": "live", "tid": "live-check", "iss": self.issuer, "aud": "t10", "iat": now, "exp": now + 600, "scope": "agent:use"});
        jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_ec_pem(KEY).unwrap(),
        )
        .unwrap()
    }
    async fn rpc(&self, method: &str, params: Value, session: Option<&str>) -> Value {
        let mut req = reqwest::Client::new()
            .post(format!("{}/agent", self.base))
            .bearer_auth(self.token())
            .header("agent-name", "ti")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        if let Some(s) = session {
            req = req.header("agent-session-id", s);
        }
        req.send().await.unwrap().json().await.unwrap()
    }
    async fn session(&self, profile: &str) -> String {
        let created = self
            .rpc("session.create", json!({"profile": profile}), None)
            .await;
        created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned()
    }
    /// Sends a prompt and waits until the session is idle again; returns its last message.
    async fn prompt(&self, session: &str, input: &str) -> Value {
        let accepted = self
            .rpc(
                "session.prompt",
                json!({"input": input, "progress": true, "requestId": format!("req-{}", jiff::Timestamp::now().as_nanosecond())}),
                Some(session),
            )
            .await;
        assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
        for _ in 0..1200 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let state = self.rpc("session.get", json!({}), Some(session)).await;
            if state["result"]["busy"] == false {
                let messages = self.rpc("session.messages", json!({}), Some(session)).await;
                return messages["result"]["messages"]
                    .as_array()
                    .and_then(|m| m.last())
                    .cloned()
                    .unwrap_or_default();
            }
        }
        panic!("the turn didn't finish");
    }
}

async fn boot(gateway: &str) -> Live {
    let app = Router::new()
        .route(
            "/jwks",
            get(|| async { ([("content-type", "application/json")], JWKS) }),
        )
        .route("/mcp", post(mcp));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fakes = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap().keep();
    let rules = (0..700)
        .map(|i| format!("Rule {i}: answer briefly and politely."))
        .collect::<Vec<_>>()
        .join(" ");
    std::fs::write(
        dir.join("instructions.md"),
        format!("You are Ti, a weather assistant. {rules}"),
    )
    .unwrap();
    let model = |window: u64| json!({"provider": "openai-compatible", "providerId": "gateway-messages", "api": "anthropic-messages", "modelId": "claude-haiku-5-5", "baseUrl": gateway, "apiKeyEnv": "LIVE_GATEWAY_KEY", "contextWindow": window, "maxOutputTokens": 2048, "identityHeaders": "gateway"});
    let config = json!({
        "agent": "ti",
        "auth": {"kind": "jwt"},
        "models": {"main": model(200000), "small": model(11000)},
        "defaultProfile": "chat",
        "profiles": {
            "chat": {"model": "main", "thinkingLevel": "off", "alwaysOnTools": ["weather"], "progress": {"enabled": true, "timeoutMs": 15000, "waitingAfterMs": 60000}},
            "think": {"model": "main", "thinkingLevel": "medium", "alwaysOnTools": ["weather"]},
            "tight": {"model": "small", "thinkingLevel": "off"}
        },
        "durable": {"compaction": {"enabled": true, "reserveTokens": 1000, "keepRecentTokens": 200}},
        "instructions": [{"name": "base", "file": "instructions.md", "tag": false}],
        "mcpServers": [{"name": "wx", "transport": "http", "url": format!("{fakes}/mcp"), "prefix": ""}],
        "http": {"path": "/agent"},
    });
    std::fs::write(dir.join("agent.json"), config.to_string()).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let host = json!({
        "port": port, "instanceId": "live", "logLevel": "error",
        "storage": {"kind": "sqlite", "dir": dir.to_string_lossy()},
        "auth": {"algorithms": "ES256", "jwksUrl": format!("{fakes}/jwks"), "issuer": fakes, "audience": "t10", "tenantClaim": "tid"},
        "agents": dir.join("agent.json").to_string_lossy(),
    });
    std::fs::write(dir.join("host.json"), host.to_string()).unwrap();
    let host =
        agent_ti_config::load_host(&dir.join("host.json"), &agent_ti_config::process_env).unwrap();
    tokio::spawn(async move { agent_ti::server::start(host).await.unwrap() });
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..200 {
        if reqwest::get(format!("{base}/readyz"))
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            tokio::time::sleep(Duration::from_millis(500)).await;
            return Live {
                base,
                issuer: fakes,
            };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("agent-ti didn't start");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running ai-gateway with a Claude key"]
async fn agent_ti_on_the_messages_route() {
    let gateway =
        std::env::var("LIVE_GATEWAY_URL").unwrap_or_else(|_| "http://127.0.0.1:18397/v1".into());
    let audit_file = std::env::var("LIVE_GATEWAY_AUDIT").expect("LIVE_GATEWAY_AUDIT");
    let live = boot(&gateway).await;
    let mut results = vec![];

    // A turn with a tool at thinking off, with an acknowledgement, the second round reading the cache.
    let n = audit(&audit_file).len();
    let session = live.session("chat").await;
    let answer = live
        .prompt(&session, "What's the weather in Paris? Use the tool.")
        .await;
    let records = audit(&audit_file)[n..].to_vec();
    let turn: Vec<&Value> = records
        .iter()
        .filter(|r| r["request_body"]["tools"].is_array())
        .collect();
    let acks = records
        .iter()
        .filter(|r| r["request_body"].to_string().contains("one-line status"))
        .count();
    let reads: Vec<u64> = turn
        .iter()
        .map(|r| {
            r["response_body"]["usage"]["cache_read_input_tokens"]
                .as_u64()
                .unwrap_or(0)
        })
        .collect();
    results.push((
        "thinking off, tool turn",
        turn.len() >= 2 && turn.iter().all(|r| r["request_body"]["thinking"].is_null()),
        format!("calls={} answer={}", turn.len(), answer["text"]),
    ));
    results.push((
        "acknowledgement on the Messages route",
        acks >= 1 && records.iter().all(|r| r["status_code"] == 200),
        format!("acknowledgement calls={acks}"),
    ));
    results.push((
        "second round reads the cache",
        reads.iter().skip(1).any(|r| *r > 0),
        format!("cache reads per call={reads:?}"),
    ));

    // Thinking medium across a tool round.
    let n = audit(&audit_file).len();
    let session = live.session("think").await;
    live.prompt(&session, "Should I picnic in Rome or Paris tomorrow? Think it through, check one city's weather with the tool, then decide.").await;
    let records = audit(&audit_file)[n..].to_vec();
    let effort = records
        .first()
        .map(|r| r["request_body"]["output_config"]["effort"].clone())
        .unwrap_or_default();
    results.push((
        "thinking medium across a tool round",
        records.len() >= 2
            && effort == "medium"
            && signed_thinking_sent(&records)
            && records.iter().all(|r| r["status_code"] == 200),
        format!(
            "calls={} effort={effort} signed thinking sent back={}",
            records.len(),
            signed_thinking_sent(&records)
        ),
    ));

    // Compaction on a small window.
    let n = audit(&audit_file).len();
    let session = live.session("tight").await;
    for q in ["Paris", "Rome", "Madrid", "Lisbon", "Vienna", "Prague"]
        .map(|c| format!("Describe {c} for a visitor in about 400 words."))
    {
        live.prompt(&session, &q).await;
    }
    let records = audit(&audit_file)[n..].to_vec();
    let summaries = records
        .iter()
        .filter(|r| {
            r["request_body"]
                .to_string()
                .contains("context summarization assistant")
        })
        .count();
    results.push((
        "compaction on the Messages route",
        summaries >= 1 && records.iter().all(|r| r["status_code"] == 200),
        format!("calls={} compaction calls={summaries}", records.len()),
    ));

    for (name, ok, detail) in &results {
        println!("{} {name}  {detail}", if *ok { "PASS" } else { "FAIL" });
    }
    assert!(results.iter().all(|(_, ok, _)| *ok));
}
