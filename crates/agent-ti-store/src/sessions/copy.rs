//! Moving one agent's SQLite store into its Postgres schema (`agent-ti store copy`), so a
//! deployment that switches to a shared store keeps its conversations. Every row keeps its IDs.
use super::*;

/// The tables, in an order that keeps foreign keys whole and the outbox's triggers quiet: a
/// session's rows go in before `archive_seq`, which the message trigger checks, and `store_meta`,
/// whose `archive` key the creation trigger checks, goes in last.
const TABLES: &[&str] = &[
    "sessions",
    "create_keys",
    "commands",
    "session_images",
    "messages",
    "events",
    "cancel_keys",
    "steps",
    "plugin_state",
    "session_tools",
    "compactions",
    "tasks",
    "task_messages",
    "archive_seq",
    "archive_outbox",
    "archive_holds",
    "store_meta",
];

/// What a copy moved: rows per table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    pub rows: BTreeMap<String, u64>,
}

impl AgentStore {
    /// Copies the SQLite store at `path`, which must belong to this agent and not be in use, into
    /// this Postgres store, which must have no sessions yet. One transaction: all or nothing.
    pub async fn copy_from_sqlite(&self, path: &std::path::Path) -> StoreResult<Copied> {
        if self.dialect != Dialect::Postgres {
            return Err(StoreError::Invalid);
        }
        let source = AgentStore::open(path, &self.agent, self.limits.clone()).await?;
        let mut conn = self.begin().await?;
        let mut tx = conn.begin_with(self.begin.clone()).await.map_err(db)?;
        let existing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        if existing > 0 {
            return Err(StoreError::Conflict);
        }
        let mut copied = Copied::default();
        for table in TABLES {
            // Postgres decides each column's type; SQLite gives what it has of those columns.
            let columns: Vec<(String, String)> = sqlx::query_as(
                "SELECT column_name::text, data_type::text FROM information_schema.columns \
                 WHERE table_schema=current_schema() AND table_name=$1 ORDER BY ordinal_position",
            )
            .bind(table)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
            let names: Vec<&str> = columns.iter().map(|(n, _)| n.as_str()).collect();
            let select = format!("SELECT {} FROM {table}", names.join(","));
            let rows = sqlx::query(&select)
                .fetch_all(&source.readers)
                .await
                .map_err(db)?;
            let placeholders: Vec<String> = (1..=names.len()).map(|i| format!("${i}")).collect();
            let insert = format!(
                "INSERT INTO {table}({}) VALUES({}) ON CONFLICT DO NOTHING",
                names.join(","),
                placeholders.join(",")
            );
            let mut n = 0u64;
            for row in &rows {
                let mut q = sqlx::query(&insert);
                for (i, (_, kind)) in columns.iter().enumerate() {
                    q = if kind == "bigint" {
                        q.bind(row.try_get::<Option<i64>, _>(i).map_err(db)?)
                    } else {
                        q.bind(row.try_get::<Option<String>, _>(i).map_err(db)?)
                    };
                }
                n += q.execute(&mut *tx).await.map_err(db)?.rows_affected();
            }
            // Every row arrives, but store_meta's `agent`, which this store already has.
            let expected = if *table == "store_meta" {
                rows.len().saturating_sub(1)
            } else {
                rows.len()
            };
            if n < expected as u64 {
                return Err(StoreError::Invalid);
            }
            copied.rows.insert((*table).into(), n);
        }
        // New commands number on from the copied ones.
        sqlx::query("SELECT setval(pg_get_serial_sequence('commands','ordinal'), GREATEST((SELECT MAX(ordinal) FROM commands), 1))")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        // The instance a SQLite store generated is that process's; replicas name themselves.
        sqlx::query("DELETE FROM store_meta WHERE key='instance'")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        source.close().await;
        Ok(copied)
    }
}
