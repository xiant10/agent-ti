//! The session archive's side of the store: the outbox the triggers of migration 0013 fill, what
//! the shipper reads from it, lifecycle deletions and holds from t10-sessions, and continuing a
//! session from the archive. The workspace's `contracts/sessions/` is the contract.
use super::*;

/// One outbox row, with what its record is built from.
#[derive(Clone, Debug)]
pub struct OutboxRow {
    pub seq: i64,
    pub kind: String,
    /// When it happened, in Unix milliseconds.
    pub at: i64,
    /// A `message` row's message, its turn and whether its command is still pending.
    pub message: Option<OutboxMessage>,
}

#[derive(Clone, Debug)]
pub struct OutboxMessage {
    pub sequence: i64,
    pub message: Message,
    pub turn_id: String,
    pub pending: bool,
}

/// A session's header, as a `session.created` record carries it. `None` from
/// [`AgentStore::archive_batch`] means the session is gone, and its rows were dropped.
#[derive(Clone, Debug)]
pub struct ArchivedHeader {
    pub tenant_id: String,
    pub owner_user_id: String,
    pub agent_id: String,
    pub origin: Value,
    pub name: String,
    pub continues_from: Option<String>,
}

/// A hold as the lifecycle feed gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveHold {
    pub tenant_id: String,
    pub scope: String,
    pub owner_user_id: String,
}

impl AgentStore {
    /// Turns the outbox on, numbering every existing top-level session first: `session.created`,
    /// its messages in order, then `session.closed` if it's closed. Answers whether it did, which
    /// is only on the first start with an archive.
    pub async fn archive_enable(&self) -> StoreResult<bool> {
        let mut conn = self.begin().await?;
        let mut tx = conn.begin_with(self.begin.clone()).await.map_err(db)?;
        let on: Option<String> =
            sqlx::query_scalar("SELECT value FROM store_meta WHERE key='archive'")
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        if on.as_deref() == Some("on") {
            return Ok(false);
        }
        for statement in [
            "INSERT INTO archive_outbox(session_id,seq,kind,at) SELECT session_id,1,'session.created',created_at FROM sessions WHERE parent IS NULL",
            "INSERT INTO archive_outbox(session_id,seq,kind,message_sequence,at) \
             SELECT m.session_id, 1+ROW_NUMBER() OVER (PARTITION BY m.session_id ORDER BY m.sequence), 'message', m.sequence, COALESCE(m.created_at,s.last_active_at) \
             FROM messages m JOIN sessions s USING(tenant_id,agent_id,session_id) \
             WHERE s.parent IS NULL AND json_extract(m.payload,'$.role') IN ('user','assistant')",
            "INSERT INTO archive_outbox(session_id,seq,kind,at) \
             SELECT s.session_id, 1+(SELECT COUNT(*) FROM archive_outbox o WHERE o.session_id=s.session_id), 'session.closed', s.last_active_at \
             FROM sessions s WHERE s.parent IS NULL AND s.status='closed'",
            "INSERT INTO archive_seq(session_id,next) SELECT session_id, MAX(seq) FROM archive_outbox GROUP BY session_id",
            "INSERT INTO store_meta(key,value) VALUES('archive','on') ON CONFLICT(key) DO UPDATE SET value='on'",
        ] {
            sqlx::query(statement).execute(&mut *tx).await.map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(true)
    }

    /// How much waits to ship: rows, and the oldest one's time in milliseconds.
    pub async fn archive_lag(&self) -> StoreResult<(u64, Option<i64>)> {
        let mut conn = self.read().await?;
        let (count, oldest): (i64, Option<i64>) =
            sqlx::query_as("SELECT COUNT(*), MIN(at) FROM archive_outbox")
                .fetch_one(&mut *conn)
                .await
                .map_err(db)?;
        Ok((count as u64, oldest))
    }

    /// Sessions with rows to ship, the longest waiting first.
    pub async fn archive_pending(&self, limit: u32) -> StoreResult<Vec<String>> {
        let mut conn = self.read().await?;
        sqlx::query_scalar("SELECT session_id FROM archive_outbox GROUP BY session_id ORDER BY MIN(at), session_id LIMIT $1")
            .bind(i64::from(limit))
            .fetch_all(&mut *conn)
            .await
            .map_err(db)
    }

    /// The next rows of a session, in order, with its header. A session that is gone drops its
    /// rows and answers `None`.
    pub async fn archive_batch(
        &self,
        session_id: &str,
        limit: u32,
    ) -> StoreResult<Option<(ArchivedHeader, Vec<OutboxRow>)>> {
        let mut conn = self.read().await?;
        let header = sqlx::query("SELECT tenant_id,owner_user_id,agent_id,origin,COALESCE(json_extract(metadata,'$.title'),name),continues_from FROM sessions WHERE session_id=$1")
            .bind(session_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(db)?;
        let Some(h) = header else {
            drop(conn);
            self.archive_drop(session_id).await?;
            return Ok(None);
        };
        let header = ArchivedHeader {
            tenant_id: h.get(0),
            owner_user_id: h.get(1),
            agent_id: h.get(2),
            origin: serde_json::from_str(&h.get::<String, _>(3))
                .unwrap_or(json!({"trigger":"user"})),
            name: h.get(4),
            continues_from: h.get(5),
        };
        let rows = sqlx::query(
            "SELECT o.seq,o.kind,o.at,m.sequence,m.payload,COALESCE(c.turn_id,''),COALESCE(c.status,'completed') \
             FROM archive_outbox o \
             LEFT JOIN messages m ON m.session_id=o.session_id AND m.sequence=o.message_sequence \
             LEFT JOIN commands c ON c.tenant_id=m.tenant_id AND c.agent_id=m.agent_id AND c.session_id=m.session_id AND c.command_id=m.command_id \
             WHERE o.session_id=$1 ORDER BY o.seq LIMIT $2",
        )
        .bind(session_id)
        .bind(i64::from(limit))
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let message = match r.get::<Option<String>, _>(4) {
                Some(payload) => Some(OutboxMessage {
                    sequence: r.get(3),
                    message: serde_json::from_str(&payload).map_err(|_| StoreError::Unavailable)?,
                    turn_id: r.get(5),
                    pending: matches!(
                        r.get::<String, _>(6).as_str(),
                        "queued" | "running" | "parked"
                    ),
                }),
                None => None,
            };
            out.push(OutboxRow {
                seq: r.get(0),
                kind: r.get(1),
                at: r.get(2),
                message,
            });
        }
        Ok(Some((header, out)))
    }

    /// Tool results of a session's calls, by call ID, for servers whose results may be shown.
    pub async fn archive_tool_results(
        &self,
        session_id: &str,
        call_ids: &[String],
    ) -> StoreResult<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        if call_ids.is_empty() {
            return Ok(out);
        }
        let mut conn = self.read().await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT payload FROM messages WHERE session_id=$1 AND json_extract(payload,'$.role')='tool' AND json_extract(payload,'$.tool_call_id') IN (SELECT value FROM json_each($2))",
        )
        .bind(session_id)
        .bind(serde_json::to_string(call_ids).unwrap_or_default())
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
        for payload in rows {
            if let Ok(m) = serde_json::from_str::<Message>(&payload)
                && let Some(id) = m.tool_call_id
            {
                out.insert(id, m.content);
            }
        }
        Ok(out)
    }

    /// Removes a session's rows up to `through`, once the archive stored them.
    pub async fn archive_trim(&self, session_id: &str, through: i64) -> StoreResult<()> {
        let mut conn = self.begin().await?;
        sqlx::query("DELETE FROM archive_outbox WHERE session_id=$1 AND seq<=$2")
            .bind(session_id)
            .bind(through)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn archive_drop(&self, session_id: &str) -> StoreResult<()> {
        let mut conn = self.begin().await?;
        sqlx::query("DELETE FROM archive_outbox WHERE session_id=$1")
            .bind(session_id)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Top-level sessions a lifecycle deletion covers: one session, an owner's, or a tenant's.
    /// Each answer is the session's agent, ID and owner.
    pub async fn archive_matching(
        &self,
        tenant_id: &str,
        scope: &str,
        owner: &str,
        session_id: &str,
    ) -> StoreResult<Vec<(String, String, String)>> {
        let mut conn = self.read().await?;
        sqlx::query_as(
            "SELECT agent_id,session_id,owner_user_id FROM sessions WHERE parent IS NULL AND tenant_id=$1 \
             AND ($2='tenant' OR ($3='owner' AND owner_user_id=$4) OR ($5='session' AND session_id=$6))",
        )
        .bind(tenant_id)
        .bind(scope)
        .bind(scope)
        .bind(owner)
        .bind(scope)
        .bind(session_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)
    }

    /// Whether a session has work queued or running.
    pub async fn archive_busy(&self, tenant_id: &str, session_id: &str) -> StoreResult<bool> {
        let mut conn = self.read().await?;
        let busy: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM commands WHERE tenant_id=$1 AND session_id=$2 AND status IN ('queued','running')")
        .bind(tenant_id)
        .bind(session_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(db)?;
        Ok(busy > 0)
    }

    /// Whether anything in the store is queued or running, for drain.
    pub async fn archive_idle(&self) -> StoreResult<bool> {
        let mut conn = self.read().await?;
        let busy: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM commands WHERE status IN ('queued','running')",
        )
        .fetch_one(&mut *conn)
        .await
        .map_err(db)?;
        Ok(busy == 0)
    }

    /// Deletes a top-level session whole, its children, its events, steps and outbox rows with
    /// it, as a lifecycle deletion asks. Its work must have been cancelled first.
    pub async fn archive_delete(
        &self,
        tenant_id: &str,
        agent_id: &str,
        session_id: &str,
    ) -> StoreResult<()> {
        let _guard = self.write_guard(4096)?;
        let mut conn = self.begin().await?;
        let mut tx = conn.begin_with(self.begin.clone()).await.map_err(db)?;
        let mut ids: Vec<String> = sqlx::query_scalar(
            "SELECT session_id FROM sessions WHERE tenant_id=$1 AND agent_id=$2 AND parent=$3",
        )
        .bind(tenant_id)
        .bind(agent_id)
        .bind(session_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        ids.push(session_id.to_owned());
        for id in &ids {
            for table in maintenance::SESSION_TABLES {
                sqlx::query(&format!(
                    "DELETE FROM {table} WHERE tenant_id=$1 AND agent_id=$2 AND session_id=$3"
                ))
                .bind(tenant_id)
                .bind(agent_id)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            }
            for table in ["archive_outbox", "archive_seq"] {
                sqlx::query(&format!("DELETE FROM {table} WHERE session_id=$1"))
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
            }
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    /// Replaces the holds the store's own retention honours.
    pub async fn archive_set_holds(&self, holds: &[ArchiveHold]) -> StoreResult<()> {
        let mut conn = self.begin().await?;
        let mut tx = conn.begin_with(self.begin.clone()).await.map_err(db)?;
        sqlx::query("DELETE FROM archive_holds")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        for h in holds {
            sqlx::query(
                "INSERT INTO archive_holds(tenant_id,scope,owner_user_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            )
            .bind(&h.tenant_id)
            .bind(&h.scope)
            .bind(&h.owner_user_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    /// A session of this owner's that already continues `from`, on this replica.
    pub async fn continuation_of(&self, s: &UserScope, from: &str) -> StoreResult<Option<String>> {
        let mut conn = self.read().await?;
        sqlx::query_scalar("SELECT session_id FROM sessions WHERE tenant_id=$1 AND agent_id=$2 AND owner_user_id=$3 AND continues_from=$4 ORDER BY created_at LIMIT 1")
            .bind(&s.tenant_id)
            .bind(&s.agent_id)
            .bind(&s.user_id)
            .bind(from)
            .fetch_optional(&mut *conn)
            .await
            .map_err(db)
    }

    /// Creates a session that continues `from`, starting with its messages, in the same
    /// transaction, so its `session.created` record names what it continues.
    pub async fn create_continued(
        &self,
        r: CreateSession,
        from: &str,
        history: &[Message],
    ) -> StoreResult<(Session, bool)> {
        self.create_with(r, Some((from, history))).await
    }
}
