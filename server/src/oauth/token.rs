//! The token endpoint: a code becomes tokens, and a refresh token becomes the next pair

use std::net::{IpAddr, Ipv6Addr};

use axum::{
    Form, Json,
    extract::{Request, State, rejection::FormRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use subtle::ConstantTimeEq;
use tower_governor::key_extractor::KeyExtractor;
use uuid::Uuid;

use super::{
    ACCESS_TTL, REFRESH_GRACE, REFRESH_TTL, REPLACED_KEPT_DAYS, SCOPE, device, is_our_resource,
};
use crate::{
    agents::{
        Grant, alerts,
        key::{self, Issued},
    },
    db::{
        agent_connections::{self, Credential, NewConnection},
        agent_sign_ins, agent_tokens,
        agent_tokens::NewTokens,
        inbox_keys,
    },
    email::templates::AgentAlert,
    error::AppError,
    inbox_key::InboxKey,
    rate_limit::ClientIp,
    state::AppState,
};

#[derive(Deserialize)]
pub(super) struct TokenRequest {
    pub(super) grant_type: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    pub(super) client_id: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    pub(super) resource: Option<String>,
    pub(super) device_code: Option<String>,
}

#[derive(Deserialize)]
pub struct RevokeRequest {
    token: Option<String>,
}

/// An error as RFC 6749 section 5.2 shapes it, including the device-grant errors of RFC 8628
pub(super) enum Refused {
    /// The code or refresh token doesn't work: wrong, used, expired, or not this client's
    Grant(&'static str),
    Request(&'static str),
    UnsupportedGrantType,
    Target,
    AuthorizationPending,
    SlowDown,
    AccessDenied,
    ExpiredToken,
    InvalidClient(&'static str),
    InvalidScope,
    Internal(AppError),
}

impl<E: Into<AppError>> From<E> for Refused {
    fn from(error: E) -> Self {
        Self::Internal(error.into())
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let (error, description) = match self {
            Self::Grant(description) => ("invalid_grant", description),
            Self::Request(description) => ("invalid_request", description),
            Self::UnsupportedGrantType => (
                "unsupported_grant_type",
                "grant_type must be authorization_code, refresh_token or the device-code grant",
            ),
            Self::Target => ("invalid_target", "resource must be this server's /mcp URL"),
            Self::AuthorizationPending => {
                ("authorization_pending", "The owner hasn't allowed this yet")
            }
            Self::SlowDown => ("slow_down", "Poll no more often than interval says"),
            Self::AccessDenied => ("access_denied", "The owner didn't allow the connection"),
            Self::ExpiredToken => ("expired_token", "The device code has expired"),
            Self::InvalidClient(description) => ("invalid_client", description),
            Self::InvalidScope => ("invalid_scope", "scope must be whatomato"),
            Self::Internal(error) => return error.into_response(),
        };
        (
            StatusCode::BAD_REQUEST,
            no_store(),
            Json(json!({ "error": error, "error_description": description })),
        )
            .into_response()
    }
}

pub(super) const fn no_store() -> [(header::HeaderName, &'static str); 2] {
    [
        (header::CACHE_CONTROL, "no-store"),
        (header::PRAGMA, "no-cache"),
    ]
}

/// `POST /oauth/token`. Clients are public: none holds a secret, and PKCE ties a code to the
/// client that asked for it.
pub async fn token(State(state): State<AppState>, request: Request) -> Response {
    if !state.agent_access {
        return AppError::NotFound.into_response();
    }
    let ip = client_ip(&request);
    let form = match read::<TokenRequest>(&state, request).await {
        Ok(form) => form,
        Err(refused) => return refused.into_response(),
    };
    if form.grant_type.as_deref() == Some(super::DEVICE_GRANT) {
        return device::poll(&state, &form, ip).await;
    }
    let presented = match form.grant_type.as_deref() {
        Some("authorization_code") => form.code.as_deref().filter(|code| Issued::Code.is(code)),
        Some("refresh_token") => form
            .refresh_token
            .as_deref()
            .filter(|token| Issued::RefreshToken.is(token)),
        _ => return Refused::UnsupportedGrantType.into_response(),
    };
    // Counted per address like a wrong access key, so guesses cost the database nothing for long
    let Some(hash) = presented.map(key::hash) else {
        return failed(
            &state,
            ip,
            Refused::Grant("The code or token isn't one of ours"),
        );
    };
    if let Err(limited) = state.rate_limits.agent_key_lookup(ip, &hash) {
        return limited.into_response();
    }
    if form
        .resource
        .as_deref()
        .is_some_and(|asked| !is_our_resource(&state.app_url, asked))
    {
        return Refused::Target.into_response();
    }

    let issued = if form.grant_type.as_deref() == Some("authorization_code") {
        exchange(&state, &hash, &form).await
    } else {
        refresh(&state, &hash, &form).await
    };
    match issued {
        Ok(tokens) => {
            state.rate_limits.agent_key_worked(hash);
            (
                no_store(),
                Json(json!({
                    "access_token": tokens.access,
                    "token_type": "Bearer",
                    "expires_in": ACCESS_TTL.num_seconds(),
                    "refresh_token": tokens.refresh,
                    "scope": SCOPE,
                })),
            )
                .into_response()
        }
        Err(refused @ Refused::Grant(_)) => failed(&state, ip, refused),
        Err(refused) => refused.into_response(),
    }
}

/// `POST /oauth/revoke` (RFC 7009): signs out the connection the token belongs to. Answers 200
/// whether or not the token was known.
pub async fn revoke(State(state): State<AppState>, request: Request) -> Response {
    if !state.agent_access {
        return AppError::NotFound.into_response();
    }
    let ip = client_ip(&request);
    let form = match read::<RevokeRequest>(&state, request).await {
        Ok(form) => form,
        Err(refused) => return refused.into_response(),
    };
    let token = form
        .token
        .as_deref()
        .filter(|token| Issued::AccessToken.is(token) || Issued::RefreshToken.is(token));
    let Some(hash) = token.map(key::hash) else {
        return (no_store(), Json(json!({}))).into_response();
    };
    if let Err(limited) = state.rate_limits.agent_key_lookup(ip, &hash) {
        return limited.into_response();
    }
    let signed_out = async {
        let Some(connection_id) = agent_tokens::connection_of(&state.pool, &hash).await? else {
            return Ok(false);
        };
        let mut transaction = state.pool.begin().await?;
        agent_tokens::delete_all(&mut transaction, connection_id).await?;
        transaction.commit().await?;
        sqlx::Result::Ok(true)
    }
    .await;
    match signed_out {
        Ok(true) => (no_store(), Json(json!({}))).into_response(),
        Ok(false) => match state.rate_limits.agent_key_failure(ip) {
            Ok(()) => (no_store(), Json(json!({}))).into_response(),
            Err(limited) => limited.into_response(),
        },
        Err(error) => AppError::Db(error).into_response(),
    }
}

pub(super) fn client_ip(request: &Request) -> IpAddr {
    ClientIp
        .extract(request)
        .unwrap_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED))
}

pub(super) async fn read<T: serde::de::DeserializeOwned>(
    state: &AppState,
    request: Request,
) -> Result<T, Refused> {
    use axum::extract::FromRequest;

    match Form::<T>::from_request(request, state).await {
        Ok(Form(form)) => Ok(form),
        Err(FormRejection::InvalidFormContentType(_)) => Err(Refused::Request(
            "The body must be application/x-www-form-urlencoded",
        )),
        Err(_) => Err(Refused::Request("The form couldn't be read")),
    }
}

/// Counts a code or token that didn't work against the address it came from
pub(super) fn failed(state: &AppState, ip: IpAddr, refused: Refused) -> Response {
    match state.rate_limits.agent_key_failure(ip) {
        Ok(()) => refused.into_response(),
        Err(limited) => limited.into_response(),
    }
}

pub(super) struct Tokens {
    pub(super) access: String,
    pub(super) refresh: String,
}

/// What the owner agreed to, whether by a code in the browser or a device code
pub(super) struct Agreed {
    pub(super) user_id: Uuid,
    pub(super) client_id: String,
    pub(super) client_name: String,
    pub(super) connection_id: Option<Uuid>,
    pub(super) name: Option<String>,
    pub(super) grant: Option<serde_json::Value>,
}

/// Issues a pair for `connection_id` inside the caller's transaction, wrapping `inbox` to both
/// secrets. The same transaction replaces the public key when `store_public` is set, which is a
/// new key pair after a lost chain.
pub(super) async fn issue(
    transaction: &mut PgConnection,
    connection_id: Uuid,
    inbox: &InboxKey,
    store_public: bool,
) -> Result<Tokens, Refused> {
    if store_public {
        inbox_keys::forget(&mut *transaction, connection_id).await?;
        inbox_keys::insert(&mut *transaction, connection_id, inbox.public_key(), None).await?;
    }
    let (access, access_hash) = Issued::AccessToken.generate()?;
    let (refresh, refresh_hash) = Issued::RefreshToken.generate()?;
    let access_wrap = inbox.wrap(connection_id, &access).map_err(Refused::from)?;
    let refresh_wrap = inbox.wrap(connection_id, &refresh).map_err(Refused::from)?;
    let now = Utc::now();
    agent_tokens::insert(
        transaction,
        NewTokens {
            connection_id,
            access_hash: &access_hash,
            refresh_hash: &refresh_hash,
            access_expires_at: now + ACCESS_TTL,
            refresh_expires_at: now + REFRESH_TTL,
            access_wrap: &access_wrap,
            refresh_wrap: &refresh_wrap,
        },
    )
    .await?;
    Ok(Tokens { access, refresh })
}

/// A new inbox key. The caller has already dropped the previous one, or there never was one.
pub(super) fn new_inbox_key() -> InboxKey {
    InboxKey::generate()
}

pub struct HeldKey {
    pub public_key: Vec<u8>,
    pub inbox_wrap: Vec<u8>,
    pub owner_wrap: Option<Vec<u8>>,
}

/// The connection key, and the owner key when `owner` is set, each wrapped under `code`.
pub fn hold(user_id: Uuid, owner: Option<&InboxKey>, code: &str) -> anyhow::Result<HeldKey> {
    let inbox = InboxKey::generate();
    Ok(HeldKey {
        public_key: inbox.public_key().to_vec(),
        inbox_wrap: inbox.wrap_for_code(user_id, code)?,
        owner_wrap: owner
            .map(|key| key.wrap_for_code(user_id, code))
            .transpose()?,
    })
}

pub fn open_held(
    user_id: Uuid,
    code: &str,
    public_key: &[u8],
    wrap: &[u8],
) -> anyhow::Result<InboxKey> {
    InboxKey::open_for_code(user_id, code, public_key, wrap)
}

const WRONG_CODE: &str = "The code is wrong, was used already or has expired";

async fn exchange(
    state: &AppState,
    hash: &[u8; 32],
    form: &TokenRequest,
) -> Result<Tokens, Refused> {
    let mut transaction = state.pool.begin().await?;
    let Some(sign_in) = agent_sign_ins::find_locked(&mut transaction, hash).await? else {
        return Err(Refused::Grant(WRONG_CODE));
    };
    if sign_in.used {
        // Shown twice, so it was seen by someone else: what it led to stops working (OAuth 2.1,
        // section 4.1.3)
        if let Some(connection_id) = sign_in.connection_id {
            agent_tokens::delete_all(&mut transaction, connection_id).await?;
            transaction.commit().await?;
            tracing::warn!(%connection_id, "an authorization code was used twice; signed out");
        }
        return Err(Refused::Grant(WRONG_CODE));
    }
    if sign_in.expired {
        return Err(Refused::Grant(WRONG_CODE));
    }
    if form.client_id.as_deref() != Some(&sign_in.client_id)
        || form.redirect_uri.as_deref() != Some(&sign_in.redirect_uri)
    {
        return Err(Refused::Grant(
            "client_id and redirect_uri must be the ones the code was asked for with",
        ));
    }
    if !form
        .code_verifier
        .as_deref()
        .is_some_and(|verifier| verifies(verifier, &sign_in.code_challenge))
    {
        return Err(Refused::Grant(
            "code_verifier doesn't match the code_challenge",
        ));
    }

    let agreed = Agreed {
        user_id: sign_in.user_id,
        client_id: sign_in.client_id.clone(),
        client_name: sign_in.client_name.clone(),
        connection_id: sign_in.connection_id,
        name: sign_in.name.clone(),
        grant: sign_in.grant.clone(),
    };
    let code = form.code.as_deref().unwrap_or("");
    let inbox = match (
        sign_in.inbox_public.as_deref(),
        sign_in.inbox_wrap.as_deref(),
    ) {
        (Some(public), Some(wrap)) => open_held(sign_in.user_id, code, public, wrap)
            .map_err(|_| Refused::Grant(WRONG_CODE))?,
        _ => new_inbox_key(),
    };
    let owner = match sign_in.owner_wrap.as_deref() {
        Some(wrap) => {
            let stored = crate::db::owner_keys::find(&mut *transaction, sign_in.user_id)
                .await?
                .ok_or(Refused::Grant(WRONG_CODE))?;
            Some(
                open_held(sign_in.user_id, code, &stored.public_key, wrap)
                    .map_err(|_| Refused::Grant(WRONG_CODE))?,
            )
        }
        None => None,
    };
    let (connection_id, created) = connect(&mut transaction, &agreed).await?;
    let tokens = issue(&mut transaction, connection_id, &inbox, true).await?;
    agent_sign_ins::mark_used(&mut *transaction, sign_in.id, connection_id).await?;
    let grant = agent_connections::find(&mut *transaction, connection_id, sign_in.user_id)
        .await?
        .and_then(|connection| Grant::parse(&connection.grant).ok());
    transaction.commit().await?;
    if let (Some(owner), Some(grant)) = (owner, grant)
        && let Err(error) = crate::inbox_copy::copy_grant(
            &state.pool,
            &owner,
            sign_in.user_id,
            connection_id,
            inbox.public_key(),
            &grant,
        )
        .await
    {
        tracing::warn!(%connection_id, "couldn't copy kept messages: {error:#}");
    }
    if let Some(name) = created {
        alerts::send(state, sign_in.user_id, AgentAlert::Created { name: &name }).await;
    }
    Ok(tokens)
}

/// The connection the owner agreed to: the one they named, signed out of what it held, or a new
/// one, whose name is handed back
pub(super) async fn connect(
    transaction: &mut PgConnection,
    agreed: &Agreed,
) -> Result<(Uuid, Option<String>), Refused> {
    const GONE: Refused = Refused::Grant("The connection this sign-in was for no longer exists");
    if let (Some(name), Some(grant)) = (&agreed.name, &agreed.grant) {
        let grant = Grant::parse(grant).map_err(|_| GONE)?;
        let connection = agent_connections::create_in(
            transaction,
            NewConnection {
                user_id: agreed.user_id,
                name,
                credential: Credential::SignIn {
                    client_id: &agreed.client_id,
                    client_name: &agreed.client_name,
                },
                grant: &grant,
                expires_at: None,
            },
        )
        .await?
        .ok_or(Refused::Grant(
            "The account already has the most connections it can have",
        ))?;
        return Ok((connection.id, Some(connection.name)));
    }
    let id = agreed.connection_id.ok_or(GONE)?;
    let same_client = agent_connections::find(&mut *transaction, id, agreed.user_id)
        .await?
        .is_some_and(|connection| connection.client_id.as_deref() == Some(&agreed.client_id));
    if !same_client {
        return Err(GONE);
    }
    agent_tokens::delete_all(&mut *transaction, id).await?;
    Ok((id, None))
}

/// PKCE with S256 (RFC 7636): the challenge is the SHA-256 of the verifier
fn verifies(verifier: &str, challenge: &str) -> bool {
    let well_formed = (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~'));
    let expected = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
    well_formed && bool::from(expected.as_bytes().ct_eq(challenge.as_bytes()))
}

async fn refresh(
    state: &AppState,
    hash: &[u8; 32],
    form: &TokenRequest,
) -> Result<Tokens, Refused> {
    const WRONG: Refused = Refused::Grant("The refresh token is wrong or has expired");
    let mut transaction = state.pool.begin().await?;
    let Some(found) = agent_tokens::find_refresh_locked(&mut transaction, hash).await? else {
        return Err(WRONG);
    };
    if found.expired {
        return Err(WRONG);
    }
    if form.client_id.as_deref() != found.client_id.as_deref() {
        return Err(Refused::Grant(
            "client_id must be the one the refresh token was issued to",
        ));
    }
    match found.replaced_at {
        None => agent_tokens::replace(&mut *transaction, found.id, REPLACED_KEPT_DAYS).await?,
        Some(at) if Utc::now() - at <= REFRESH_GRACE => {}
        Some(_) => {
            // A token already exchanged, shown again later: one of the two holders stole it, and
            // there's no telling which, so both are signed out
            agent_tokens::delete_all(&mut transaction, found.connection_id).await?;
            transaction.commit().await?;
            tracing::warn!(
                connection_id = %found.connection_id,
                "a refresh token was used twice; signed out"
            );
            return Err(WRONG);
        }
    }
    let refresh_secret = form
        .refresh_token
        .as_deref()
        .filter(|token| !token.is_empty())
        .ok_or(WRONG)?;
    let (inbox, store_public) = match found.wrap.clone() {
        Some(wrap) => {
            let stored = inbox_keys::find(&mut *transaction, found.connection_id)
                .await?
                .ok_or(WRONG)?;
            let inbox = InboxKey::open(
                found.connection_id,
                refresh_secret,
                &stored.public_key,
                &wrap,
            )
            .map_err(|_| WRONG)?;
            (inbox, false)
        }
        None => (new_inbox_key(), true),
    };
    let tokens = issue(&mut transaction, found.connection_id, &inbox, store_public).await?;
    transaction.commit().await?;
    Ok(tokens)
}
