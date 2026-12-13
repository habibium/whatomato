//! The device authorization grant (RFC 8628): a client that can't catch a redirect asks for a
//! code, the owner allows it at `/device`, and the client polls the token endpoint.

use std::net::IpAddr;

use axum::{
    Json,
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

use super::{
    DEVICE_INTERVAL, DEVICE_INTERVAL_MAX, DEVICE_TTL, SCOPE,
    client::cli_client,
    is_our_resource, issuer,
    token::{self, Agreed, Refused, TokenRequest},
};
use crate::{
    agents::{alerts, key::Issued},
    db::oauth_device_codes::{self, DeviceCode},
    email::templates::AgentAlert,
    error::AppError,
    state::AppState,
};

/// Eight characters from an alphabet with no vowels and no `0`, `1`, `I`, `L` or `O`, shown as
/// `XXXX-XXXX`. 27^8 is about 38 bits, and a wrong guess is rate-limited.
const ALPHABET: &str = "BCDFGHJKMNPQRSTVWXZ23456789";
const USER_CODE_LEN: usize = 8;
const UNKNOWN_DEVICE_CODE: &str = "The device code is wrong or has expired";

#[derive(Deserialize)]
struct StartRequest {
    client_id: Option<String>,
    scope: Option<String>,
    resource: Option<String>,
}

/// `POST /oauth/device_authorization`
pub(super) async fn start(State(state): State<AppState>, request: Request) -> Response {
    if !state.agent_access {
        return AppError::NotFound.into_response();
    }
    let ip = token::client_ip(&request);
    if let Err(limited) = state.rate_limits.device_authorization(ip) {
        return limited.into_response();
    }
    let form = match token::read::<StartRequest>(&state, request).await {
        Ok(form) => form,
        Err(refused) => return refused.into_response(),
    };
    let Some(client_id) = form.client_id.as_deref().filter(|id| !id.is_empty()) else {
        return Refused::Request("client_id is required").into_response();
    };
    if form
        .scope
        .as_deref()
        .is_some_and(|scope| scope.split_whitespace().ne([SCOPE]))
    {
        return Refused::InvalidScope.into_response();
    }
    if form
        .resource
        .as_deref()
        .is_some_and(|asked| !is_our_resource(&state.app_url, asked))
    {
        return Refused::Target.into_response();
    }
    // Only the first-party CLI: any other client could pose as one to phish a code
    let client = cli_client(&issuer(&state.app_url));
    if client_id != client.id {
        return Refused::InvalidClient("Only the Whatomato CLI can sign in with a device code")
            .into_response();
    }

    let expires_at = Utc::now() + DEVICE_TTL;
    let stored = async {
        for _ in 0..5 {
            let (device_code, device_hash) = Issued::DeviceCode.generate()?;
            let user_code = user_code()?;
            let user_hash = crate::agents::key::hash(&user_code);
            match oauth_device_codes::insert(
                &state.pool,
                oauth_device_codes::NewDeviceCode {
                    device_code_hash: &device_hash,
                    user_code_hash: &user_hash,
                    client_id: &client.id,
                    client_name: &client.name,
                    interval_seconds: DEVICE_INTERVAL,
                    expires_at,
                },
            )
            .await
            {
                Ok(()) => {
                    let held = state
                        .cipher
                        .encrypt(device_code.as_bytes(), &user_hash)
                        .map_err(Refused::from)?;
                    oauth_device_codes::set_held(&state.pool, &device_hash, &held)
                        .await
                        .map_err(Refused::from)?;
                    return Ok((device_code, display_user_code(&user_code)));
                }
                Err(error)
                    if error
                        .as_database_error()
                        .is_some_and(sqlx::error::DatabaseError::is_unique_violation) => {}
                Err(error) => return Err(Refused::from(error)),
            }
        }
        Err(Refused::Internal(
            anyhow::anyhow!("user codes kept colliding").into(),
        ))
    }
    .await;
    let (device_code, user_code) = match stored {
        Ok(codes) => codes,
        Err(refused) => return refused.into_response(),
    };

    let issuer = issuer(&state.app_url);
    let verification_uri = format!("{issuer}/device");
    (
        token::no_store(),
        Json(json!({
            "device_code": device_code,
            "user_code": user_code,
            "verification_uri": verification_uri,
            "verification_uri_complete": format!("{verification_uri}?code={user_code}"),
            "expires_in": DEVICE_TTL.num_seconds(),
            "interval": DEVICE_INTERVAL,
        })),
    )
        .into_response()
}

/// `GET /oauth/cli.json`: the CLI's client metadata document, served by the server it signs in to
pub(super) async fn cli_document(State(state): State<AppState>) -> Response {
    if !state.agent_access {
        return AppError::NotFound.into_response();
    }
    let client = cli_client(&issuer(&state.app_url));
    super::metadata::public(json!({
        "client_id": client.id,
        "client_name": client.name,
        "redirect_uris": client.redirect_uris(),
        "grant_types": [super::DEVICE_GRANT, "refresh_token"],
        "response_types": [],
        "token_endpoint_auth_method": "none",
    }))
}

/// The device-code grant at `POST /oauth/token`
pub(super) async fn poll(state: &AppState, form: &TokenRequest, ip: IpAddr) -> Response {
    if form
        .resource
        .as_deref()
        .is_some_and(|asked| !is_our_resource(&state.app_url, asked))
    {
        return Refused::Target.into_response();
    }
    let Some(client_id) = form.client_id.as_deref().filter(|id| !id.is_empty()) else {
        return Refused::Request("client_id is required").into_response();
    };
    let Some(device_code) = form
        .device_code
        .as_deref()
        .filter(|code| Issued::DeviceCode.is(code))
    else {
        return token::failed(state, ip, Refused::Grant(UNKNOWN_DEVICE_CODE));
    };
    let hash = crate::agents::key::hash(device_code);
    if let Err(limited) = state.rate_limits.agent_key_lookup(ip, &hash) {
        return limited.into_response();
    }

    let polled = poll_locked(state, &hash, client_id, device_code).await;
    match polled {
        Ok(Poll::Pending) => Refused::AuthorizationPending.into_response(),
        Ok(Poll::SlowDown) => Refused::SlowDown.into_response(),
        Ok(Poll::Tokens(tokens, created, user_id)) => {
            if let Some(name) = created {
                alerts::send(state, user_id, AgentAlert::Created { name: &name }).await;
            }
            (
                token::no_store(),
                Json(json!({
                    "access_token": tokens.access,
                    "token_type": "Bearer",
                    "expires_in": super::ACCESS_TTL.num_seconds(),
                    "refresh_token": tokens.refresh,
                    "scope": SCOPE,
                })),
            )
                .into_response()
        }
        Err(refused @ Refused::Grant(_)) => token::failed(state, ip, refused),
        Err(refused) => refused.into_response(),
    }
}

enum Poll {
    Pending,
    SlowDown,
    Tokens(token::Tokens, Option<String>, uuid::Uuid),
}

async fn poll_locked(
    state: &AppState,
    hash: &[u8; 32],
    client_id: &str,
    device_code: &str,
) -> Result<Poll, Refused> {
    let mut transaction = state.pool.begin().await?;
    let Some(row) = oauth_device_codes::lock_device_code(&mut transaction, hash).await? else {
        return Err(Refused::Grant(UNKNOWN_DEVICE_CODE));
    };
    if row.client_id != client_id {
        return Err(Refused::Grant(
            "client_id must be the one the device code was issued to",
        ));
    }
    if row.status == oauth_device_codes::DENIED {
        return Err(Refused::AccessDenied);
    }
    if row.status == oauth_device_codes::USED || row.expired {
        return Err(Refused::ExpiredToken);
    }
    if row.too_fast {
        let interval = (row.interval_seconds + 5).min(DEVICE_INTERVAL_MAX);
        oauth_device_codes::note_poll(&mut *transaction, row.id, interval).await?;
        transaction.commit().await?;
        return Ok(Poll::SlowDown);
    }
    oauth_device_codes::note_poll(&mut *transaction, row.id, row.interval_seconds).await?;
    if row.status == oauth_device_codes::PENDING {
        transaction.commit().await?;
        return Ok(Poll::Pending);
    }
    if row.status != oauth_device_codes::APPROVED {
        return Err(Refused::ExpiredToken);
    }
    let user_id = row.user_id.ok_or(Refused::ExpiredToken)?;
    let agreed = Agreed {
        user_id,
        client_id: row.client_id.clone(),
        client_name: row.client_name.clone(),
        connection_id: row.connection_id,
        name: row.name.clone(),
        grant: row.grant.clone(),
    };
    let inbox = match (row.inbox_public.as_deref(), row.inbox_wrap.as_deref()) {
        (Some(public), Some(wrap)) => token::open_held(user_id, device_code, public, wrap)
            .map_err(|_| Refused::ExpiredToken)?,
        _ => token::new_inbox_key(),
    };
    let owner = match row.owner_wrap.as_deref() {
        Some(wrap) => {
            let stored = crate::db::owner_keys::find(&mut *transaction, user_id)
                .await?
                .ok_or(Refused::ExpiredToken)?;
            Some(
                token::open_held(user_id, device_code, &stored.public_key, wrap)
                    .map_err(|_| Refused::ExpiredToken)?,
            )
        }
        None => None,
    };
    let (connection_id, created) = token::connect(&mut transaction, &agreed).await?;
    let tokens = token::issue(&mut transaction, connection_id, &inbox, true).await?;
    oauth_device_codes::mark_used(&mut *transaction, row.id, connection_id).await?;
    let grant = crate::db::agent_connections::find(&mut *transaction, connection_id, user_id)
        .await?
        .and_then(|connection| crate::agents::Grant::parse(&connection.grant).ok());
    transaction.commit().await?;
    if let (Some(owner), Some(grant)) = (owner, grant)
        && let Err(error) = crate::inbox_copy::copy_grant(
            &state.pool,
            &owner,
            user_id,
            connection_id,
            inbox.public_key(),
            &grant,
        )
        .await
    {
        tracing::warn!(%connection_id, "couldn't copy kept messages: {error:#}");
    }
    Ok(Poll::Tokens(tokens, created, user_id))
}

/// The user code as stored: upper case, no hyphen. `None` when it isn't one of ours.
#[must_use]
pub fn canonical_user_code(input: &str) -> Option<String> {
    if input.chars().count() > 32 {
        return None;
    }
    let mut code = String::with_capacity(USER_CODE_LEN);
    for char in input.chars() {
        if char.is_whitespace() || char == '-' {
            continue;
        }
        let upper = char.to_ascii_uppercase();
        if !ALPHABET.contains(upper) {
            return None;
        }
        code.push(upper);
        if code.len() > USER_CODE_LEN {
            return None;
        }
    }
    (code.len() == USER_CODE_LEN).then_some(code)
}

#[must_use]
pub fn display_user_code(canonical: &str) -> String {
    let (left, right) = canonical.split_at(canonical.len().min(4));
    format!("{left}-{right}")
}

/// Whether a pending, unexpired user code is still waiting for the owner
#[must_use]
pub fn is_waiting(row: &DeviceCode) -> bool {
    row.status == oauth_device_codes::PENDING && !row.expired
}

fn user_code() -> Result<String, Refused> {
    let alphabet = ALPHABET.as_bytes();
    let span = alphabet.len();
    // Rejection sampling: 256 is not a multiple of the alphabet, so bytes past the last whole run
    // are dropped instead of biasing the first letters.
    let limit = (256 / span) * span;
    let mut code = String::with_capacity(USER_CODE_LEN);
    let mut bytes = [0_u8; 16];
    while code.len() < USER_CODE_LEN {
        getrandom::fill(&mut bytes)
            .map_err(|error| Refused::Internal(anyhow::Error::from(error).into()))?;
        for byte in bytes {
            if usize::from(byte) < limit {
                let index = usize::from(byte) % span;
                code.push(char::from(alphabet[index]));
                if code.len() == USER_CODE_LEN {
                    break;
                }
            }
        }
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_code_is_short_and_unambiguous() {
        for code in ["WDJB-MJHT", "wdjb mjht", "wdjbmjht"] {
            let canonical = canonical_user_code(code).unwrap();
            assert_eq!(canonical, "WDJBMJHT");
            assert_eq!(display_user_code(&canonical), "WDJB-MJHT");
            assert!(
                canonical
                    .bytes()
                    .all(|byte| ALPHABET.contains(byte as char))
            );
        }
        for bad in [
            "WDJB-MJH0",
            "WDJB-MJHI",
            "WDJB-MJHL",
            "WDJB-MJHO",
            "WDJB",
            "WDJB-MJHTX",
            "",
        ] {
            assert_eq!(canonical_user_code(bad), None, "{bad}");
        }
    }
}
