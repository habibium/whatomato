//! A connection's inbox public key, and the access-key wrap of its private key.

use anyhow::Context as _;
use sqlx::PgExecutor;
use uuid::Uuid;

use crate::inbox_key::InboxKey;

/// The inbox key an access key unlocks, creating it the first time this secret is presented.
///
/// # Errors
/// The key couldn't be stored or the stored wrap doesn't open with `secret`.
pub async fn unlock_access_key(
    db: &sqlx::PgPool,
    connection_id: Uuid,
    secret: &str,
) -> anyhow::Result<InboxKey> {
    if let Some(stored) = find(db, connection_id).await? {
        let wrap = stored
            .wrap
            .context("this connection has no access-key wrap")?;
        return InboxKey::open(connection_id, secret, &stored.public_key, &wrap);
    }
    let key = InboxKey::generate();
    let wrap = key.wrap(connection_id, secret)?;
    if insert(db, connection_id, key.public_key(), Some(&wrap)).await? {
        return Ok(key);
    }
    let stored = find(db, connection_id)
        .await?
        .context("inbox key disappeared")?;
    let wrap = stored
        .wrap
        .context("this connection has no access-key wrap")?;
    InboxKey::open(connection_id, secret, &stored.public_key, &wrap)
}

pub struct Stored {
    pub public_key: Vec<u8>,
    /// Set for an access key. Null when the connection signs in.
    pub wrap: Option<Vec<u8>>,
}

pub async fn find(db: impl PgExecutor<'_>, connection_id: Uuid) -> sqlx::Result<Option<Stored>> {
    sqlx::query_as!(
        Stored,
        "SELECT public_key, wrap FROM connection_inbox_keys WHERE connection_id = $1",
        connection_id,
    )
    .fetch_optional(db)
    .await
}

/// Inserts the key. `false` when the connection already has one.
pub async fn insert(
    db: impl PgExecutor<'_>,
    connection_id: Uuid,
    public_key: &[u8],
    wrap: Option<&[u8]>,
) -> sqlx::Result<bool> {
    let inserted = sqlx::query!(
        "INSERT INTO connection_inbox_keys (connection_id, public_key, wrap)
         VALUES ($1, $2, $3)
         ON CONFLICT DO NOTHING",
        connection_id,
        public_key,
        wrap,
    )
    .execute(db)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

/// Drops the key and every seal it could open. A message nobody can open, not even the owner,
/// goes now; one the owner can still open stays so a later grant can copy it.
pub async fn forget(db: &mut sqlx::PgConnection, connection_id: Uuid) -> sqlx::Result<()> {
    sqlx::query!(
        "DELETE FROM inbox_seals WHERE connection_id = $1",
        connection_id,
    )
    .execute(&mut *db)
    .await?;
    sqlx::query!(
        "DELETE FROM connection_inbox_keys WHERE connection_id = $1",
        connection_id,
    )
    .execute(&mut *db)
    .await?;
    sqlx::query!(
        "DELETE FROM inbox_messages m
         WHERE NOT EXISTS (
             SELECT 1 FROM inbox_seals s
             WHERE s.account_id = m.account_id AND s.chat_type = m.chat_type
               AND s.chat_id = m.chat_id AND s.message_id = m.message_id AND s.kind = 'body'
         )
           AND NOT EXISTS (
             SELECT 1 FROM owner_seals o
             WHERE o.account_id = m.account_id AND o.chat_type = m.chat_type
               AND o.chat_id = m.chat_id AND o.message_id = m.message_id AND o.kind = 'body'
         )",
    )
    .execute(&mut *db)
    .await?;
    Ok(())
}

/// A connection that may receive new seals: not expired, public key in hand. Paused ones included.
pub struct Recipient {
    pub account_id: Uuid,
    pub connection_id: Uuid,
    pub grant: serde_json::Value,
    pub public_key: Vec<u8>,
}

pub async fn recipients(db: impl PgExecutor<'_>) -> sqlx::Result<Vec<Recipient>> {
    sqlx::query_as!(
        Recipient,
        r#"SELECT a.id AS account_id, c.id AS connection_id, c."grant", k.public_key
           FROM agent_connections c
           JOIN connection_inbox_keys k ON k.connection_id = c.id
           JOIN whatsapp_accounts a ON a.user_id = c.user_id
           WHERE c.expires_at IS NULL OR c.expires_at > now()"#,
    )
    .fetch_all(db)
    .await
}
