//! Signing in: the OAuth 2.1 authorization server an MCP client uses in place of an access key.
//! The consent page is the web app's, at `/agents/sign-in`; its API is under `routes::agents`.

pub mod authorize;
pub mod client;
pub(crate) mod device;
mod metadata;
pub(crate) mod token;

pub(crate) use token::hold;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::{
    Router,
    routing::{any, get, post},
};
use chrono::TimeDelta;
use url::Url;

use self::client::{Client, ClientError};
use crate::{routes, state::AppState};

/// The one scope. What a connection may do is its grant, chosen on the consent page.
pub const SCOPE: &str = "whatomato";
pub const CODE_TTL: TimeDelta = TimeDelta::seconds(60);
pub const ACCESS_TTL: TimeDelta = TimeDelta::hours(1);
/// Counted from the last refresh, so only a connection left unused this long has to sign in again
pub const REFRESH_TTL: TimeDelta = TimeDelta::days(90);
/// How long a refresh token just exchanged still works, for a client that refreshes twice at once
/// or never got the first answer
const REFRESH_GRACE: TimeDelta = TimeDelta::seconds(60);
/// How long an exchanged refresh token is kept, to catch it being shown again
const REPLACED_KEPT_DAYS: i32 = 7;
/// RFC 8628. The token endpoint's `grant_type` for a device code.
pub const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// Long enough to find a browser and read the consent page, short enough to bound a stolen code
pub const DEVICE_TTL: TimeDelta = TimeDelta::minutes(10);
/// Seconds between polls until the server tells the client to slow down
pub const DEVICE_INTERVAL: i32 = 5;
/// A client that ignores `slow_down` is not asked to wait longer than this
pub(crate) const DEVICE_INTERVAL_MAX: i32 = 60;

pub const PROTECTED_RESOURCE_PATH: &str = "/.well-known/oauth-protected-resource";
const AUTHORIZATION_SERVER_PATH: &str = "/.well-known/oauth-authorization-server";

/// This server's name as an authorization server: `APP_URL` without a trailing slash
#[must_use]
pub fn issuer(app_url: &Url) -> String {
    app_url.as_str().trim_end_matches('/').to_owned()
}

/// What tokens are for: the MCP endpoint
#[must_use]
pub fn resource(app_url: &Url) -> String {
    format!("{}/mcp", issuer(app_url))
}

/// Whether `asked`, a request's `resource`, names the MCP endpoint
fn is_our_resource(app_url: &Url, asked: &str) -> bool {
    asked.trim_end_matches('/') == resource(app_url)
}

/// The app `client_id` names. The first-party CLI is this server's own document and is not fetched.
///
/// # Errors
/// See [`ClientError`].
pub(crate) async fn client_for(
    state: &AppState,
    client_id: &str,
) -> Result<Arc<Client>, ClientError> {
    let issuer = issuer(&state.app_url);
    if client_id == client::cli_client(&issuer).id {
        return Ok(Arc::new(client::cli_client(&issuer)));
    }
    state.oauth_clients.get(client_id).await
}

/// Adds the discovery documents, the token endpoint and the revocation endpoint.
///
/// Discovery paths this server doesn't publish answer 404 as JSON: the web app's HTML answering
/// 200 reads to a client as broken JSON.
pub fn routes(router: Router<AppState>) -> Router<AppState> {
    let mut router = router
        .route(PROTECTED_RESOURCE_PATH, get(metadata::protected_resource))
        .route(
            &format!("{PROTECTED_RESOURCE_PATH}/mcp"),
            get(metadata::protected_resource),
        )
        .route(
            AUTHORIZATION_SERVER_PATH,
            get(metadata::authorization_server),
        )
        .route("/oauth/authorize", get(authorize::to_consent_page))
        .route("/oauth/device_authorization", post(device::start))
        .route("/oauth/cli.json", get(device::cli_document))
        .route("/oauth/token", post(token::token))
        .route("/oauth/revoke", post(token::revoke));
    for path in [
        PROTECTED_RESOURCE_PATH,
        AUTHORIZATION_SERVER_PATH,
        "/.well-known/openid-configuration",
    ] {
        router = router.route(&format!("{path}/{{*suffix}}"), any(routes::not_found));
    }
    router.route("/.well-known/openid-configuration", any(routes::not_found))
}
