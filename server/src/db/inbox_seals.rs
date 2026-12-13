//! Ciphertexts of kept messages, one set per connection that could read the chat when the
//! message was kept.

use sqlx::PgExecutor;
use uuid::Uuid;

pub struct Part {
    pub chat_type: String,
    pub chat_id: String,
    pub message_id: String,
    pub kind: String,
    pub seq: i32,
    pub sealed: Vec<u8>,
}

pub struct NewSeal<'a> {
    pub connection_id: Uuid,
    pub kind: &'a str,
    pub seq: i32,
    pub sealed: &'a [u8],
}

/// The original body. A second insert of the same seal does nothing.
pub async fn insert_body(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
    chat_type: &str,
    chat_id: &str,
    message_id: &str,
    seal: NewSeal<'_>,
) -> sqlx::Result<()> {
    sqlx::query!(
        "INSERT INTO inbox_seals
             (account_id, chat_type, chat_id, message_id, connection_id, kind, seq, sealed)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT DO NOTHING",
        account_id,
        chat_type,
        chat_id,
        message_id,
        seal.connection_id,
        seal.kind,
        seal.seq,
        seal.sealed,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Replaces the edit seal. The edit event carries the whole new text, so only the latest is kept.
pub async fn upsert_edit(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
    chat_type: &str,
    chat_id: &str,
    message_id: &str,
    seal: NewSeal<'_>,
) -> sqlx::Result<()> {
    sqlx::query!(
        "INSERT INTO inbox_seals
             (account_id, chat_type, chat_id, message_id, connection_id, kind, seq, sealed)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (account_id, chat_type, chat_id, message_id, connection_id, kind, seq)
         DO UPDATE SET sealed = EXCLUDED.sealed",
        account_id,
        chat_type,
        chat_id,
        message_id,
        seal.connection_id,
        seal.kind,
        seal.seq,
        seal.sealed,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The seq of the next reaction seal. The writer is single-threaded, so nothing else takes it.
pub async fn next_reaction_seq(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
    chat_type: &str,
    chat_id: &str,
    message_id: &str,
    connection_id: Uuid,
) -> sqlx::Result<i32> {
    sqlx::query_scalar!(
        r#"SELECT coalesce(max(seq) + 1, 0) AS "seq!"
           FROM inbox_seals
           WHERE account_id = $1 AND chat_type = $2 AND chat_id = $3 AND message_id = $4
             AND connection_id = $5 AND kind = 'reaction'"#,
        account_id,
        chat_type,
        chat_id,
        message_id,
        connection_id,
    )
    .fetch_one(db)
    .await
}

/// Connections that already have the original body, with the public key to seal an edit or reaction.
pub struct Holder {
    pub connection_id: Uuid,
    pub public_key: Vec<u8>,
}

pub async fn holders(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
    chat_type: &str,
    chat_id: &str,
    message_id: &str,
) -> sqlx::Result<Vec<Holder>> {
    sqlx::query_as!(
        Holder,
        "SELECT s.connection_id, k.public_key
         FROM inbox_seals s
         JOIN connection_inbox_keys k ON k.connection_id = s.connection_id
         WHERE s.account_id = $1 AND s.chat_type = $2 AND s.chat_id = $3 AND s.message_id = $4
           AND s.kind = 'body'",
        account_id,
        chat_type,
        chat_id,
        message_id,
    )
    .fetch_all(db)
    .await
}

/// Every seal for these messages, for one connection.
pub async fn parts(
    db: impl PgExecutor<'_>,
    connection_id: Uuid,
    chat_types: &[String],
    chat_ids: &[String],
    message_ids: &[String],
) -> sqlx::Result<Vec<Part>> {
    sqlx::query_as!(
        Part,
        "SELECT s.chat_type, s.chat_id, s.message_id, s.kind, s.seq, s.sealed
         FROM inbox_seals s
         JOIN unnest($2::text[], $3::text[], $4::text[]) AS m (chat_type, chat_id, message_id)
           ON s.chat_type = m.chat_type AND s.chat_id = m.chat_id AND s.message_id = m.message_id
         WHERE s.connection_id = $1
         ORDER BY s.seq",
        connection_id,
        chat_types,
        chat_ids,
        message_ids,
    )
    .fetch_all(db)
    .await
}
