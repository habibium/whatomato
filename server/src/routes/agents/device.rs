//! The `/device` page's API: the owner types the code from `whatomato login`, then allows or
//! refuses it with the same choice the authorization-code consent page offers.

use axum::{Json, extract::State};
use axum_extra::extract::cookie::CookieJar;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::{Validate, ValidationErrors};

use super::{
    dto::{AgentConnection, check_name},
    handlers::{AT_CAP, Enabled, checked},
};
use crate::{
    agents::{Grant, key},
    auth::{
        reauth::{self, Reauth},
        session::Session,
    },
    db::{
        agent_connections::{self, MAX_PER_USER},
        agent_sign_ins::Target,
        oauth_device_codes,
    },
    error::{AppError, ErrorBody},
    extract::ValidatedJson,
    oauth::{self, client},
    scheduler::draft::add,
    state::AppState,
};

const UNKNOWN: &str =
    "That code is wrong or has expired. Check it against the one the app showed you.";

/// What to do with a device code
#[derive(Serialize, ToSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum DeviceCheck {
    /// The code is waiting: ask the owner
    Ask(DeviceAsk),
    /// Show `message` and let them try another code
    Unknown { message: String },
}

#[derive(Serialize, ToSchema)]
pub(super) struct DeviceAsk {
    /// What the app calls itself, which anyone can claim
    pub client_name: String,
    /// The host the app's identity is published on, such as `claude.ai`
    pub client_host: String,
    /// The app is reached only on this computer, where any program can claim to be it
    pub is_local_only: bool,
    /// The connections this app already signed in to, which it can sign in to again
    pub connections: Vec<AgentConnection>,
    /// Whether the account has room for another connection
    pub can_add: bool,
    /// The code, as `XXXX-XXXX`, so it can be checked against the one the app showed
    pub user_code: String,
}

#[derive(Deserialize, ToSchema)]
pub(super) struct DeviceCode {
    /// The code the app showed, with or without the hyphen
    pub user_code: String,
}

#[derive(Deserialize, ToSchema)]
pub(super) struct ApproveDevice {
    pub user_code: String,
    #[serde(flatten)]
    pub reauth: Reauth,
    /// Sign in again to this connection, keeping its permissions. Left out for a new connection.
    pub connection_id: Option<Uuid>,
    /// A new connection's name, 1 to 60 characters
    pub name: Option<String>,
    /// A new connection's permissions
    pub grant: Option<Grant>,
}

impl Validate for ApproveDevice {
    fn validate(&self) -> Result<(), ValidationErrors> {
        let mut errors = ValidationErrors::new();
        self.reauth.check(&mut errors);
        match (&self.connection_id, &self.name, &self.grant) {
            (Some(_), None, None) => {}
            (None, Some(name), Some(_)) => check_name(name, &mut errors),
            _ => add(
                &mut errors,
                "connection_id",
                "send either connection_id, or name and grant",
            ),
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(super) struct DeviceAnswered {
    /// What to tell the owner
    pub message: String,
}

/// Check a device code
///
/// Looks up the code the app showed. Nothing is stored. A code tried too often is refused.
#[utoipa::path(post, path = "/device/check", request_body = DeviceCode, responses(
    (status = OK, body = DeviceCheck),
    (status = UNAUTHORIZED, body = ErrorBody),
    (status = NOT_FOUND, description = "Agent access is off on this server", body = ErrorBody),
    (status = TOO_MANY_REQUESTS, body = ErrorBody),
    (status = INTERNAL_SERVER_ERROR, body = ErrorBody),
))]
pub async fn check_device_code(
    _: Enabled,
    State(state): State<AppState>,
    session: Session,
    Json(input): Json<DeviceCode>,
) -> Result<Json<DeviceCheck>, AppError> {
    let user_id = session.user.id;
    let Some(row) = waiting(&state, user_id, &input.user_code).await? else {
        return Ok(unknown());
    };
    let (all, mut usage) = tokio::try_join!(
        agent_connections::list(&state.pool, user_id),
        agent_connections::usage_all(&state.pool, user_id),
    )?;
    let can_add = i64::try_from(all.len()).is_ok_and(|count| count < MAX_PER_USER);
    let connections = all
        .into_iter()
        .filter(|connection| connection.client_id.as_deref() == Some(&row.client_id))
        .map(|connection| {
            let used = usage.remove(&connection.id).unwrap_or_default();
            AgentConnection::new(connection, used)
        })
        .collect();
    let is_local_only = oauth::client_for(&state, &row.client_id)
        .await
        .is_ok_and(|client| client.is_local_only());
    Ok(Json(DeviceCheck::Ask(DeviceAsk {
        client_name: row.client_name,
        client_host: client::host(&row.client_id),
        is_local_only,
        connections,
        can_add,
        user_code: oauth::device::display_user_code(
            &oauth::device::canonical_user_code(&input.user_code).unwrap_or_default(),
        ),
    })))
}

/// Allow a device code
///
/// Checks the code again, then the password or a passkey. The connection is made when the app
/// next polls, which it can do until the code expires; the owner is emailed about a new one then.
#[utoipa::path(post, path = "/device/approve", request_body = ApproveDevice, responses(
    (status = OK, body = DeviceAnswered),
    (status = BAD_REQUEST, description = "A field is missing or out of range, or the password or passkey is incorrect", body = ErrorBody),
    (status = UNAUTHORIZED, body = ErrorBody),
    (status = NOT_FOUND, description = "Agent access is off on this server, or the connection isn't one this app signed in to", body = ErrorBody),
    (status = CONFLICT, description = "The account already has 20 connections", body = ErrorBody),
    (status = UNPROCESSABLE_ENTITY, description = "The permissions have problems, under `details.grant`, or the code does, under `details.user_code`", body = ErrorBody),
    (status = TOO_MANY_REQUESTS, body = ErrorBody),
    (status = INTERNAL_SERVER_ERROR, body = ErrorBody),
))]
pub async fn approve_device_code(
    _: Enabled,
    State(state): State<AppState>,
    jar: CookieJar,
    session: Session,
    ValidatedJson(input): ValidatedJson<ApproveDevice>,
) -> Result<Json<DeviceAnswered>, AppError> {
    let user_id = session.user.id;
    let Some(row) = waiting(&state, user_id, &input.user_code).await? else {
        return Err(missed());
    };
    let grant = input
        .grant
        .map(|grant| checked(grant, state.agent_reading))
        .transpose()?;
    let name = input.name.as_deref().map(str::trim);
    let target = match (input.connection_id, name, &grant) {
        (Some(id), ..) => {
            agent_connections::find(&state.pool, id, user_id)
                .await?
                .filter(|found| found.client_id.as_deref() == Some(&row.client_id))
                .ok_or(AppError::NotFound)?;
            Target::Existing(id)
        }
        (None, Some(name), Some(grant)) => {
            let count = agent_connections::list(&state.pool, user_id).await?.len();
            if i64::try_from(count).is_ok_and(|count| count >= MAX_PER_USER) {
                return Err(AppError::Conflict(AT_CAP));
            }
            Target::New { name, grant }
        }
        _ => return Err(AppError::NotFound),
    };
    let proof = reauth::confirm(&state, &jar, user_id, input.reauth).await?;

    let mut transaction = state.pool.begin().await?;
    let Some(locked) = lock_waiting(&state, &mut transaction, user_id, &input.user_code).await?
    else {
        return Err(missed());
    };
    if let Some(held_code) = &locked.held_code {
        let canonical = oauth::device::canonical_user_code(&input.user_code).ok_or_else(missed)?;
        let user_hash = crate::agents::key::hash(&canonical);
        let plain = state.cipher.decrypt(held_code, &user_hash)?;
        let device_code = String::from_utf8(plain.to_vec()).map_err(|_| missed())?;
        let owner = match &proof {
            reauth::Proof::Password(key) => Some(key),
            reauth::Proof::Passkey => None,
        };
        let held = oauth::hold(user_id, owner, &device_code)?;
        oauth_device_codes::store_wraps(
            &mut *transaction,
            locked.id,
            &held.public_key,
            &held.inbox_wrap,
            held.owner_wrap.as_deref(),
        )
        .await?;
    }
    let saved = oauth_device_codes::approve(&mut *transaction, locked.id, user_id, target).await?;
    transaction.commit().await?;
    if !saved {
        return Err(missed());
    }
    Ok(Json(DeviceAnswered {
        message: format!(
            "{} can finish connecting. You can close this tab.",
            locked.client_name
        ),
    }))
}

/// Refuse a device code
///
/// The app hears that the owner said no, the next time it polls.
#[utoipa::path(post, path = "/device/deny", request_body = DeviceCode, responses(
    (status = OK, body = DeviceAnswered),
    (status = UNAUTHORIZED, body = ErrorBody),
    (status = NOT_FOUND, description = "Agent access is off on this server", body = ErrorBody),
    (status = UNPROCESSABLE_ENTITY, description = "The code is wrong or has expired, under `details.user_code`", body = ErrorBody),
    (status = TOO_MANY_REQUESTS, body = ErrorBody),
    (status = INTERNAL_SERVER_ERROR, body = ErrorBody),
))]
pub async fn deny_device_code(
    _: Enabled,
    State(state): State<AppState>,
    session: Session,
    Json(input): Json<DeviceCode>,
) -> Result<Json<DeviceAnswered>, AppError> {
    let user_id = session.user.id;
    let mut transaction = state.pool.begin().await?;
    let Some(locked) = lock_waiting(&state, &mut transaction, user_id, &input.user_code).await?
    else {
        return Err(missed());
    };
    let saved = oauth_device_codes::deny(&mut *transaction, locked.id, user_id).await?;
    transaction.commit().await?;
    if !saved {
        return Err(missed());
    }
    Ok(Json(DeviceAnswered {
        message: format!("You didn't allow {}.", locked.client_name),
    }))
}

/// The pending code, when `user_code` is one and it is still waiting. A miss counts as a guess.
async fn waiting(
    state: &AppState,
    user_id: Uuid,
    user_code: &str,
) -> Result<Option<oauth_device_codes::DeviceCode>, AppError> {
    let Some(hash) = code_hash(user_code) else {
        state.rate_limits.wrong_user_code(user_id)?;
        return Ok(None);
    };
    let found = oauth_device_codes::find_user_code(&state.pool, &hash).await?;
    if found.as_ref().is_some_and(oauth::device::is_waiting) {
        Ok(found)
    } else {
        state.rate_limits.wrong_user_code(user_id)?;
        Ok(None)
    }
}

async fn lock_waiting(
    state: &AppState,
    transaction: &mut sqlx::PgConnection,
    user_id: Uuid,
    user_code: &str,
) -> Result<Option<oauth_device_codes::DeviceCode>, AppError> {
    let Some(hash) = code_hash(user_code) else {
        state.rate_limits.wrong_user_code(user_id)?;
        return Ok(None);
    };
    let found = oauth_device_codes::lock_user_code(transaction, &hash).await?;
    if found.as_ref().is_some_and(oauth::device::is_waiting) {
        Ok(found)
    } else {
        state.rate_limits.wrong_user_code(user_id)?;
        Ok(None)
    }
}

fn code_hash(user_code: &str) -> Option<[u8; 32]> {
    oauth::device::canonical_user_code(user_code).map(|code| key::hash(&code))
}

fn unknown() -> Json<DeviceCheck> {
    Json(DeviceCheck::Unknown {
        message: UNKNOWN.to_owned(),
    })
}

fn missed() -> AppError {
    AppError::Unprocessable {
        field: "user_code",
        problems: vec![UNKNOWN.to_owned()],
    }
}
