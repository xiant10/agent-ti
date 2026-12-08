//! The Postgres schema must hold what the SQLite one does: same tables, same columns.
use agent_ti_store::{AgentStore, StoreLimits, testing};

fn limits() -> StoreLimits {
    StoreLimits {
        max_sessions_per_tenant: 100,
        max_sessions_per_user: 100,
        max_queued_per_tenant: 100,
        max_queued_per_session: 16,
        max_input_bytes: 1 << 20,
        restart_limit: 3,
    }
}

#[tokio::test]
async fn schemas_match() {
    let Some(url) = testing::postgres_url() else {
        eprintln!("TEST_DATABASE_URL unset: skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let sqlite = AgentStore::open(&dir.path().join("a.sqlite"), "a", limits())
        .await
        .unwrap();
    let agent = testing::fresh_agent();
    let postgres = AgentStore::open_postgres(&url, &agent, limits())
        .await
        .unwrap();
    let (left, right) = (sqlite.columns().await, postgres.columns().await);
    postgres.close().await;
    testing::drop_schema(&url, &agent).await;
    assert_eq!(left, right);
}

#[tokio::test]
async fn a_schema_belongs_to_one_agent() {
    let Some(url) = testing::postgres_url() else {
        return;
    };
    let agent = testing::fresh_agent();
    let first = AgentStore::open_postgres(&url, &agent, limits())
        .await
        .unwrap();
    // A second replica opens the same schema: no lock stops it.
    let second = AgentStore::open_postgres(&url, &agent, limits())
        .await
        .unwrap();
    first.close().await;
    second.close().await;
    testing::drop_schema(&url, &agent).await;
}

/// Skill workflows were removed: a store whose sessions kept a flow trace (`0009` on SQLite, `0001`
/// on Postgres) loses the column when it migrates, on both.
#[tokio::test]
async fn sessions_keep_no_flow_trace() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = AgentStore::open(&dir.path().join("a.sqlite"), "a", limits())
        .await
        .unwrap();
    let columns = sqlite.columns().await;
    assert!(!columns["sessions"].contains(&"flow".to_string()));
    let Some(url) = testing::postgres_url() else {
        return;
    };
    let agent = testing::fresh_agent();
    let postgres = AgentStore::open_postgres(&url, &agent, limits())
        .await
        .unwrap();
    let columns = postgres.columns().await;
    postgres.close().await;
    testing::drop_schema(&url, &agent).await;
    assert!(!columns["sessions"].contains(&"flow".to_string()));
}
