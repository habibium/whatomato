//! The user's key for kept messages, wrapped under a key Argon2id derives from their password.
//!
//! One pair per user. The private key exists only in the request that presented the password.

use anyhow::Context as _;
use chacha20poly1305::{
    Key, XChaCha20Poly1305, XNonce,
    aead::{Aead as _, Generate, KeyInit, Payload},
};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::{
    auth::password::{self, ITERATIONS, MEMORY_KIB, PARALLELISM},
    db::{self, owner_keys::Stored},
    inbox_key::InboxKey,
};

const VERSION: u8 = 1;
const INFO: &[u8] = b"whatomato owner-key v1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;

/// The owner key, creating it the first time `password` is presented.
pub async fn ensure(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    password: &str,
) -> anyhow::Result<InboxKey> {
    if let Some(stored) = db::owner_keys::find(pool, user_id).await? {
        return open(user_id, password, &stored).await;
    }
    let key = InboxKey::generate();
    let mut salt = [0; SALT_LEN];
    getrandom::fill(&mut salt).context("system random number generator failed")?;
    let wrap = seal(
        &key,
        user_id,
        password,
        &salt,
        MEMORY_KIB,
        ITERATIONS,
        PARALLELISM,
    )
    .await?;
    let inserted = db::owner_keys::insert(
        pool,
        user_id,
        db::owner_keys::NewKey {
            public_key: key.public_key(),
            salt: &salt,
            memory_kib: i32::try_from(MEMORY_KIB).unwrap_or(i32::MAX),
            iterations: i32::try_from(ITERATIONS).unwrap_or(i32::MAX),
            parallelism: i32::try_from(PARALLELISM).unwrap_or(i32::MAX),
            wrap: &wrap,
        },
    )
    .await?;
    if inserted {
        return Ok(key);
    }
    let stored = db::owner_keys::find(pool, user_id)
        .await?
        .context("the owner key was not stored")?;
    open(user_id, password, &stored).await
}

/// Replaces the wrap with one under `new_password`. The seals stay.
pub async fn rewrap(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    old_password: &str,
    new_password: &str,
) -> anyhow::Result<()> {
    let Some(stored) = db::owner_keys::find(pool, user_id).await? else {
        ensure(pool, user_id, new_password).await?;
        return Ok(());
    };
    let key = open(user_id, old_password, &stored).await?;
    let mut salt = [0; SALT_LEN];
    getrandom::fill(&mut salt).context("system random number generator failed")?;
    let wrap = seal(
        &key,
        user_id,
        new_password,
        &salt,
        MEMORY_KIB,
        ITERATIONS,
        PARALLELISM,
    )
    .await?;
    db::owner_keys::update_wrap(
        pool,
        user_id,
        &salt,
        i32::try_from(MEMORY_KIB).unwrap_or(i32::MAX),
        i32::try_from(ITERATIONS).unwrap_or(i32::MAX),
        i32::try_from(PARALLELISM).unwrap_or(i32::MAX),
        &wrap,
    )
    .await?;
    Ok(())
}

/// Forgets the key and its seals, then makes a new key under `password`.
pub async fn replace(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    password: &str,
) -> anyhow::Result<InboxKey> {
    let mut transaction = pool.begin().await?;
    db::owner_keys::delete_with_seals(&mut transaction, user_id).await?;
    transaction.commit().await?;
    ensure(pool, user_id, password).await
}

async fn open(user_id: Uuid, password: &str, stored: &Stored) -> anyhow::Result<InboxKey> {
    let memory_kib = u32::try_from(stored.memory_kib).context("owner key parameters")?;
    let iterations = u32::try_from(stored.iterations).context("owner key parameters")?;
    let parallelism = u32::try_from(stored.parallelism).context("owner key parameters")?;
    let mut derived = password::derive_key(
        password.to_owned(),
        stored.salt.clone(),
        memory_kib,
        iterations,
        parallelism,
    )
    .await?;
    let key = open_wrap(user_id, &derived, &stored.public_key, &stored.wrap);
    derived.zeroize();
    key
}

async fn seal(
    key: &InboxKey,
    user_id: Uuid,
    password: &str,
    salt: &[u8],
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
) -> anyhow::Result<Vec<u8>> {
    let mut derived = password::derive_key(
        password.to_owned(),
        salt.to_vec(),
        memory_kib,
        iterations,
        parallelism,
    )
    .await?;
    let sealed = seal_wrap(key, user_id, &derived);
    derived.zeroize();
    sealed
}

fn seal_wrap(key: &InboxKey, user_id: Uuid, derived: &[u8; 32]) -> anyhow::Result<Vec<u8>> {
    let nonce = XNonce::try_generate().context("system random number generator failed")?;
    let aead = XChaCha20Poly1305::new(&Key::from(*derived));
    let ciphertext = aead
        .encrypt(
            &nonce,
            Payload {
                msg: key.private_bytes(),
                aad: &aad(user_id),
            },
        )
        .map_err(|_| anyhow::anyhow!("wrapping the owner key failed"))?;
    Ok([&[VERSION], nonce.as_slice(), &ciphertext].concat())
}

fn open_wrap(
    user_id: Uuid,
    derived: &[u8; 32],
    public: &[u8],
    wrapped: &[u8],
) -> anyhow::Result<InboxKey> {
    let (&version, rest) = wrapped.split_first().context("owner key wrap is empty")?;
    anyhow::ensure!(version == VERSION, "unknown owner key wrap version");
    let (nonce, ciphertext) = rest
        .split_at_checked(NONCE_LEN)
        .context("owner key wrap is truncated")?;
    let aead = XChaCha20Poly1305::new(&Key::from(*derived));
    let mut private = aead
        .decrypt(
            nonce.try_into()?,
            Payload {
                msg: ciphertext,
                aad: &aad(user_id),
            },
        )
        .map_err(|_| anyhow::anyhow!("owner key wrap failed authentication"))?;
    let key = InboxKey::from_private(&private, public);
    private.zeroize();
    key
}

fn aad(user_id: Uuid) -> Vec<u8> {
    let mut out = Vec::with_capacity(INFO.len() + 16);
    out.extend_from_slice(INFO);
    out.extend_from_slice(user_id.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_wrap_opens_for_its_password_only() {
        let user_id = Uuid::new_v4();
        let key = InboxKey::generate();
        let salt = [7; SALT_LEN];
        let wrap = seal(
            &key,
            user_id,
            "correct horse",
            &salt,
            MEMORY_KIB,
            ITERATIONS,
            PARALLELISM,
        )
        .await
        .unwrap();
        let stored = Stored {
            public_key: key.public_key().to_vec(),
            salt: salt.to_vec(),
            memory_kib: i32::try_from(MEMORY_KIB).unwrap(),
            iterations: i32::try_from(ITERATIONS).unwrap(),
            parallelism: i32::try_from(PARALLELISM).unwrap(),
            wrap,
        };
        let opened = open(user_id, "correct horse", &stored).await.unwrap();
        assert_eq!(opened.public_key(), key.public_key());
        assert!(open(user_id, "wrong horse", &stored).await.is_err());
        assert!(
            open(Uuid::new_v4(), "correct horse", &stored)
                .await
                .is_err()
        );
    }
}
