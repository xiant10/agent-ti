//! Files in a conversation (`docs/api.md`, "Files"): a real server against a fake auth service,
//! model and workspace server. The `files` capability, what a prompt's file parts may carry, what
//! reaches the model on both wires, and the transcript's `files`.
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
}

async fn chat(State(f): State<Fakes>, Json(body): Json<Value>) -> Response {
    let slow = body["messages"]
        .as_array()
        .is_some_and(|m| m.last().unwrap()["content"] == "slow");
    // A long file: the first reply is cut off inside its call's arguments, as a provider cuts it.
    let cut = body["messages"]
        .as_array()
        .is_some_and(|m| m.last().unwrap()["content"] == "write a long file");
    f.model_requests.lock().unwrap().push(body);
    if cut {
        let body = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "workspace_read", "arguments": "{\"path\": \"a.py\""}}]}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "length"}], "usage": {"prompt_tokens": 10, "completion_tokens": 256}})
        );
        return ([("content-type", "text/event-stream")], body).into_response();
    }
    if slow {
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let body = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices": [{"delta": {"content": "好的。"}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 10, "completion_tokens": 2}})
    );
    ([("content-type", "text/event-stream")], body).into_response()
}

async fn messages(State(f): State<Fakes>, Json(body): Json<Value>) -> Response {
    f.model_requests.lock().unwrap().push(body);
    let events = [
        json!({"type": "message_start", "message": {"id": "msg", "type": "message", "role": "assistant", "model": "m", "content": [], "usage": {"input_tokens": 10, "output_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "好的。"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
        json!({"type": "message_stop"}),
    ];
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    ([("content-type", "text/event-stream")], body).into_response()
}

/// The workspace server, as the tool gateway lists it.
async fn workspace(Json(body): Json<Value>) -> impl IntoResponse {
    let result = match body["method"].as_str().unwrap_or("") {
        "initialize" => {
            json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "workspace", "version": "1"}})
        }
        "tools/list" => {
            json!({"tools": [{"name": "workspace_read", "description": "Read a file.", "inputSchema": {"type": "object"}}]})
        }
        _ => json!({}),
    };
    Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result}))
}

async fn start_fakes() -> (Fakes, String) {
    let fakes = Fakes::default();
    let app = Router::new()
        .route(
            "/jwks",
            get(|| async { ([("content-type", "application/json")], JWKS).into_response() }),
        )
        .route("/v1/chat/completions", post(chat))
        .route("/v1/messages", post(messages))
        .route("/mcp", post(workspace))
        .with_state(fakes.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (fakes, url)
}

/// Starts agent-ti with its workspace server at `workspace_url` (empty turns it off), on `api`.
async fn boot(fakes_url: &str, dir: &std::path::Path, workspace_url: &str, api: &str) -> String {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::fs::write(dir.join("instructions.md"), "You are Ti.").unwrap();
    let main = json!({"provider": "openai-compatible", "api": api, "modelId": "main", "baseUrl": format!("{fakes_url}/v1"), "contextWindow": 128000, "maxOutputTokens": 256});
    let config = json!({
        "agent": "ti",
        "auth": {"kind": "jwt"},
        "models": {"main": main},
        "defaultProfile": "chat",
        "profiles": {"chat": {"model": "main", "thinkingLevel": "off"}},
        "instructions": [{"name": "base", "file": "instructions.md", "tag": false}],
        "mcpServers": [{"name": "workspace", "transport": "http", "url": workspace_url, "prefix": ""}],
        "uploads": {"server": "workspace"},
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

struct Ti {
    base: String,
    issuer: String,
}

impl Ti {
    fn token(&self, user: &str) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some("greeting".into());
        let now = jiff::Timestamp::now().as_second();
        let claims = json!({"sub": user, "tid": "acme", "iss": self.issuer, "aud": "t10", "iat": now, "exp": now + 600, "scope": "agent:use"});
        jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_ec_pem(KEY).unwrap(),
        )
        .unwrap()
    }

    async fn rpc(&self, method: &str, params: Value, session: Option<&str>) -> (u16, Value) {
        let mut req = reqwest::Client::new()
            .post(format!("{}/agent", self.base))
            .bearer_auth(self.token("u1"))
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        if let Some(s) = session {
            req = req.header("agent-session-id", s);
        }
        let response = req.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap())
    }

    async fn session(&self) -> (String, Vec<Value>) {
        let (_, created) = self.rpc("session.create", json!({}), None).await;
        (
            created["result"]["sessionId"].as_str().unwrap().to_owned(),
            created["result"]["capabilities"]
                .as_array()
                .unwrap()
                .clone(),
        )
    }

    async fn prompt(&self, session: &str, key: &str, input: Value) -> (u16, Value) {
        self.rpc(
            "session.prompt",
            json!({"input": input, "requestId": key, "wait": false}),
            Some(session),
        )
        .await
    }

    async fn answered(&self, session: &str, answers: usize) -> Vec<Value> {
        for _ in 0..200 {
            let (_, v) = self.rpc("session.messages", json!({}), Some(session)).await;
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
}

async fn start(workspace: bool, api: &str) -> (Fakes, Ti) {
    let dir = tempfile::tempdir().unwrap().keep();
    start_in(&dir, workspace, api).await
}

async fn start_in(dir: &std::path::Path, workspace: bool, api: &str) -> (Fakes, Ti) {
    let (fakes, url) = start_fakes().await;
    let workspace_url = if workspace {
        format!("{url}/mcp")
    } else {
        String::new()
    };
    let base = boot(&url, dir, &workspace_url, api).await;
    (fakes, Ti { base, issuer: url })
}

/// The last model request's last user message, as text.
fn last_user(fakes: &Fakes) -> String {
    let requests = fakes.model_requests.lock().unwrap();
    let messages = requests.last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone();
    let content = messages.iter().rev().find(|m| m["role"] == "user").unwrap()["content"].clone();
    match content {
        Value::String(s) => s,
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => panic!("content {other}"),
    }
}

fn file(name: &str, mime: &str, size: u64) -> Value {
    json!({"type": "file", "uploadId": format!("upl_{name}"), "name": name, "path": format!("uploads/{name}"), "mimeType": mime, "size": size})
}

const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

async fn what_the_model_sees(api: &str) {
    let (fakes, ti) = start(true, api).await;
    let (session, caps) = ti.session().await;
    assert!(caps.contains(&json!("files")), "{caps:?}");

    // A spreadsheet: a note only, nothing of its bytes.
    let (status, _) = ti
        .prompt(
            &session,
            "p1",
            json!([{"type": "text", "text": "汇总一下各区域销售额"}, file("sales.xlsx", XLSX, 2411520)]),
        )
        .await;
    assert_eq!(status, 200);
    let messages = ti.answered(&session, 1).await;
    assert_eq!(
        last_user(&fakes),
        format!(
            "汇总一下各区域销售额\n\n[uploaded: sales.xlsx, 2.3 MB, {XLSX} → uploads/sales.xlsx in your workspace]"
        )
    );
    // The transcript lists the file, and the typed text is as typed.
    let user = messages.iter().find(|m| m["role"] == "user").unwrap();
    assert_eq!(user["text"], "汇总一下各区域销售额");
    assert_eq!(
        user["files"],
        json!([{"name": "sales.xlsx", "path": "uploads/sales.xlsx", "mimeType": XLSX, "size": 2411520}])
    );

    // A short Markdown file: the note and its whole text.
    let mut notes = file("notes.md", "text/markdown", 14);
    notes["text"] = json!("# 会议\n明天十点");
    let (status, _) = ti
        .prompt(
            &session,
            "p2",
            json!([{"type": "text", "text": "看看"}, notes]),
        )
        .await;
    assert_eq!(status, 200);
    let messages = ti.answered(&session, 2).await;
    let seen = last_user(&fakes);
    assert!(
        seen.contains("[uploaded: notes.md, 14 B, text/markdown → uploads/notes.md in your workspace]\n<file path=\"uploads/notes.md\" complete=\"true\">\n# 会议\n明天十点\n</file>"),
        "{seen}"
    );
    // The transcript never holds the file's text.
    let listed = messages.iter().rev().find(|m| m["role"] == "user").unwrap();
    assert_eq!(listed["text"], "看看");
    assert!(!listed.to_string().contains("明天十点"), "{listed}");

    // A PDF excerpt, with no typed text: its beginning, and where the rest is.
    let mut pdf = file("contract.pdf", "application/pdf", 90000);
    pdf["text"] = json!("第一条 租期三年");
    pdf["excerpt"] = json!(true);
    let (status, _) = ti.prompt(&session, "p3", json!([pdf])).await;
    assert_eq!(status, 200);
    ti.answered(&session, 3).await;
    let seen = last_user(&fakes);
    assert!(
        seen.starts_with("[uploaded: contract.pdf, 87.9 KB, application/pdf → uploads/contract.pdf in your workspace]\n<file path=\"uploads/contract.pdf\" complete=\"false\">\n第一条 租期三年\n</file>"),
        "{seen}"
    );
    assert!(
        seen.contains("the rest is at uploads/contract.pdf"),
        "{seen}"
    );
    // An earlier message keeps its file text on later rounds.
    let requests = fakes.model_requests.lock().unwrap();
    assert!(
        requests.last().unwrap().to_string().contains("明天十点"),
        "an earlier file's text left the request"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn files_reach_the_model_on_chat_completions() {
    what_the_model_sees("chat-completions").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_reach_the_model_on_the_messages_api() {
    what_the_model_sees("anthropic-messages").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn file_parts_are_bounded() {
    let (_, ti) = start(true, "chat-completions").await;
    let (session, _) = ti.session().await;
    let refused = |key: &str, input: Value| {
        let ti = &ti;
        let session = session.clone();
        let key = key.to_owned();
        async move {
            let (status, body) = ti.prompt(&session, &key, input).await;
            assert_eq!(status, 400, "{body}");
            body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        }
    };
    for path in [
        "/etc/passwd",
        "uploads/../secret",
        "notes.txt",
        "uploads/",
        "uploads/a\\b",
    ] {
        let mut part = file("x.txt", "text/plain", 1);
        part["path"] = json!(path);
        refused(path, json!([{"type": "text", "text": "x"}, part])).await;
    }
    let eleven: Vec<Value> = (0..11)
        .map(|n| file(&format!("f{n}.txt"), "text/plain", 1))
        .collect();
    assert!(refused("eleven", json!(eleven)).await.contains("10"));
    let mut big = file("big.txt", "text/plain", 70000);
    big["text"] = json!("x".repeat(65 * 1024));
    assert!(refused("big", json!([big])).await.contains("64"));
    let four: Vec<Value> = (0..4)
        .map(|n| {
            let mut f = file(&format!("t{n}.txt"), "text/plain", 60000);
            f["text"] = json!("y".repeat(60 * 1024));
            f
        })
        .collect();
    assert!(refused("four", json!(four)).await.contains("200"));
    let mut nameless = file("x.txt", "text/plain", 1);
    nameless["name"] = json!("");
    refused("nameless", json!([nameless])).await;
    // Nothing refused reached the transcript.
    let (_, v) = ti.rpc("session.messages", json!({}), Some(&session)).await;
    assert_eq!(v["result"]["messages"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_workspace_there_are_no_files() {
    let (_, ti) = start(false, "chat-completions").await;
    let (session, caps) = ti.session().await;
    assert!(!caps.contains(&json!("files")), "{caps:?}");
    let (status, body) = ti
        .prompt(
            &session,
            "p1",
            json!([{"type": "text", "text": "x"}, file("x.txt", "text/plain", 1)]),
        )
        .await;
    assert_eq!(status, 400);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("can't take files")
    );
}

/// One message whose stored data is bad fails alone: its conversation says so, and the next
/// message, there or anywhere, is answered. It used to stop the agent for everyone.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_cant_be_stored_fails_alone() {
    let dir = tempfile::tempdir().unwrap().keep();
    let (_, ti) = start_in(&dir, true, "chat-completions").await;
    let (session, _) = ti.session().await;
    assert_eq!(ti.prompt(&session, "p1", json!("slow")).await.0, 200);
    // Waits behind the slow one, while its stored files are damaged.
    let input = json!([{"type": "text", "text": "read it"}, file("a.txt", "text/plain", 1)]);
    assert_eq!(ti.prompt(&session, "p2", input).await.0, 200);
    let store = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "sqlite"))
        .unwrap();
    let db = sqlx::SqlitePool::connect(&format!("sqlite://{}", store.display()))
        .await
        .unwrap();
    let damaged = sqlx::query(
        "UPDATE commands SET files='[broken' WHERE request_key='p2' AND status='queued'",
    )
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(damaged.rows_affected(), 1);
    db.close().await;
    assert_eq!(
        ti.prompt(&session, "p3", json!("still there?")).await.0,
        200
    );
    let messages = ti.answered(&session, 2).await;
    let asked: Vec<_> = messages
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| m["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(asked, ["slow", "still there?"]);
    let ready = reqwest::get(format!("{}/readyz", ti.base)).await.unwrap();
    assert!(
        ready.status().is_success(),
        "the agent stopped admitting work"
    );
}

/// A call cut off mid-arguments goes back to the model as an object, or the provider refuses the
/// next request and the run dies, as it did on the demo.
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_off_call_goes_back_whole_on_chat_completions() {
    let (fakes, ti) = start(true, "chat-completions").await;
    let (session, _) = ti.session().await;
    let (status, _) = ti.prompt(&session, "p1", json!("write a long file")).await;
    assert_eq!(status, 200);
    for _ in 0..200 {
        if fakes.model_requests.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let requests = fakes.model_requests.lock().unwrap().clone();
    let messages = requests[1]["messages"].as_array().unwrap();
    let call = messages
        .iter()
        .find_map(|m| m["tool_calls"][0]["function"]["arguments"].as_str())
        .unwrap();
    assert!(
        serde_json::from_str::<Value>(call).unwrap().is_object(),
        "{call}"
    );
    let told = messages.last().unwrap();
    assert_eq!(told["role"], "tool");
    assert!(
        told["content"].as_str().unwrap().contains("256 tokens"),
        "{told}"
    );
}
