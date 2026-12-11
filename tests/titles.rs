//! A session takes its title from the first message sent to it, and says it's empty until then
//! (`conversation-history` in the workspace's fix-conversation-history).
use agent_ti_store::*;
use serde_json::{Value, json};

fn scope() -> UserScope {
    UserScope {
        tenant_id: "a".into(),
        agent_id: "ti".into(),
        user_id: "alice".into(),
    }
}
fn limits() -> StoreLimits {
    StoreLimits {
        max_sessions_per_tenant: 100,
        max_sessions_per_user: 100,
        max_queued_per_tenant: 100,
        max_queued_per_session: 10,
        max_input_bytes: 4096,
        restart_limit: 5,
    }
}
fn create(id: &str, metadata: Value) -> CreateSession {
    CreateSession {
        scope: scope(),
        session_id: id.into(),
        request_key: id.into(),
        profile: "chat".into(),
        config_version: "test".into(),
        origin: json!({"trigger":"user"}),
        metadata,
        child: None,
    }
}
fn submit(id: &str, key: &str, input: &str, images: Vec<NewImage>) -> Submit {
    Submit {
        scope: scope(),
        session_id: id.into(),
        request_key: key.into(),
        fingerprint: digest(&json!(key)),
        input: input.into(),
        turn_id: key.into(),
        traceparent: None,
        reply: None,
        when_busy: None,
        images,
        files: vec![],
    }
}
fn title(s: &Session) -> Option<&str> {
    s.metadata.get("title").and_then(Value::as_str)
}

#[test]
fn the_title_is_the_first_line_cut_to_sixty() {
    assert_eq!(
        title_of("\n  How many tasks?  \nPer status").as_deref(),
        Some("How many tasks?")
    );
    assert_eq!(title_of("   \n\t"), None);
    let long = "x".repeat(80);
    let cut = title_of(&long).unwrap();
    assert_eq!(cut.chars().count(), 60);
    assert!(cut.ends_with('…'));
    assert_eq!(title_of(&"汉".repeat(60)).unwrap().chars().count(), 60);
}

#[tokio::test]
async fn a_session_takes_its_title_from_its_first_message_and_is_empty_until_then() {
    let dir = tempfile::tempdir().unwrap();
    let store = AgentStore::open(&dir.path().join("ti.sqlite"), "ti", limits())
        .await
        .unwrap();
    let id = "ti.r0.1";
    let (created, _) = store.create(create(id, json!({}))).await.unwrap();
    assert!(created.empty);
    assert_eq!(
        serde_json::to_value(&created).unwrap()["empty"],
        json!(true)
    );
    let listed = store.list(&scope(), "", 10).await.unwrap();
    assert!(
        listed
            .iter()
            .any(|s| s.session_id == id && s.empty && title(s).is_none())
    );

    store
        .admit(submit(
            id,
            "k1",
            "How many tasks do I have?\nPer status, please.",
            vec![],
        ))
        .await
        .unwrap();
    let after = store.state(&scope(), id).await.unwrap().session;
    assert!(!after.empty);
    assert!(serde_json::to_value(&after).unwrap().get("empty").is_none());
    assert_eq!(title(&after), Some("How many tasks do I have?"));

    // A second message doesn't change it.
    store
        .admit(submit(id, "k2", "Something else", vec![]))
        .await
        .unwrap();
    assert_eq!(
        title(&store.state(&scope(), id).await.unwrap().session),
        Some("How many tasks do I have?")
    );
}

#[tokio::test]
async fn a_given_title_stays_a_blank_one_is_replaced_and_pictures_set_none() {
    let dir = tempfile::tempdir().unwrap();
    let store = AgentStore::open(&dir.path().join("ti.sqlite"), "ti", limits())
        .await
        .unwrap();
    store
        .create(create("ti.r0.given", json!({"title": "Refund limit"})))
        .await
        .unwrap();
    store
        .admit(submit("ti.r0.given", "k", "Hello", vec![]))
        .await
        .unwrap();
    assert_eq!(
        title(&store.state(&scope(), "ti.r0.given").await.unwrap().session),
        Some("Refund limit")
    );

    store
        .create(create("ti.r0.blank", json!({"title": " ", "pinned": true})))
        .await
        .unwrap();
    store
        .admit(submit("ti.r0.blank", "k", "Hello", vec![]))
        .await
        .unwrap();
    let blank = store.state(&scope(), "ti.r0.blank").await.unwrap().session;
    assert_eq!(title(&blank), Some("Hello"));
    assert_eq!(blank.metadata["pinned"], json!(true));

    store
        .create(create("ti.r0.picture", json!({})))
        .await
        .unwrap();
    let picture = NewImage {
        mime_type: "image/png".into(),
        data: "iVBORw0KGgo=".into(),
    };
    store
        .admit(submit("ti.r0.picture", "k", "", vec![picture]))
        .await
        .unwrap();
    let pictured = store
        .state(&scope(), "ti.r0.picture")
        .await
        .unwrap()
        .session;
    assert!(title(&pictured).is_none());
    assert!(!pictured.empty);
}
