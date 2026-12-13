use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor, types::Json};
use uuid::Uuid;

use super::agent_sign_ins::Target;

pub const PENDING: &str = "pending";
pub const APPROVED: &str = "approved";
pub const DENIED: &str = "denied";
pub const USED: &str = "used";

pub struct NewDeviceCode<'a> {
    pub device_code_hash: &'a [u8],
    pub user_code_hash: &'a [u8],
    pub client_id: &'a str,
    pub client_name: &'a str,
    pub interval_seconds: i32,
    pub expires_at: DateTime<Utc>,
}

/// A device authorization's row, as read under its lock
pub struct DeviceCode {
    pub id: Uuid,
    pub client_id: String,
    pub client_name: String,
    pub user_id: Option<Uuid>,
    pub connection_id: Option<Uuid>,
    pub name: Option<String>,
    pub grant: Option<serde_json::Value>,
    pub status: String,
    pub interval_seconds: i32,
    pub expired: bool,
    pub too_fast: bool,
    pub held_code: Option<Vec<u8>>,
    pub inbox_public: Option<Vec<u8>>,
    pub inbox_wrap: Option<Vec<u8>>,
    pub owner_wrap: Option<Vec<u8>>,
}

pub async fn set_held(
    db: impl PgExecutor<'_>,
    device_code_hash: &[u8],
    held_code: &[u8],
) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE oauth_device_codes SET held_code = $2 WHERE device_code_hash = $1",
        device_code_hash,
        held_code,
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn store_wraps(
    db: impl PgExecutor<'_>,
    id: Uuid,
    inbox_public: &[u8],
    inbox_wrap: &[u8],
    owner_wrap: Option<&[u8]>,
) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE oauth_device_codes
         SET held_code = NULL, inbox_public = $2, inbox_wrap = $3, owner_wrap = $4
         WHERE id = $1",
        id,
        inbox_public,
        inbox_wrap,
        owner_wrap,
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn insert(db: impl PgExecutor<'_>, new: NewDeviceCode<'_>) -> sqlx::Result<()> {
    sqlx::query!(
        r#"INSERT INTO oauth_device_codes
               (device_code_hash, user_code_hash, client_id, client_name, interval_seconds,
                expires_at)
           VALUES ($1, $2, $3, $4, $5, $6)"#,
        new.device_code_hash,
        new.user_code_hash,
        new.client_id,
        new.client_name,
        new.interval_seconds,
        new.expires_at,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Locks the device code's row until the transaction ends, so two polls can't both issue tokens
pub async fn lock_device_code(
    transaction: &mut PgConnection,
    device_code_hash: &[u8],
) -> sqlx::Result<Option<DeviceCode>> {
    sqlx::query_as!(
        DeviceCode,
        r#"SELECT id, client_id, client_name, user_id, connection_id, name, "grant",
               status, interval_seconds, expires_at <= now() AS "expired!",
               (last_polled_at IS NOT NULL
                   AND last_polled_at > now() - make_interval(secs => interval_seconds))
                   AS "too_fast!",
               held_code, inbox_public, inbox_wrap, owner_wrap
           FROM oauth_device_codes WHERE device_code_hash = $1 FOR UPDATE"#,
        device_code_hash
    )
    .fetch_optional(transaction)
    .await
}

/// Locks the user code's row until the transaction ends, so two answers can't both land
pub async fn lock_user_code(
    transaction: &mut PgConnection,
    user_code_hash: &[u8],
) -> sqlx::Result<Option<DeviceCode>> {
    sqlx::query_as!(
        DeviceCode,
        r#"SELECT id, client_id, client_name, user_id, connection_id, name, "grant",
               status, interval_seconds, expires_at <= now() AS "expired!",
               (last_polled_at IS NOT NULL
                   AND last_polled_at > now() - make_interval(secs => interval_seconds))
                   AS "too_fast!",
               held_code, inbox_public, inbox_wrap, owner_wrap
           FROM oauth_device_codes WHERE user_code_hash = $1 FOR UPDATE"#,
        user_code_hash
    )
    .fetch_optional(transaction)
    .await
}

/// The user code's row, without locking it. The check page only reads.
pub async fn find_user_code(
    db: impl PgExecutor<'_>,
    user_code_hash: &[u8],
) -> sqlx::Result<Option<DeviceCode>> {
    sqlx::query_as!(
        DeviceCode,
        r#"SELECT id, client_id, client_name, user_id, connection_id, name, "grant",
               status, interval_seconds, expires_at <= now() AS "expired!",
               (last_polled_at IS NOT NULL
                   AND last_polled_at > now() - make_interval(secs => interval_seconds))
                   AS "too_fast!",
               held_code, inbox_public, inbox_wrap, owner_wrap
           FROM oauth_device_codes WHERE user_code_hash = $1"#,
        user_code_hash
    )
    .fetch_optional(db)
    .await
}

/// Records a poll and, when `interval_seconds` grew, the longer wait a too-fast client owes
pub async fn note_poll(
    db: impl PgExecutor<'_>,
    id: Uuid,
    interval_seconds: i32,
) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE oauth_device_codes SET last_polled_at = now(), interval_seconds = $2 WHERE id = $1",
        id,
        interval_seconds,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The owner allowed it. The connection is created later, when the client next polls.
pub async fn approve(
    db: impl PgExecutor<'_>,
    id: Uuid,
    user_id: Uuid,
    target: Target<'_>,
) -> sqlx::Result<bool> {
    let (connection_id, name, grant) = match target {
        Target::Existing(id) => (Some(id), None, None),
        Target::New { name, grant } => (None, Some(name), Some(Json(grant))),
    };
    let updated = sqlx::query!(
        r#"UPDATE oauth_device_codes
           SET status = 'approved', user_id = $2, connection_id = $3, name = $4, "grant" = $5
           WHERE id = $1 AND status = 'pending'"#,
        id,
        user_id,
        connection_id,
        name,
        grant as _,
    )
    .execute(db)
    .await?;
    Ok(updated.rows_affected() == 1)
}

pub async fn deny(db: impl PgExecutor<'_>, id: Uuid, user_id: Uuid) -> sqlx::Result<bool> {
    let updated = sqlx::query!(
        "UPDATE oauth_device_codes SET status = 'denied', user_id = $2
         WHERE id = $1 AND status = 'pending'",
        id,
        user_id,
    )
    .execute(db)
    .await?;
    Ok(updated.rows_affected() == 1)
}

/// The poll issued tokens for `connection_id`. A later poll must not issue them again.
pub async fn mark_used(db: impl PgExecutor<'_>, id: Uuid, connection_id: Uuid) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE oauth_device_codes SET status = 'used', connection_id = $2 WHERE id = $1",
        id,
        connection_id,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Rows stay a day past their ten minutes, so a late poll still hears that the code ended
pub async fn delete_expired(db: impl PgExecutor<'_>) -> sqlx::Result<u64> {
    let deleted =
        sqlx::query!("DELETE FROM oauth_device_codes WHERE expires_at < now() - interval '1 day'")
            .execute(db)
            .await?;
    Ok(deleted.rows_affected())
}
