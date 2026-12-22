//! Sends a file to the link `start_upload` gave, a piece at a time, so a connection that drops
//! costs only the piece it was on

use std::{io::SeekFrom, path::Path, sync::OnceLock, time::Duration};

use reqwest::{StatusCode, header};
use serde_json::Value;
use tokio::{
    fs::File,
    io::{AsyncReadExt as _, AsyncSeekExt as _},
};

use crate::failure::Failure;

/// Every piece but the last has to be a whole number of the server's 1 MiB parts
const PIECE: u64 = 8 * 1024 * 1024;
/// Tries in a row that bring the server no more of the file
const TRIES: u32 = 5;

fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            // For one piece, which a slow connection can take minutes over
            .timeout(Duration::from_mins(10))
            .build()
            .expect("HTTP client")
    })
}

/// Sends the `size` bytes of the file at `path`, going on from wherever the server says it stands
pub async fn send(link: &str, path: &Path, size: u64) -> Result<(), Failure> {
    let mut file = File::open(path).await.map_err(Failure::message)?;
    let mut received = 0;
    let mut stuck = 0;
    while received < size {
        let end = (received + PIECE).min(size);
        let piece = read(&mut file, received, end).await?;
        let problem = match put(link, piece, received, end, size).await {
            Answer::Stands(now) if now > received => {
                received = now;
                stuck = 0;
                continue;
            }
            Answer::Stands(now) => {
                received = now;
                "the server kept none of the last piece".to_owned()
            }
            Answer::TryAgain(problem) => problem,
            Answer::Refused(problem) => return Err(Failure::Message(problem)),
        };
        stuck += 1;
        if stuck == TRIES {
            return Err(Failure::Message(format!(
                "The file didn't finish uploading: {problem}."
            )));
        }
        tokio::time::sleep(Duration::from_secs(1 << stuck)).await;
    }
    Ok(())
}

async fn read(file: &mut File, start: u64, end: u64) -> Result<Vec<u8>, Failure> {
    let changed = |_| Failure::Message("The file changed while it was being sent.".into());
    let mut piece = vec![0; usize::try_from(end - start).map_err(Failure::message)?];
    file.seek(SeekFrom::Start(start)).await.map_err(changed)?;
    file.read_exact(&mut piece).await.map_err(changed)?;
    Ok(piece)
}

enum Answer {
    /// How much of the file the server has
    Stands(u64),
    TryAgain(String),
    Refused(String),
}

async fn put(link: &str, piece: Vec<u8>, start: u64, end: u64, size: u64) -> Answer {
    let request = http()
        .put(link)
        .header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", end - 1),
        )
        .body(piece);
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => return Answer::TryAgain(error.to_string()),
    };
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
    if let Some(received) = answer["received"].as_u64() {
        return Answer::Stands(received);
    }
    let problem = answer["error"]
        .as_str()
        .map_or_else(|| format!("the server answered {status}"), str::to_owned);
    if status.is_server_error()
        || status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::REQUEST_TIMEOUT
    {
        Answer::TryAgain(problem)
    } else {
        Answer::Refused(problem)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        Router,
        body::Bytes,
        extract::{DefaultBodyLimit, State},
        http::HeaderMap,
        response::{IntoResponse, Response},
        routing::put,
    };
    use serde_json::json;

    use super::*;

    /// A server that has trouble with the first pieces it's sent
    #[derive(Default)]
    struct Troubled {
        kept: Vec<u8>,
        troubles: Vec<&'static str>,
    }

    type Shared = Arc<Mutex<Troubled>>;

    async fn take(State(shared): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
        let mut server = shared.lock().unwrap();
        let range = headers["content-range"].to_str().unwrap().to_owned();
        let start: usize = range["bytes ".len()..range.find('-').unwrap()]
            .parse()
            .unwrap();
        let at = |kept: &Vec<u8>, status| {
            (status, axum::Json(json!({ "received": kept.len() }))).into_response()
        };
        if start != server.kept.len() {
            return at(&server.kept, StatusCode::CONFLICT);
        }
        let trouble = (!server.troubles.is_empty()).then(|| server.troubles.remove(0));
        match trouble {
            Some("down") => StatusCode::BAD_GATEWAY.into_response(),
            // Took a part of the piece, then lost the connection
            Some("cut") => {
                server.kept.extend_from_slice(&body[..4 * 1024 * 1024]);
                at(&server.kept, StatusCode::BAD_REQUEST)
            }
            Some("over") => (
                StatusCode::NOT_FOUND,
                axum::Json(json!({ "error": "This upload link has expired." })),
            )
                .into_response(),
            _ => {
                server.kept.extend_from_slice(&body);
                at(&server.kept, StatusCode::OK)
            }
        }
    }

    async fn uploaded(troubles: Vec<&'static str>) -> (Result<(), Failure>, bool) {
        let server: Shared = Arc::new(Mutex::new(Troubled {
            troubles,
            ..Troubled::default()
        }));
        let app = Router::new()
            .route("/uploads/t", put(take))
            .layer(DefaultBodyLimit::disable())
            .with_state(Arc::clone(&server));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let file: Vec<u8> = (0..=250_u8).cycle().take(20 * 1024 * 1024 + 7).collect();
        let path = std::env::temp_dir().join(format!(
            "whatomato-upload-{}-{}",
            std::process::id(),
            address.port()
        ));
        std::fs::write(&path, &file).unwrap();
        let sent = send(
            &format!("http://{address}/uploads/t"),
            &path,
            file.len() as u64,
        )
        .await;
        std::fs::remove_file(&path).unwrap();
        let whole = server.lock().unwrap().kept == file;
        (sent, whole)
    }

    #[tokio::test]
    async fn a_file_arrives_whole_through_failures_and_cuts() {
        let (sent, whole) = uploaded(vec!["down", "cut", "cut"]).await;
        assert_eq!(sent, Ok(()));
        assert!(whole);
    }

    #[tokio::test]
    async fn a_link_that_is_over_ends_the_upload_at_once() {
        let (sent, whole) = uploaded(vec!["over"]).await;
        assert_eq!(
            sent,
            Err(Failure::Message("This upload link has expired.".into()))
        );
        assert!(!whole);
    }
}
