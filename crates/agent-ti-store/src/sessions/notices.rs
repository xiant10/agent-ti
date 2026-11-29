//! Notices between replicas sharing one Postgres store, over LISTEN/NOTIFY on the agent's schema.
//! A commit that wrote events tells the others which session reached which sequence, and a cancel
//! names the runs it cancelled. Each notice is sent inside its transaction, so it's delivered only
//! if that commits, and never before. A replica ignores its own: they already reached it through
//! the commit listener. A lost connection loses notices, so a listener catches up on reconnect.
use super::*;

/// What another replica did.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// A session's events reached `sequence`.
    Events { session: String, sequence: i64 },
    /// These running commands were cancelled.
    Cancel(Vec<String>),
}

/// The notices of one agent's store, from other replicas.
pub struct Notices {
    listener: sqlx::postgres::PgListener,
    me: Option<String>,
}
impl Notices {
    /// The next notice. An error means the connection is gone: open a new listener and catch up.
    pub async fn next(&mut self) -> StoreResult<Notice> {
        loop {
            let n = self.listener.recv().await.map_err(db)?;
            let Ok(v) = serde_json::from_str::<Value>(n.payload()) else {
                continue;
            };
            if self.me.is_some() && v["r"].as_str() == self.me.as_deref() {
                continue;
            }
            if let (Some(session), Some(sequence)) = (v["s"].as_str(), v["q"].as_i64()) {
                return Ok(Notice::Events {
                    session: session.into(),
                    sequence,
                });
            }
            if let Some(commands) = v["c"].as_array() {
                return Ok(Notice::Cancel(
                    commands
                        .iter()
                        .filter_map(|c| c.as_str().map(str::to_owned))
                        .collect(),
                ));
            }
        }
    }
}

impl AgentStore {
    /// Commits, telling other replicas of the events written, then publishes them here.
    pub(crate) async fn commit(
        &self,
        mut tx: Transaction<'_, Any>,
        out: Committed,
    ) -> StoreResult<()> {
        if self.dialect == Dialect::Postgres && !out.is_empty() {
            let mut last: BTreeMap<&str, i64> = BTreeMap::new();
            for (session, event) in &out {
                let at = last.entry(session.as_str()).or_insert(event.sequence);
                *at = (*at).max(event.sequence);
            }
            for (session, sequence) in last {
                self.notify(&mut tx, json!({"s": session, "q": sequence}))
                    .await?;
            }
        }
        tx.commit().await.map_err(db)?;
        self.publish(out);
        Ok(())
    }
    /// Sends a notice inside `tx`, on a shared store.
    pub(crate) async fn notify(
        &self,
        tx: &mut Transaction<'_, Any>,
        mut notice: Value,
    ) -> StoreResult<()> {
        if self.dialect != Dialect::Postgres {
            return Ok(());
        }
        notice["r"] = json!(self.replica_name());
        sqlx::query("SELECT pg_notify($1,$2)")
            .bind(&self.channel)
            .bind(notice.to_string())
            .execute(&mut **tx)
            .await
            .map_err(db)?;
        Ok(())
    }
    /// Listens for other replicas' notices; `None` on a store only this process opens.
    pub async fn notices(&self) -> StoreResult<Option<Notices>> {
        let Some(url) = &self.url else {
            return Ok(None);
        };
        let mut listener = sqlx::postgres::PgListener::connect(url).await.map_err(db)?;
        listener.listen(&self.channel).await.map_err(db)?;
        Ok(Some(Notices {
            listener,
            me: self.replica_name(),
        }))
    }
    /// A session's committed events after `after`, for a stream that another replica's commit
    /// moved on. It doesn't check ownership: what it returns goes only to streams that did.
    pub async fn events_since(
        &self,
        session: &str,
        after: i64,
        limit: u32,
    ) -> StoreResult<Vec<DurableEvent>> {
        let rows = sqlx::query("SELECT sequence,payload FROM events WHERE session_id=$1 AND sequence>$2 ORDER BY sequence LIMIT $3")
            .bind(session)
            .bind(after)
            .bind(i64::from(limit.clamp(1, 500)))
            .fetch_all(&self.readers)
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                Ok(DurableEvent {
                    sequence: r.get(0),
                    payload: decode(r.get(1))?,
                })
            })
            .collect()
    }
}

/// The right to ship a shared store's archive outbox: one replica holds it at a time, as a
/// session-level advisory lock on a connection of its own, released when that closes.
pub struct ShipperLock {
    conn: sqlx::AnyConnection,
}
impl ShipperLock {
    /// Whether the lock is still held: its connection still answers.
    pub async fn held(&mut self) -> bool {
        sqlx::query("SELECT 1")
            .execute(&mut self.conn)
            .await
            .is_ok()
    }
}
impl AgentStore {
    /// Takes the shipping lock if no other replica holds it. Always granted on a local store.
    pub async fn try_ship_lock(&self) -> StoreResult<Option<ShipperLock>> {
        let Some(url) = &self.url else {
            return Ok(None);
        };
        let mut conn = <sqlx::AnyConnection as sqlx::Connection>::connect(url)
            .await
            .map_err(db)?;
        let got: i64 = sqlx::query_scalar(
            "SELECT CASE WHEN pg_try_advisory_lock(7411, hashtext($1)) THEN 1 ELSE 0 END",
        )
        .bind(&self.channel)
        .fetch_one(&mut conn)
        .await
        .map_err(db)?;
        Ok((got == 1).then_some(ShipperLock { conn }))
    }
}
