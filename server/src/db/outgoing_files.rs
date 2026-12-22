//! Files an agent sends, sealed in parts and held only until they go out

use std::io;

use anyhow::ensure;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::{StreamExt as _, stream};
use sqlx::{PgConnection, PgExecutor, PgPool};
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::{
    crypto::Cipher,
    whatsapp::media::{
        FileData, FileKind, PART_SIZE, open_file, open_part, part_count, part_len, seal_part,
    },
};

pub struct Stored {
    pub kind: FileKind,
    pub mime_type: String,
    pub file_name: Option<String>,
    pub size: i64,
    /// Whether a send took it, so all of it is here
    pub attached: bool,
    /// All of it, sealed whole, as files were held before they were kept in parts
    data: Option<Vec<u8>>,
    parts: i64,
}

pub struct NewFile<'a> {
    pub id: Uuid,
    pub user_id: Uuid,
    pub connection_id: Option<Uuid>,
    pub kind: FileKind,
    pub mime_type: &'a str,
    pub file_name: Option<&'a str>,
    pub size: i64,
    /// The hash of the token in its upload link, and when that link stops working
    pub link: Option<(&'a [u8], DateTime<Utc>)>,
    pub attached: bool,
}

/// How much of a file has arrived, and in which round. Each request to add to it starts a new
/// round, which ends any request still adding in the last: one cut off may still have bytes on
/// their way when its sender goes on.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub round: i32,
    pub received: i64,
}

/// A file its link can still add to, or has just completed
pub struct Upload {
    pub id: Uuid,
    pub size: i64,
    pub place: Place,
}

/// A complete upload no send has taken yet
pub struct Ready {
    pub mime_type: String,
    pub file_name: Option<String>,
    pub size: i64,
}

pub async fn save(db: impl PgExecutor<'_>, file: NewFile<'_>) -> sqlx::Result<()> {
    let (link_hash, expires_at) = file.link.unzip();
    sqlx::query!(
        "INSERT INTO outgoing_files
             (id, user_id, connection_id, kind, mime_type, file_name, size, link_hash, expires_at,
              attached_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, CASE WHEN $10 THEN now() END)",
        file.id,
        file.user_id,
        file.connection_id,
        file.kind.as_str(),
        file.mime_type,
        file.file_name,
        file.size,
        link_hash,
        expires_at,
        file.attached,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Keeps all of a new file at once, in the caller's transaction
pub async fn save_whole(
    db: &mut PgConnection,
    cipher: &Cipher,
    id: Uuid,
    data: &[u8],
) -> anyhow::Result<()> {
    let mut place = Place {
        round: 0,
        received: 0,
    };
    for part in data.chunks(PART_SIZE) {
        let sealed = seal_part(cipher, id, part_at(place), part)?;
        place = add_part(&mut *db, id, place, part.len(), &sealed)
            .await?
            .ok_or_else(|| anyhow::anyhow!("a file being held changed under it"))?;
    }
    Ok(())
}

pub async fn find(
    db: impl PgExecutor<'_>,
    id: Uuid,
    user_id: Uuid,
) -> sqlx::Result<Option<Stored>> {
    sqlx::query_as!(
        Stored,
        r#"SELECT kind AS "kind: FileKind", mime_type, file_name, size, data,
               attached_at IS NOT NULL AS "attached!",
               (SELECT count(*) FROM outgoing_file_parts p WHERE p.file_id = f.id) AS "parts!"
           FROM outgoing_files f WHERE id = $1 AND user_id = $2"#,
        id,
        user_id,
    )
    .fetch_optional(db)
    .await
}

/// The file's bytes, read and opened a part at a time as they're asked for. `None` once they're
/// gone.
///
/// # Errors
/// It doesn't open, or a part of it is missing.
pub fn bytes(
    pool: &PgPool,
    cipher: &Cipher,
    id: Uuid,
    stored: Stored,
) -> anyhow::Result<Option<FileData>> {
    if let Some(sealed) = stored.data {
        return Ok(Some(FileData::Whole(open_file(cipher, id, &sealed)?)));
    }
    if stored.parts == 0 {
        return Ok(None);
    }
    let size = stored.size;
    let count = part_count(size);
    ensure!(
        stored.parts == i64::from(count),
        "a held file is missing a part"
    );
    let (pool, cipher) = (pool.clone(), cipher.clone());
    let parts = stream::iter(0..count)
        .then(move |part| read_part(pool.clone(), cipher.clone(), id, size, part))
        .boxed();
    Ok(Some(FileData::Parts {
        size: size.unsigned_abs(),
        parts,
    }))
}

async fn read_part(
    pool: PgPool,
    cipher: Cipher,
    id: Uuid,
    size: i64,
    part: i32,
) -> io::Result<Bytes> {
    let sealed = sqlx::query_scalar!(
        "SELECT data FROM outgoing_file_parts WHERE file_id = $1 AND part = $2",
        id,
        part,
    )
    .fetch_optional(&pool)
    .await
    .map_err(io::Error::other)?
    .ok_or_else(|| io::Error::other("a held file is missing a part"))?;
    let opened = spawn_blocking(move || open_part(&cipher, id, part, &sealed))
        .await?
        .map_err(io::Error::other)?;
    if opened.len() != part_len(size, part) {
        return Err(io::Error::other(
            "a part of a held file has the wrong length",
        ));
    }
    Ok(opened.into())
}

pub async fn find_upload(
    db: impl PgExecutor<'_>,
    link_hash: &[u8],
) -> sqlx::Result<Option<Upload>> {
    let found = sqlx::query!(
        "SELECT id, size, received, round FROM outgoing_files
         WHERE link_hash = $1 AND attached_at IS NULL AND expires_at > now()",
        link_hash,
    )
    .fetch_optional(db)
    .await?;
    Ok(found.map(|row| Upload {
        id: row.id,
        size: row.size,
        place: Place {
            round: row.round,
            received: row.received,
        },
    }))
}

/// Drops what has arrived so the whole file can come again. `None` once it's complete, taken by a
/// send, or past its time.
pub async fn restart(db: impl PgExecutor<'_>, id: Uuid) -> sqlx::Result<Option<Place>> {
    let round = sqlx::query_scalar!(
        r#"WITH restarted AS (
               UPDATE outgoing_files SET received = 0, round = round + 1
               WHERE id = $1 AND attached_at IS NULL AND received < size AND expires_at > now()
               RETURNING id, round
           ), dropped AS (
               DELETE FROM outgoing_file_parts p USING restarted WHERE p.file_id = restarted.id
           )
           SELECT round AS "round!" FROM restarted"#,
        id,
    )
    .fetch_optional(db)
    .await?;
    Ok(round.map(|round| Place { round, received: 0 }))
}

/// Starts the round of a request that goes on from `place`. `None` when the upload has moved from
/// there, or its time is up.
pub async fn go_on(db: impl PgExecutor<'_>, id: Uuid, place: Place) -> sqlx::Result<Option<Place>> {
    let round = sqlx::query_scalar!(
        "UPDATE outgoing_files SET round = round + 1
         WHERE id = $1 AND round = $2 AND received = $3
           AND attached_at IS NULL AND expires_at > now()
         RETURNING round",
        id,
        place.round,
        place.received,
    )
    .fetch_optional(db)
    .await?;
    Ok(round.map(|round| Place { round, ..place }))
}

/// Keeps the part that comes next, in a statement of its own, so a long upload never holds a
/// connection. `None`, keeping nothing, when another request has moved the upload on.
pub async fn add_part(
    db: impl PgExecutor<'_>,
    id: Uuid,
    place: Place,
    length: usize,
    sealed: &[u8],
) -> sqlx::Result<Option<Place>> {
    let length = i64::try_from(length).unwrap_or(i64::MAX);
    let added = sqlx::query!(
        "WITH moved AS (
             UPDATE outgoing_files SET received = received + $4
             WHERE id = $1 AND round = $2 AND received = $3
               AND (expires_at IS NULL OR expires_at > now())
             RETURNING id
         )
         INSERT INTO outgoing_file_parts (file_id, part, data) SELECT id, $5, $6 FROM moved",
        id,
        place.round,
        place.received,
        length,
        part_at(place),
        sealed,
    )
    .execute(db)
    .await?;
    Ok((added.rows_affected() == 1).then(|| Place {
        received: place.received + length,
        ..place
    }))
}

/// The part that starts where `place` ends
#[must_use]
pub fn part_at(place: Place) -> i32 {
    let size = i64::try_from(PART_SIZE).unwrap_or(i64::MAX);
    i32::try_from(place.received / size).unwrap_or(i32::MAX)
}

/// Gives a file fetched from an address its size, now that all of it is here
pub async fn finish(db: impl PgExecutor<'_>, id: Uuid) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE outgoing_files SET size = received WHERE id = $1",
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn find_ready(
    db: impl PgExecutor<'_>,
    id: Uuid,
    connection_id: Uuid,
) -> sqlx::Result<Option<Ready>> {
    sqlx::query_as!(
        Ready,
        "SELECT mime_type, file_name, size FROM outgoing_files
         WHERE id = $1 AND connection_id = $2 AND attached_at IS NULL
           AND size > 0 AND received = size",
        id,
        connection_id,
    )
    .fetch_optional(db)
    .await
}

/// Gives a [`Ready`] upload to a send, under what the send says it is. False when another send
/// took it first.
pub async fn attach(
    db: impl PgExecutor<'_>,
    id: Uuid,
    connection_id: Uuid,
    kind: FileKind,
    mime_type: &str,
    file_name: Option<&str>,
) -> sqlx::Result<bool> {
    let attached = sqlx::query!(
        "UPDATE outgoing_files SET attached_at = now(), kind = $3, mime_type = $4, file_name = $5
         WHERE id = $1 AND connection_id = $2 AND attached_at IS NULL
           AND size > 0 AND received = size",
        id,
        connection_id,
        kind.as_str(),
        mime_type,
        file_name,
    )
    .execute(db)
    .await?;
    Ok(attached.rows_affected() == 1)
}

/// The bytes one owner's files take, and will once uploads under way are done
pub async fn held_bytes(db: impl PgExecutor<'_>, user_id: Uuid) -> sqlx::Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT COALESCE(sum(GREATEST(size, received)), 0)::bigint AS "bytes!"
           FROM outgoing_files f
           WHERE user_id = $1 AND (
               data IS NOT NULL
               OR (attached_at IS NULL AND expires_at > now())
               OR EXISTS (SELECT 1 FROM outgoing_file_parts p WHERE p.file_id = f.id)
           )"#,
        user_id,
    )
    .fetch_one(db)
    .await
}

pub async fn unfinished(db: impl PgExecutor<'_>, connection_id: Uuid) -> sqlx::Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM outgoing_files
           WHERE connection_id = $1 AND attached_at IS NULL AND received < size
             AND expires_at > now()"#,
        connection_id,
    )
    .fetch_one(db)
    .await
}

/// Deletes a file no send took
pub async fn discard(db: impl PgExecutor<'_>, id: Uuid) -> sqlx::Result<()> {
    sqlx::query!(
        "DELETE FROM outgoing_files WHERE id = $1 AND attached_at IS NULL",
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Drops a file's data once the send it was for is over; what it was stays for the history
pub async fn release(pool: &PgPool, id: Uuid) -> sqlx::Result<()> {
    sqlx::query!("DELETE FROM outgoing_file_parts WHERE file_id = $1", id)
        .execute(pool)
        .await?;
    sqlx::query!(
        "UPDATE outgoing_files SET data = NULL WHERE id = $1 AND data IS NOT NULL",
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Drops the data of files nothing waits for. A request for approval lasts 24 hours, so a file
/// attached more than a day ago with no send still queued is never going out. A file no send took
/// goes a day after it was made, row and all, or once its link is over if it never all arrived.
pub async fn release_stale(pool: &PgPool) -> sqlx::Result<u64> {
    let discarded = sqlx::query!(
        "DELETE FROM outgoing_files
         WHERE attached_at IS NULL AND (
             created_at < now() - interval '1 day' OR (expires_at < now() AND received < size)
         )"
    )
    .execute(pool)
    .await?;
    let stale = sqlx::query_scalar!(
        "SELECT id FROM outgoing_files f
         WHERE attached_at < now() - interval '25 hours'
           AND (data IS NOT NULL
                OR EXISTS (SELECT 1 FROM outgoing_file_parts p WHERE p.file_id = f.id))
           AND NOT EXISTS (
               SELECT 1 FROM deliveries d
               WHERE d.file_id = f.id AND d.status IN ('pending', 'sending')
           )"
    )
    .fetch_all(pool)
    .await?;
    for id in &stale {
        release(pool, *id).await?;
    }
    Ok(discarded.rows_affected() + stale.len() as u64)
}
