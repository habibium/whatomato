use chrono::{DateTime, Utc};
use sqlx::PgExecutor;
use uuid::Uuid;

pub struct Part {
    pub account_id: Uuid,
    pub chat_type: String,
    pub chat_id: String,
    pub message_id: String,
    pub kind: String,
    pub seq: i32,
    pub sealed: Vec<u8>,
}

pub struct Missing {
    pub account_id: Uuid,
    pub chat_type: String,
    pub chat_id: String,
    pub message_id: String,
    pub seq: i64,
}

pub struct NewSeal<'a> {
    pub account_id: Uuid,
    pub chat_type: &'a str,
    pub chat_id: &'a str,
    pub message_id: &'a str,
    pub user_id: Uuid,
    pub kind: &'a str,
    pub seq: i32,
    pub sealed: &'a [u8],
}

pub async fn insert(db: impl PgExecutor<'_>, seal: NewSeal<'_>) -> sqlx::Result<()> {
    sqlx::query!(
        "INSERT INTO owner_seals
             (account_id, chat_type, chat_id, message_id, user_id, kind, seq, sealed)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (account_id, chat_type, chat_id, message_id, user_id, kind, seq)
         DO UPDATE SET sealed = EXCLUDED.sealed
         WHERE owner_seals.kind = 'edit'",
        seal.account_id,
        seal.chat_type,
        seal.chat_id,
        seal.message_id,
        seal.user_id,
        seal.kind,
        seal.seq,
        seal.sealed,
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn next_reaction_seq(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
    chat_type: &str,
    chat_id: &str,
    message_id: &str,
    user_id: Uuid,
) -> sqlx::Result<i32> {
    let seq = sqlx::query_scalar!(
        "SELECT coalesce(max(seq), -1) AS \"seq!\"
         FROM owner_seals
         WHERE account_id = $1 AND chat_type = $2 AND chat_id = $3 AND message_id = $4
           AND user_id = $5 AND kind = 'reaction'",
        account_id,
        chat_type,
        chat_id,
        message_id,
        user_id,
    )
    .fetch_one(db)
    .await?;
    Ok(seq + 1)
}

pub async fn has_body(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
    chat_type: &str,
    chat_id: &str,
    message_id: &str,
    user_id: Uuid,
) -> sqlx::Result<bool> {
    let found = sqlx::query_scalar!(
        "SELECT EXISTS (
             SELECT 1 FROM owner_seals
             WHERE account_id = $1 AND chat_type = $2 AND chat_id = $3 AND message_id = $4
               AND user_id = $5 AND kind = 'body'
         ) AS \"exists!\"",
        account_id,
        chat_type,
        chat_id,
        message_id,
        user_id,
    )
    .fetch_one(db)
    .await?;
    Ok(found)
}

/// Messages the owner can open that `connection_id` has no body seal for, oldest kept first.
pub struct MissingQuery<'a> {
    pub user_id: Uuid,
    pub connection_id: Uuid,
    pub since: Option<DateTime<Utc>>,
    pub after_seq: Option<i64>,
    pub include_unlisted: bool,
    pub allow_types: &'a [String],
    pub allow_ids: &'a [String],
    pub deny_types: &'a [String],
    pub deny_ids: &'a [String],
    pub limit: i64,
}

pub async fn missing_bodies(
    db: impl PgExecutor<'_>,
    query: MissingQuery<'_>,
) -> sqlx::Result<Vec<Missing>> {
    sqlx::query_as!(
        Missing,
        "SELECT m.account_id, m.chat_type, m.chat_id, m.message_id, m.kept_seq AS seq
         FROM inbox_messages m
         JOIN whatsapp_accounts a ON a.id = m.account_id
         JOIN owner_seals o ON o.account_id = m.account_id AND o.chat_type = m.chat_type
             AND o.chat_id = m.chat_id AND o.message_id = m.message_id
             AND o.user_id = $1 AND o.kind = 'body'
         WHERE a.user_id = $1
           AND ($2::timestamptz IS NULL OR m.sent_at >= $2)
           AND ($3::bigint IS NULL OR m.kept_seq > $3)
           AND (m.expires_at IS NULL OR m.expires_at > now())
           AND NOT EXISTS (
               SELECT 1 FROM inbox_seals s
               WHERE s.account_id = m.account_id AND s.chat_type = m.chat_type
                 AND s.chat_id = m.chat_id AND s.message_id = m.message_id
                 AND s.connection_id = $4 AND s.kind = 'body'
           )
           AND (
               (m.chat_type, m.chat_id) IN (
                   SELECT * FROM unnest($5::text[], $6::text[]) AS allowed (chat_type, chat_id)
               )
               OR (
                   $7::boolean
                   AND (m.chat_type, m.chat_id) NOT IN (
                       SELECT * FROM unnest($8::text[], $9::text[]) AS denied (chat_type, chat_id)
                   )
               )
           )
         ORDER BY m.kept_seq
         LIMIT $10",
        query.user_id,
        query.since,
        query.after_seq,
        query.connection_id,
        query.allow_types,
        query.allow_ids,
        query.include_unlisted,
        query.deny_types,
        query.deny_ids,
        query.limit,
    )
    .fetch_all(db)
    .await
}

pub async fn parts_for(
    db: impl PgExecutor<'_>,
    user_id: Uuid,
    message_ids: &[String],
) -> sqlx::Result<Vec<Part>> {
    sqlx::query_as!(
        Part,
        "SELECT account_id, chat_type, chat_id, message_id, kind, seq, sealed
         FROM owner_seals
         WHERE user_id = $1 AND message_id = ANY($2)
         ORDER BY message_id, kind, seq",
        user_id,
        message_ids,
    )
    .fetch_all(db)
    .await
}
