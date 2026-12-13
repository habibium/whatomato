//! A connection's key for the kept window.
//!
//! The private key is stored only wrapped by a secret the connection presents (its access key, or
//! an OAuth token). Sealing uses the public key alone, so capture can run when no request is in
//! flight. [`hpke`] 0.15 is DHKEM(X25519, HKDF-SHA256) + HKDF-SHA256 + ChaCha20-Poly1305.

use std::fmt;

use anyhow::{Context, anyhow};
use chacha20poly1305::{
    Key, XChaCha20Poly1305, XNonce,
    aead::{Aead as _, Generate, KeyInit, Payload},
};
use hpke::{
    Deserializable, Kem as KemTrait, OpModeR, OpModeS, Serializable, aead::ChaCha20Poly1305,
    kdf::HkdfSha256, kem::X25519HkdfSha256,
};
use ring::hkdf;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

type Kem = X25519HkdfSha256;
type Aead = ChaCha20Poly1305;
type Kdf = HkdfSha256;

const SEAL_VERSION: u8 = 1;
const WRAP_VERSION: u8 = 1;
const SEAL_INFO: &[u8] = b"whatomato inbox v1";
const WRAP_INFO: &[u8] = b"whatomato inbox-key v1";
const SALT_LEN: usize = 32;
const NONCE_LEN: usize = 24;

/// The connection's inbox key. The private half is wiped when this is dropped.
pub struct InboxKey {
    private: Zeroizing<Vec<u8>>,
    public: Vec<u8>,
}

impl fmt::Debug for InboxKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InboxKey")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}

impl InboxKey {
    /// A new key pair.
    ///
    /// # Panics
    /// The system random number generator failed. `hpke` panics in that case rather than
    /// returning an error.
    #[must_use]
    pub fn generate() -> Self {
        let (secret, public) = <Kem as KemTrait>::gen_keypair();
        Self::from_parts(&secret.to_bytes(), &public.to_bytes())
    }

    #[must_use]
    pub fn public_key(&self) -> &[u8] {
        &self.public
    }

    /// Wraps the private key under `secret` (the access key or token), bound to `connection_id`.
    ///
    /// # Errors
    /// The system random number generator failed, or the wrap could not be sealed.
    pub fn wrap(&self, connection_id: Uuid, secret: &str) -> anyhow::Result<Vec<u8>> {
        seal_private(&self.private, secret, &connection_aad(connection_id))
    }

    /// Wraps the private key under a code the client presents at the token exchange. The
    /// connection does not exist yet, so the wrap is bound to `user_id` instead.
    ///
    /// # Errors
    /// The system random number generator failed, or the wrap could not be sealed.
    pub fn wrap_for_code(&self, user_id: Uuid, secret: &str) -> anyhow::Result<Vec<u8>> {
        seal_private(&self.private, secret, &code_aad(user_id))
    }

    /// The key a wrap was made for, checked against the stored public key.
    ///
    /// # Errors
    /// `wrapped` is malformed, `secret` is wrong, or the public key doesn't match.
    pub fn open(
        connection_id: Uuid,
        secret: &str,
        public: &[u8],
        wrapped: &[u8],
    ) -> anyhow::Result<Self> {
        Self::open_bound(secret, public, wrapped, &connection_aad(connection_id))
    }

    /// Opens a wrap made by [`Self::wrap_for_code`].
    ///
    /// # Errors
    /// `wrapped` is malformed, `secret` is wrong, or the public key doesn't match.
    pub fn open_for_code(
        user_id: Uuid,
        secret: &str,
        public: &[u8],
        wrapped: &[u8],
    ) -> anyhow::Result<Self> {
        Self::open_bound(secret, public, wrapped, &code_aad(user_id))
    }

    fn open_bound(
        secret: &str,
        public: &[u8],
        wrapped: &[u8],
        associated: &[u8],
    ) -> anyhow::Result<Self> {
        let (&version, rest) = wrapped.split_first().context("inbox key wrap is empty")?;
        anyhow::ensure!(version == WRAP_VERSION, "unknown inbox key wrap version");
        let (salt, rest) = rest
            .split_at_checked(SALT_LEN)
            .context("inbox key wrap is truncated")?;
        let (nonce, ciphertext) = rest
            .split_at_checked(NONCE_LEN)
            .context("inbox key wrap is truncated")?;
        let mut material = wrapping_key(secret.as_bytes(), salt)?;
        let aead = XChaCha20Poly1305::new(&Key::from(material));
        material.zeroize();
        let mut private = aead
            .decrypt(
                nonce.try_into()?,
                Payload {
                    msg: ciphertext,
                    aad: associated,
                },
            )
            .map_err(|_| anyhow!("inbox key wrap failed authentication"))?;
        let opened = Self::from_parts(&private, public);
        private.zeroize();
        let derived = <Kem as KemTrait>::sk_to_pk(
            &<Kem as KemTrait>::PrivateKey::from_bytes(&opened.private)
                .map_err(|_| anyhow!("inbox private key is malformed"))?,
        )
        .to_bytes();
        anyhow::ensure!(
            derived.as_slice() == opened.public.as_slice(),
            "inbox public key doesn't match the wrapped private key"
        );
        Ok(opened)
    }

    /// Opens a seal made for this key.
    ///
    /// # Errors
    /// The seal is malformed, was made for another key or another row, or was altered.
    pub fn open_seal(
        &self,
        bound: SealRef<'_>,
        sealed: &[u8],
    ) -> anyhow::Result<Zeroizing<Vec<u8>>> {
        let (&version, rest) = sealed.split_first().context("inbox seal is empty")?;
        anyhow::ensure!(version == SEAL_VERSION, "unknown inbox seal version");
        let enc_len = <Kem as KemTrait>::EncappedKey::size();
        let (enc, ciphertext) = rest
            .split_at_checked(enc_len)
            .context("inbox seal is truncated")?;
        let secret = <Kem as KemTrait>::PrivateKey::from_bytes(&self.private)
            .map_err(|_| anyhow!("inbox private key is malformed"))?;
        let encapped = <Kem as KemTrait>::EncappedKey::from_bytes(enc)
            .map_err(|_| anyhow!("inbox seal is malformed"))?;
        let plain = hpke::single_shot_open::<Aead, Kdf, Kem>(
            &OpModeR::Base,
            &secret,
            &encapped,
            SEAL_INFO,
            ciphertext,
            &bound.bytes(),
        )
        .map_err(|_| anyhow!("inbox seal failed authentication"))?;
        Ok(Zeroizing::new(plain))
    }

    pub(crate) fn private_bytes(&self) -> &[u8] {
        &self.private
    }

    /// A key from its private half. The public half is derived and must equal `public` when given.
    pub(crate) fn from_private(private: &[u8], public: &[u8]) -> anyhow::Result<Self> {
        let secret = <Kem as KemTrait>::PrivateKey::from_bytes(private)
            .map_err(|_| anyhow!("inbox private key is malformed"))?;
        let derived = <Kem as KemTrait>::sk_to_pk(&secret).to_bytes();
        anyhow::ensure!(
            derived.as_slice() == public,
            "inbox public key doesn't match the wrapped private key"
        );
        Ok(Self::from_parts(private, public))
    }

    fn from_parts(private: &[u8], public: &[u8]) -> Self {
        Self {
            private: Zeroizing::new(private.to_vec()),
            public: public.to_vec(),
        }
    }
}

/// What a seal is bound to, so it cannot be moved onto another message or connection.
#[derive(Clone, Copy)]
pub struct SealRef<'a> {
    pub account_id: Uuid,
    pub chat_type: &'a str,
    pub chat_id: &'a str,
    pub message_id: &'a str,
    pub connection_id: Uuid,
    pub kind: &'a str,
    pub seq: i32,
}

impl SealRef<'_> {
    fn bytes(self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(self.account_id.as_bytes());
        out.extend_from_slice(self.connection_id.as_bytes());
        out.extend_from_slice(&self.seq.to_be_bytes());
        push_str(&mut out, self.chat_type);
        push_str(&mut out, self.chat_id);
        push_str(&mut out, self.message_id);
        push_str(&mut out, self.kind);
        out
    }
}

fn push_str(out: &mut Vec<u8>, value: &str) {
    let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

/// Seals `plaintext` to `public_key`. Capture calls this with no private key in hand.
///
/// # Errors
/// `public_key` is not an X25519 public key, or sealing failed.
///
/// # Panics
/// The system random number generator failed.
pub fn seal(public_key: &[u8], bound: SealRef<'_>, plaintext: &[u8]) -> anyhow::Result<Vec<u8>> {
    let public = <Kem as KemTrait>::PublicKey::from_bytes(public_key)
        .map_err(|_| anyhow!("inbox public key is malformed"))?;
    let (encapped, ciphertext) = hpke::single_shot_seal::<Aead, Kdf, Kem>(
        &OpModeS::Base,
        &public,
        SEAL_INFO,
        plaintext,
        &bound.bytes(),
    )
    .map_err(|_| anyhow!("sealing to an inbox key failed"))?;
    let enc = encapped.to_bytes();
    Ok([&[SEAL_VERSION], enc.as_slice(), ciphertext.as_slice()].concat())
}

fn seal_private(private: &[u8], secret: &str, associated: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut salt = [0; SALT_LEN];
    getrandom::fill(&mut salt).context("system random number generator failed")?;
    let mut material = wrapping_key(secret.as_bytes(), &salt)?;
    let nonce = XNonce::try_generate().context("system random number generator failed")?;
    let aead = XChaCha20Poly1305::new(&Key::from(material));
    material.zeroize();
    let ciphertext = aead
        .encrypt(
            &nonce,
            Payload {
                msg: private,
                aad: associated,
            },
        )
        .map_err(|_| anyhow!("wrapping the inbox key failed"))?;
    Ok([
        &[WRAP_VERSION],
        salt.as_slice(),
        nonce.as_slice(),
        &ciphertext,
    ]
    .concat())
}

fn connection_aad(connection_id: Uuid) -> Vec<u8> {
    let mut aad = Vec::with_capacity(1 + 16);
    aad.push(WRAP_VERSION);
    aad.extend_from_slice(connection_id.as_bytes());
    aad
}

/// Distinct from [`connection_aad`], so a code wrap cannot be opened as a connection wrap.
fn code_aad(user_id: Uuid) -> Vec<u8> {
    let mut aad = Vec::with_capacity(2 + 16);
    aad.extend_from_slice(&[WRAP_VERSION, 2]);
    aad.extend_from_slice(user_id.as_bytes());
    aad
}

fn wrapping_key(secret: &[u8], salt: &[u8]) -> anyhow::Result<[u8; 32]> {
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, salt);
    let prk = salt.extract(secret);
    let okm = prk
        .expand(&[WRAP_INFO], hkdf::HKDF_SHA256)
        .map_err(|_| anyhow!("deriving the inbox wrap key failed"))?;
    let mut key = [0; 32];
    okm.fill(&mut key)
        .map_err(|_| anyhow!("deriving the inbox wrap key failed"))?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::{InboxKey, SealRef, seal};

    fn bound(connection: uuid::Uuid) -> SealRef<'static> {
        SealRef {
            account_id: uuid::Uuid::nil(),
            chat_type: "contact",
            chat_id: "8801700000001",
            message_id: "A1",
            connection_id: connection,
            kind: "body",
            seq: 0,
        }
    }

    #[test]
    fn a_seal_opens_only_for_its_key_and_its_row() {
        let connection = uuid::Uuid::new_v4();
        let key = InboxKey::generate();
        let other = InboxKey::generate();
        let sealed = seal(key.public_key(), bound(connection), b"hello").unwrap();

        assert_eq!(
            key.open_seal(bound(connection), &sealed)
                .unwrap()
                .as_slice(),
            b"hello"
        );
        assert!(!sealed.windows(5).any(|window| window == b"hello"));
        assert!(other.open_seal(bound(connection), &sealed).is_err());

        let mut moved = bound(connection);
        moved.message_id = "A2";
        assert!(key.open_seal(moved, &sealed).is_err());

        let mut tampered = sealed;
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(key.open_seal(bound(connection), &tampered).is_err());
    }

    #[test]
    fn a_wrap_opens_only_for_its_secret_and_its_connection() {
        let connection = uuid::Uuid::new_v4();
        let key = InboxKey::generate();
        let wrapped = key.wrap(connection, "whatomato_ak_secret").unwrap();
        let opened = InboxKey::open(
            connection,
            "whatomato_ak_secret",
            key.public_key(),
            &wrapped,
        )
        .unwrap();

        assert_eq!(opened.public_key(), key.public_key());
        let sealed = seal(key.public_key(), bound(connection), b"hello").unwrap();
        assert_eq!(
            opened
                .open_seal(bound(connection), &sealed)
                .unwrap()
                .as_slice(),
            b"hello"
        );
        assert!(
            InboxKey::open(connection, "whatomato_ak_other", key.public_key(), &wrapped).is_err()
        );
        assert!(
            InboxKey::open(
                uuid::Uuid::new_v4(),
                "whatomato_ak_secret",
                key.public_key(),
                &wrapped,
            )
            .is_err()
        );
    }
}
