//! `/uploads/{token}`, where an agent sends a file's bytes without them passing through the model.
//! The token in the address is all it takes, so it's kept only as a hash and never logged.

use std::{
    net::{IpAddr, Ipv6Addr},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{BodyDataStream, Bytes},
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::put,
};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use bytes::BytesMut;
use futures_util::StreamExt as _;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use tokio::{task::spawn_blocking, time::timeout};
use tower_governor::key_extractor::KeyExtractor as _;
use tower_http::set_header::SetResponseHeaderLayer;
use uuid::Uuid;

use crate::{
    db::outgoing_files::{self, Place, Upload, part_at},
    error::AppError,
    rate_limit::ClientIp,
    state::AppState,
    whatsapp::media::{PART_SIZE, part_len, seal_part},
};

/// How long a sender may go without a byte
const STALLED: Duration = Duration::from_secs(60);
/// The bytes of a link's token
const TOKEN: usize = 32;
#[allow(clippy::cast_possible_wrap, reason = "1 MiB")]
const PART_BYTES: i64 = PART_SIZE as i64;

/// `/uploads`, which answers 404 while agent access is off
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/uploads/{token}", put(receive).head(progress))
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(state.clone(), switch))
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .with_state(state)
}

async fn switch(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if state.agent_access {
        next.run(request).await
    } else {
        AppError::NotFound.into_response()
    }
}

/// What a link's address ends in, told only to the agent that asked for the link, and its hash
///
/// # Errors
/// The system random number generator failed.
pub fn new_token() -> anyhow::Result<(String, [u8; 32])> {
    let mut token = [0; TOKEN];
    getrandom::fill(&mut token)?;
    Ok((BASE64_URL_SAFE_NO_PAD.encode(token), hash(&token)))
}

fn hash(token: &[u8]) -> [u8; 32] {
    Sha256::digest(token).into()
}

/// Where an upload stands, in every answer about it
#[derive(Serialize)]
struct Progress {
    received: i64,
    size: i64,
    complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

impl Progress {
    const fn new(size: i64, received: i64) -> Self {
        Self {
            received,
            size,
            complete: received == size,
            error: None,
        }
    }
}

/// Why a request got no further
enum Refused {
    Gone,
    /// Says how much has arrived, so the sender can go on from there
    At(StatusCode, Progress),
    App(AppError),
}

impl Refused {
    const fn at(status: StatusCode, size: i64, received: i64, why: &'static str) -> Self {
        let progress = Progress {
            error: Some(why),
            ..Progress::new(size, received)
        };
        Self::At(status, progress)
    }
}

impl From<AppError> for Refused {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

impl From<sqlx::Error> for Refused {
    fn from(error: sqlx::Error) -> Self {
        Self::App(error.into())
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        match self {
            Self::Gone => {
                let error = "This upload link doesn't exist, has expired, or its file is in a \
                             message already.";
                let body = Json(serde_json::json!({ "error": error }));
                (StatusCode::NOT_FOUND, body).into_response()
            }
            Self::At(status, progress) => (status, Json(progress)).into_response(),
            Self::App(error) => error.into_response(),
        }
    }
}

/// The names the IETF's resumable uploads draft gives them
async fn progress(
    State(state): State<AppState>,
    Path(token): Path<String>,
    request: Request,
) -> Result<impl IntoResponse, Refused> {
    let Upload { size, place, .. } = find(&state, &token, client_ip(&request)).await?;
    let complete = if place.received == size { "?1" } else { "?0" };
    Ok([
        ("upload-offset", place.received.to_string()),
        ("upload-length", size.to_string()),
        ("upload-complete", complete.to_owned()),
    ])
}

/// Takes the whole file, or with `Content-Range` the parts that come next. Each part is kept as it
/// arrives, so a sender that's cut off can go on from the last one.
async fn receive(
    State(state): State<AppState>,
    Path(token): Path<String>,
    request: Request,
) -> Result<Json<Progress>, Refused> {
    let ip = client_ip(&request);
    let upload = find(&state, &token, ip).await?;
    let size = upload.size;
    if upload.place.received == size {
        return Ok(Json(Progress::new(size, size)));
    }
    let (place, end) = start(&state, &token, ip, &upload, request.headers()).await?;
    let body = request.into_body().into_data_stream();
    let bad = |received, why| Err(Refused::at(StatusCode::BAD_REQUEST, size, received, why));
    match keep(&state, upload.id, size, place, end, body).await? {
        Kept::Through(received) if received == end => Ok(Json(Progress::new(size, received))),
        Kept::Through(received) => bad(
            received,
            "The body stopped early. Send the bytes from `received` on.",
        ),
        Kept::TooLong(received) => bad(received, "The body is longer than it said."),
        Kept::Overtaken => {
            let now = find(&state, &token, ip).await?.place.received;
            let why = "Another request is sending this file too.";
            Err(Refused::at(StatusCode::CONFLICT, size, now, why))
        }
    }
}

/// Where a request's bytes go, and where they end
async fn start(
    state: &AppState,
    token: &str,
    ip: IpAddr,
    upload: &Upload,
    headers: &HeaderMap,
) -> Result<(Place, i64), Refused> {
    let (size, received) = (upload.size, upload.place.received);
    let bad = |why| Refused::at(StatusCode::BAD_REQUEST, size, received, why);
    let length = content_length(headers);
    let Some(range) = headers.get(header::CONTENT_RANGE) else {
        if length.is_some_and(|length| length != size) {
            return Err(bad("The body has to be the size given to start_upload."));
        }
        let restarted = outgoing_files::restart(&state.pool, upload.id).await?;
        return Ok((restarted.ok_or(Refused::Gone)?, size));
    };
    let span = Span::parse(range)
        .filter(|span| span.total == size)
        .ok_or_else(|| {
            bad(
                "Content-Range has to be `bytes FIRST-LAST/TOTAL`, TOTAL being the size given to \
                 start_upload.",
            )
        })?;
    let elsewhere = |received| {
        let why = "Send the bytes from `received` on.";
        Refused::at(StatusCode::CONFLICT, size, received, why)
    };
    if span.first != received {
        return Err(elsewhere(received));
    }
    if !span.holds_whole_parts() {
        return Err(bad(
            "A range has to hold whole parts of 1 MiB, except the one that ends the file.",
        ));
    }
    if length.is_some_and(|length| length != span.end() - span.first) {
        return Err(bad("The body has to be the size its Content-Range says."));
    }
    match outgoing_files::go_on(&state.pool, upload.id, upload.place).await? {
        Some(place) => Ok((place, span.end())),
        None => Err(elsewhere(find(state, token, ip).await?.place.received)),
    }
}

enum Kept {
    /// Every whole part up to here
    Through(i64),
    /// Another request started the file over, or went on with it
    Overtaken,
    TooLong(i64),
}

/// Keeps the parts `body` brings, one at a time, so a file of any size takes little memory
async fn keep(
    state: &AppState,
    id: Uuid,
    size: i64,
    mut place: Place,
    end: i64,
    mut body: BodyDataStream,
) -> Result<Kept, AppError> {
    let mut waiting = BytesMut::new();
    while let Some(chunk) = next(&mut body).await {
        waiting.extend_from_slice(&chunk);
        let arrived = i64::try_from(waiting.len()).unwrap_or(i64::MAX);
        if place.received.saturating_add(arrived) > end {
            return Ok(Kept::TooLong(place.received));
        }
        loop {
            let part = part_at(place);
            let length = part_len(size, part);
            if length == 0 || waiting.len() < length {
                break;
            }
            let data = waiting.split_to(length);
            let cipher = state.cipher.clone();
            let sealed = spawn_blocking(move || seal_part(&cipher, id, part, &data))
                .await
                .map_err(|error| AppError::Internal(error.into()))??;
            match outgoing_files::add_part(&state.pool, id, place, length, &sealed).await? {
                Some(next) => place = next,
                None => return Ok(Kept::Overtaken),
            }
        }
    }
    Ok(Kept::Through(place.received))
}

/// The body's next bytes, or nothing once it ends, breaks off or stalls
async fn next(body: &mut BodyDataStream) -> Option<Bytes> {
    timeout(STALLED, body.next()).await.ok()??.ok()
}

/// The upload a link's token names. An unknown one counts against the address that tried it.
async fn find(state: &AppState, token: &str, ip: IpAddr) -> Result<Upload, Refused> {
    let token = BASE64_URL_SAFE_NO_PAD
        .decode(token)
        .ok()
        .filter(|token| token.len() == TOKEN);
    let found = match token {
        Some(token) => outgoing_files::find_upload(&state.pool, &hash(&token)).await?,
        None => None,
    };
    if found.is_none() {
        state.rate_limits.upload_unknown(ip)?;
    }
    found.ok_or(Refused::Gone)
}

fn client_ip(request: &Request) -> IpAddr {
    ClientIp
        .extract(request)
        .unwrap_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED))
}

fn content_length(headers: &HeaderMap) -> Option<i64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// A `Content-Range`, as `bytes FIRST-LAST/TOTAL`
struct Span {
    first: i64,
    last: i64,
    total: i64,
}

impl Span {
    fn parse(value: &HeaderValue) -> Option<Self> {
        let (range, total) = value
            .to_str()
            .ok()?
            .strip_prefix("bytes ")?
            .split_once('/')?;
        let (first, last) = range.split_once('-')?;
        let span = Self {
            first: first.parse().ok()?,
            last: last.parse().ok()?,
            total: total.parse().ok()?,
        };
        (0 <= span.first && span.first <= span.last && span.last < span.total).then_some(span)
    }

    const fn end(&self) -> i64 {
        self.last + 1
    }

    const fn holds_whole_parts(&self) -> bool {
        self.first % PART_BYTES == 0
            && (self.end() == self.total || (self.end() - self.first) % PART_BYTES == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_holds_whole_parts_inside_the_file() {
        let span = |text: &str| Span::parse(&HeaderValue::from_str(text).unwrap());
        let part = PART_BYTES;
        let total = part * 2 + 5;
        let whole = |text: &str| span(text).is_some_and(|span| span.holds_whole_parts());
        assert!(whole(&format!("bytes 0-{}/{total}", part - 1)));
        assert!(whole(&format!("bytes {part}-{}/{total}", total - 1)));
        assert!(whole(&format!("bytes 0-{}/{total}", total - 1)));
        assert!(!whole(&format!("bytes 0-{part}/{total}")));
        assert!(!whole(&format!("bytes 1-{part}/{total}")));
        for bad in [
            "bytes 0-8/8",
            "bytes 5-4/9",
            "bytes -1-3/9",
            "0-3/9",
            "bytes 0-3/*",
        ] {
            assert!(span(bad).is_none(), "{bad}");
        }
    }
}
