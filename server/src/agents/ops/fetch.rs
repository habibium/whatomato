//! Fetching a file an agent names by address. The address is the agent's word, so only https on
//! the public internet is reached: no proxy, and no name or IP that isn't public. Redirects are
//! followed a few times, and every hop is checked the same way.

use std::{
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use bytes::BytesMut;
use reqwest::{header, redirect};
use rustls::{ClientConfig, RootCertStore};
use tokio::task::spawn_blocking;
use url::{Host, Url};
use uuid::Uuid;

use super::{
    Caller, OpError,
    attachments::{room, too_large},
};
use crate::{
    db::outgoing_files::{self, NewFile, Place, part_at},
    oauth::client::{PublicOnly, is_public},
    state::AppState,
    whatsapp::media::{FileKind, PART_SIZE, seal_part},
};

const CONNECT: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(30);
const TOTAL: Duration = Duration::from_mins(5);
const REDIRECTS: usize = 5;

fn client() -> Result<&'static reqwest::Client, OpError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let built = build_client(true)?;
    Ok(CLIENT.get_or_init(|| built))
}

pub(super) fn build_client(https_only: bool) -> Result<reqwest::Client, OpError> {
    let tls =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|error| OpError::Internal(error.into()))?
            .with_root_certificates(RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            })
            .with_no_client_auth();
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(concat!("whatomato/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT)
        .read_timeout(IDLE)
        .timeout(TOTAL)
        .https_only(https_only)
        .redirect(redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(PublicOnly))
        .build()
        .map_err(|error| OpError::Internal(error.into()))
}

/// Accepts a public https URL and nothing else. No network.
pub fn public_https(address: &str) -> Result<Url, OpError> {
    let url = Url::parse(address.trim())
        .ok()
        .filter(|url| url.scheme() == "https" && url.host().is_some())
        .ok_or_else(|| OpError::invalid("`attachment.url` must be an https address."))?;
    hop_ok(&url)
}

fn hop_ok(url: &Url) -> Result<Url, OpError> {
    if url.scheme() != "https" || url.host().is_none() {
        return Err(OpError::invalid(
            "`attachment.url` must be an https address on the public internet.",
        ));
    }
    if url.host_str().is_some_and(blocked_name) {
        return Err(OpError::invalid(
            "`attachment.url` must be an https address on the public internet.",
        ));
    }
    let private = match url.host() {
        Some(Host::Ipv4(ip)) => !is_public(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => !is_public(IpAddr::V6(ip)),
        Some(Host::Domain(_)) | None => false,
    };
    if private {
        return Err(OpError::invalid(
            "`attachment.url` must be an https address on the public internet.",
        ));
    }
    Ok(url.clone())
}

fn blocked_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || std::path::Path::new(&host)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("local"))
}

/// The next address a redirect names, checked as a hop of its own
pub fn next_hop(current: &Url, location: &str) -> Result<Url, OpError> {
    let joined = current.join(location).map_err(|_| {
        OpError::invalid(
            "The file at `attachment.url` couldn't be fetched: it redirects elsewhere.",
        )
    })?;
    hop_ok(&joined)
}

/// Fetches the file at `address` into an upload no send has taken, under the name and type its
/// answer gave
///
/// # Errors
/// [`OpError::Invalid`] for an address that isn't public https, leads to one that isn't, doesn't
/// answer with a file, or answers with more than a file may have.
pub async fn file(state: &AppState, caller: &Caller, address: &str) -> Result<Uuid, OpError> {
    let response = answer(client()?, public_https(address)?).await?;
    fetched(state, caller, response).await
}

/// What `url` answers, after its redirects
pub(super) async fn answer(
    http: &reqwest::Client,
    mut url: Url,
) -> Result<reqwest::Response, OpError> {
    for _ in 0..=REDIRECTS {
        let response = http.get(url.clone()).send().await.map_err(|_| {
            unreachable("the address didn't answer, or isn't on the public internet")
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        if !status.is_redirection() {
            return Err(unreachable(&format!("it answered {status}")));
        }
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| unreachable("it redirects without saying where"))?;
        url = next_hop(&url, location)?;
    }
    Err(unreachable("it redirects too many times"))
}

fn unreachable(why: &str) -> OpError {
    OpError::invalid(&format!(
        "The file at `attachment.url` couldn't be fetched: {why}."
    ))
}

pub(super) async fn fetched(
    state: &AppState,
    caller: &Caller,
    response: reqwest::Response,
) -> Result<Uuid, OpError> {
    let length = response
        .content_length()
        .map(|length| i64::try_from(length).unwrap_or(i64::MAX));
    let limit = i64::try_from(state.max_file_bytes()).unwrap_or(i64::MAX);
    if length.is_some_and(|length| length > limit) {
        return Err(too_large(state));
    }
    let headers = response.headers();
    let mime_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_lowercase());
    let name = headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| name_from_disposition(&String::from_utf8_lossy(value.as_bytes())))
        .or_else(|| {
            let last = response.url().path_segments()?.next_back()?;
            (!last.is_empty()).then(|| percent_decoded(last))
        });
    let is_page = mime_type.as_deref() == Some("text/html");
    if is_page && !html_name(name.as_deref()) {
        return Err(OpError::invalid(
            "The address answered with a web page, not a file. Give a link that downloads the \
             file itself.",
        ));
    }
    room(state, caller, length.unwrap_or(1)).await?;

    let id = Uuid::new_v4();
    let mime_type = mime_type
        .filter(|_| !is_page)
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    let new = NewFile {
        id,
        user_id: caller.user_id(),
        connection_id: Some(caller.id()),
        kind: FileKind::of(&mime_type),
        mime_type: &mime_type,
        file_name: name.as_deref(),
        size: 0,
        link: None,
        attached: false,
    };
    outgoing_files::save(&state.pool, new).await?;
    let kept = keep(state, id, limit, response).await;
    let outcome = match kept {
        Ok(()) => room(state, caller, 0).await,
        Err(error) => Err(error),
    };
    if let Err(error) = outcome {
        outgoing_files::discard(&state.pool, id).await?;
        return Err(error);
    }
    Ok(id)
}

/// Keeps the answer's body part by part as it comes, so a slow address holds no database
/// connection
async fn keep(
    state: &AppState,
    id: Uuid,
    limit: i64,
    mut response: reqwest::Response,
) -> Result<(), OpError> {
    let mut place = Place {
        round: 0,
        received: 0,
    };
    let mut waiting = BytesMut::new();
    let mut coming = true;
    while coming {
        if let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| unreachable("the download broke off"))?
        {
            waiting.extend_from_slice(&chunk);
        } else {
            coming = false;
        }
        let arrived = i64::try_from(waiting.len()).unwrap_or(i64::MAX);
        if place.received.saturating_add(arrived) > limit {
            return Err(too_large(state));
        }
        while waiting.len() >= PART_SIZE || (!coming && !waiting.is_empty()) {
            let data = waiting.split_to(waiting.len().min(PART_SIZE));
            let (cipher, part, length) = (state.cipher.clone(), part_at(place), data.len());
            let sealed = spawn_blocking(move || seal_part(&cipher, id, part, &data))
                .await
                .map_err(|error| OpError::Internal(error.into()))??;
            place = outgoing_files::add_part(&state.pool, id, place, length, &sealed)
                .await?
                .ok_or_else(|| OpError::Internal(anyhow::anyhow!("a fetched file changed")))?;
        }
    }
    if place.received == 0 {
        return Err(OpError::invalid("The file at `attachment.url` is empty."));
    }
    outgoing_files::finish(&state.pool, id).await?;
    Ok(())
}

fn html_name(name: Option<&str>) -> bool {
    name.is_some_and(|name| {
        name.get(name.len().saturating_sub(5)..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".html"))
            || name
                .get(name.len().saturating_sub(4)..)
                .is_some_and(|ext| ext.eq_ignore_ascii_case(".htm"))
    })
}

/// The name a `Content-Disposition` gives, `filename*` before `filename`
fn name_from_disposition(value: &str) -> Option<String> {
    let parameter = |wanted: &str| {
        value.split(';').skip(1).find_map(|part| {
            let (name, value) = part.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case(wanted)
                .then(|| value.trim().trim_matches('"'))
        })
    };
    parameter("filename*")
        .and_then(|value| value.splitn(3, '\'').nth(2))
        .map(percent_decoded)
        .or_else(|| parameter("filename").map(str::to_owned))
        .filter(|name| !name.trim().is_empty())
}

fn percent_decoded(text: &str) -> String {
    url::form_urlencoded::parse(format!("n={}", text.replace('+', "%2B")).as_bytes())
        .next()
        .map_or_else(|| text.to_owned(), |(_, value)| value.into_owned())
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::{
        answer, build_client, name_from_disposition, next_hop, percent_decoded, public_https,
    };

    #[test]
    fn a_names_escapes_are_undone() {
        assert_eq!(percent_decoded("March%20invoice.pdf"), "March invoice.pdf");
        assert_eq!(percent_decoded("a+b.txt"), "a+b.txt");
    }

    #[test]
    fn a_url_is_refused_before_any_connection() {
        assert!(public_https("http://example.com/a").is_err());
        assert!(public_https("https://127.0.0.1/a").is_err());
        assert!(public_https("https://localhost/a").is_err());
        assert!(public_https("https://10.0.0.1/a").is_err());
        assert!(public_https("https://8.8.8.8/a").is_ok());
        assert!(public_https("not a url").is_err());
    }

    #[test]
    fn a_redirect_to_http_or_a_private_address_is_refused() {
        let from = Url::parse("https://example.com/file").unwrap();
        assert!(next_hop(&from, "http://example.com/file").is_err());
        assert!(next_hop(&from, "https://127.0.0.1/file").is_err());
        assert!(next_hop(&from, "https://10.0.0.1/file").is_err());
        assert!(next_hop(&from, "https://192.168.1.1/file").is_err());
        assert!(next_hop(&from, "https://example.com/other").is_ok());
    }

    /// A server on this machine that redirects its paths as `leads_to` says
    async fn redirecting(leads_to: &'static [(&'static str, &'static str)]) -> Url {
        use axum::{Router, response::Redirect, routing::get};

        let mut app = Router::new();
        for (path, to) in leads_to {
            app = app.route(path, get(move || async move { Redirect::temporary(to) }));
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Url::parse(&format!("http://{address}/")).unwrap()
    }

    #[tokio::test]
    async fn a_redirect_that_leaves_the_public_internet_goes_no_further() {
        let server = redirecting(&[
            ("/http", "http://example.com/file"),
            ("/private", "https://127.0.0.1/file"),
            ("/named", "https://metadata.localhost/file"),
            // Its next address is this server's own, which is no longer https
            ("/round", "/round"),
        ])
        .await;
        let http = build_client(false).unwrap();
        for path in ["http", "private", "named", "round"] {
            let refused = answer(&http, server.join(path).unwrap()).await;
            assert!(
                matches!(refused, Err(super::OpError::Invalid(_))),
                "{path} was followed"
            );
        }
    }

    #[test]
    fn content_disposition_prefers_filename_star() {
        assert_eq!(
            name_from_disposition(
                "attachment; filename=\"plain.pdf\"; filename*=UTF-8''March%20invoice.pdf"
            )
            .as_deref(),
            Some("March invoice.pdf")
        );
        assert_eq!(
            name_from_disposition("attachment; filename=\"plain.pdf\"").as_deref(),
            Some("plain.pdf")
        );
        assert_eq!(name_from_disposition("inline"), None);
        assert_eq!(name_from_disposition("attachment; filename=\"\""), None);
    }
}
