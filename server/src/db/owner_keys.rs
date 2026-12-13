use sqlx::PgExecutor;
use uuid::Uuid;

pub struct Stored {
    pub public_key: Vec<u8>,
    pub salt: Vec<u8>,
    pub memory_kib: i32,
    pub iterations: i32,
    pub parallelism: i32,
    pub wrap: Vec<u8>,
}

pub async fn find(db: impl PgExecutor<'_>, user_id: Uuid) -> sqlx::Result<Option<Stored>> {
    sqlx::query_as!(
        Stored,
        "SELECT public_key, salt, memory_kib, iterations, parallelism, wrap
         FROM owner_inbox_keys WHERE user_id = $1",
        user_id,
    )
    .fetch_optional(db)
    .await
}

pub struct NewKey<'a> {
    pub public_key: &'a [u8],
    pub salt: &'a [u8],
    pub memory_kib: i32,
    pub iterations: i32,
    pub parallelism: i32,
    pub wrap: &'a [u8],
}

/// `true` when this call inserted the row.
pub async fn insert(db: impl PgExecutor<'_>, user_id: Uuid, key: NewKey<'_>) -> sqlx::Result<bool> {
    let inserted = sqlx::query!(
        "INSERT INTO owner_inbox_keys
             (user_id, public_key, salt, memory_kib, iterations, parallelism, wrap)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT DO NOTHING",
        user_id,
        key.public_key,
        key.salt,
        key.memory_kib,
        key.iterations,
        key.parallelism,
        key.wrap,
    )
    .execute(db)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

pub async fn update_wrap(
    db: impl PgExecutor<'_>,
    user_id: Uuid,
    salt: &[u8],
    memory_kib: i32,
    iterations: i32,
    parallelism: i32,
    wrap: &[u8],
) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE owner_inbox_keys
         SET salt = $2, memory_kib = $3, iterations = $4, parallelism = $5, wrap = $6
         WHERE user_id = $1",
        user_id,
        salt,
        memory_kib,
        iterations,
        parallelism,
        wrap,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Drops the key and every seal it opened. Connection seals are left alone.
pub async fn delete_with_seals(db: &mut sqlx::PgConnection, user_id: Uuid) -> sqlx::Result<()> {
    sqlx::query!("DELETE FROM owner_seals WHERE user_id = $1", user_id)
        .execute(&mut *db)
        .await?;
    sqlx::query!("DELETE FROM owner_inbox_keys WHERE user_id = $1", user_id)
        .execute(&mut *db)
        .await?;
    Ok(())
}

pub struct AccountKey {
    pub account_id: Uuid,
    pub user_id: Uuid,
    pub public_key: Vec<u8>,
}

/// Public keys capture seals to, one per linked account of a user who has a key.
pub async fn public_keys_by_account(db: impl PgExecutor<'_>) -> sqlx::Result<Vec<AccountKey>> {
    sqlx::query_as!(
        AccountKey,
        "SELECT a.id AS account_id, k.user_id, k.public_key
         FROM owner_inbox_keys k
         JOIN whatsapp_accounts a ON a.user_id = k.user_id",
    )
    .fetch_all(db)
    .await
}
