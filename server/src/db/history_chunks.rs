use sqlx::PgExecutor;
use uuid::Uuid;

/// How many chunks an account still has to import
pub async fn waiting(db: impl PgExecutor<'_>, account_id: Uuid) -> sqlx::Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT count(*) AS "waiting!" FROM history_chunks WHERE account_id = $1"#,
        account_id
    )
    .fetch_one(db)
    .await
}
