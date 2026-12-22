use std::{sync::OnceLock, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{failure::Failure, store::Credential};

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const PROTOCOL: &str = "2025-11-25";

pub struct ToolReply {
    pub is_error: bool,
    pub text: String,
    pub structured: Option<Value>,
    pub pieces: Vec<Piece>,
}

pub enum Piece {
    Text(String),
    Bytes {
        mime: Option<String>,
        bytes: Vec<u8>,
    },
}

#[derive(Debug, Deserialize)]
pub struct ServerMetadata {
    pub issuer: String,
    pub token_endpoint: String,
    pub revocation_endpoint: String,
    pub device_authorization_endpoint: String,
}

#[derive(Debug, Deserialize)]
pub struct DeviceAuthorization {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

#[derive(Debug, Deserialize)]
struct OAuthError {
    error: String,
    error_description: Option<String>,
}

pub enum Poll {
    Pending { interval: u64 },
    SlowDown { interval: u64 },
    Denied,
    Expired,
    Tokens(Credential),
}

pub fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        // reqwest's rustls-no-provider feature panics until a provider is installed.
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("HTTP client")
    })
}

pub fn origin(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

pub async fn metadata(server: &str) -> Result<ServerMetadata, Failure> {
    let url = format!("{server}/.well-known/oauth-authorization-server");
    let response = http()
        .get(&url)
        .send()
        .await
        .map_err(|error| Failure::Message(format!("Couldn't reach {server}: {error}")))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(Failure::Message(
            "Agent access is off on this server, or it isn't a Whatomato server.".into(),
        ));
    }
    let body = response.bytes().await.map_err(Failure::message)?;
    serde_json::from_slice(&body).map_err(|_| {
        Failure::Message("This server didn't say how to sign in. Check the address.".into())
    })
}

pub async fn start_device(
    endpoint: &str,
    client_id: &str,
    resource: &str,
) -> Result<DeviceAuthorization, Failure> {
    let response = http()
        .post(endpoint)
        .form(&[
            ("client_id", client_id),
            ("scope", "whatomato"),
            ("resource", resource),
        ])
        .send()
        .await
        .map_err(Failure::message)?;
    let status = response.status();
    let body = response.bytes().await.map_err(Failure::message)?;
    if !status.is_success() {
        return Err(Failure::Message(oauth_message(
            &body,
            "Couldn't start sign-in.",
        )));
    }
    serde_json::from_slice(&body).map_err(Failure::message)
}

pub async fn poll_device(
    endpoint: &str,
    client_id: &str,
    device_code: &str,
    drafted: &Credential,
    interval: u64,
) -> Result<Poll, Failure> {
    let response = http()
        .post(endpoint)
        .form(&[
            ("grant_type", DEVICE_GRANT),
            ("client_id", client_id),
            ("device_code", device_code),
            ("resource", drafted.resource.as_str()),
        ])
        .send()
        .await
        .map_err(Failure::message)?;
    let status = response.status();
    let body = response.bytes().await.map_err(Failure::message)?;
    if status.is_success() {
        let tokens: TokenResponse = serde_json::from_slice(&body).map_err(Failure::message)?;
        return Ok(Poll::Tokens(credential_from(drafted, tokens)));
    }
    let error = serde_json::from_slice::<OAuthError>(&body).map_err(Failure::message)?;
    let next = interval.saturating_add(5).min(60);
    Ok(match error.error.as_str() {
        "authorization_pending" => Poll::Pending { interval },
        "slow_down" => Poll::SlowDown { interval: next },
        "access_denied" => Poll::Denied,
        "expired_token" => Poll::Expired,
        _ => {
            return Err(Failure::Message(
                error
                    .error_description
                    .unwrap_or_else(|| "Sign-in failed.".into()),
            ));
        }
    })
}

pub async fn refresh(credential: &Credential) -> Result<Credential, Failure> {
    let response = http()
        .post(&credential.token_endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", credential.refresh_token.as_str()),
            ("client_id", credential.client_id.as_str()),
            ("resource", credential.resource.as_str()),
        ])
        .send()
        .await
        .map_err(Failure::message)?;
    let status = response.status();
    let body = response.bytes().await.map_err(Failure::message)?;
    if !status.is_success() {
        let message = oauth_message(&body, "Sign in again.");
        return Err(Failure::SignedOut(message));
    }
    let tokens: TokenResponse = serde_json::from_slice(&body).map_err(Failure::message)?;
    Ok(credential_from(credential, tokens))
}

pub async fn revoke(endpoint: &str, token: &str) -> Result<(), Failure> {
    let response = http()
        .post(endpoint)
        .form(&[("token", token)])
        .send()
        .await
        .map_err(Failure::message)?;
    if response.status().is_success() {
        Ok(())
    } else {
        let body = response.bytes().await.map_err(Failure::message)?;
        Err(Failure::Message(oauth_message(
            &body,
            "Couldn't revoke the sign-in.",
        )))
    }
}

pub async fn call_tool(
    server: &str,
    token: &str,
    name: &str,
    arguments: &Value,
) -> Result<Result<ToolReply, Unauthorized>, Failure> {
    let response = http()
        .post(format!("{server}/mcp"))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", PROTOCOL)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }))
        .send()
        .await
        .map_err(Failure::message)?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Ok(Err(Unauthorized));
    }
    let status = response.status();
    let body = response.bytes().await.map_err(Failure::message)?;
    if !status.is_success() {
        return Err(Failure::Message(format!(
            "The server answered {status}: {}",
            oauth_message(&body, "the command failed")
        )));
    }
    let rpc = rpc_value(&body)?;
    if let Some(error) = rpc.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("The server rejected the command.");
        if message == "tool not found" {
            return Err(Failure::UnknownTool(format!(
                "This server has no {name}. Update it to use this."
            )));
        }
        return Err(Failure::Message(message.to_owned()));
    }
    let result = rpc.get("result").cloned().unwrap_or(Value::Null);
    Ok(Ok(tool_reply(&result)))
}

pub struct Unauthorized;

fn credential_from(drafted: &Credential, tokens: TokenResponse) -> Credential {
    Credential {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at: Utc::now() + TimeDelta::seconds(tokens.expires_in),
        ..drafted.clone()
    }
}

fn tool_reply(result: &Value) -> ToolReply {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let structured = result.get("structuredContent").cloned();
    let mut pieces = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for block in content {
            pieces.extend(piece(block));
        }
    }
    let text = pieces
        .iter()
        .find_map(|piece| match piece {
            Piece::Text(text) => Some(text.clone()),
            Piece::Bytes { .. } => None,
        })
        .unwrap_or_default();
    ToolReply {
        is_error,
        text,
        structured,
        pieces,
    }
}

fn piece(block: &Value) -> Option<Piece> {
    match block.get("type").and_then(Value::as_str)? {
        "text" => Some(Piece::Text(block.get("text")?.as_str()?.to_owned())),
        "image" | "audio" => Some(Piece::Bytes {
            mime: block
                .get("mimeType")
                .and_then(Value::as_str)
                .map(str::to_owned),
            bytes: decode_b64(block.get("data").and_then(Value::as_str)?)?,
        }),
        "resource" => {
            let resource = block.get("resource")?;
            if let Some(text) = resource.get("text").and_then(Value::as_str) {
                return Some(Piece::Text(text.to_owned()));
            }
            Some(Piece::Bytes {
                mime: resource
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                bytes: decode_b64(resource.get("blob").and_then(Value::as_str)?)?,
            })
        }
        _ => None,
    }
}

fn decode_b64(data: &str) -> Option<Vec<u8>> {
    STANDARD.decode(data.trim()).ok()
}

fn rpc_value(body: &[u8]) -> Result<Value, Failure> {
    let text = std::str::from_utf8(body).map_err(Failure::message)?;
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).map_err(Failure::message);
    }
    let mut last = None;
    for line in text.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(data) {
            last = Some(value);
        }
    }
    last.ok_or_else(|| Failure::Message("The server's answer couldn't be read.".into()))
}

fn oauth_message(body: &[u8], fallback: &str) -> String {
    serde_json::from_slice::<OAuthError>(body)
        .ok()
        .and_then(|error| error.error_description)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

pub fn due(credential: &Credential) -> bool {
    credential.expires_at - TimeDelta::seconds(60) <= Utc::now()
}
