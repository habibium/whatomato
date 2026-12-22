use clap::Parser;

mod api;
mod args;
mod commands;
mod failure;
mod login;
mod output;
mod session;
mod skill;
mod store;
mod upload;

use std::{io::IsTerminal, path::Path};

use commands::{
    Work, attachment_arguments, file_attachment, file_meta, object, send_args, work,
    write_attachment,
};
use failure::Failure;
use serde_json::{Map, Value, json};

#[must_use]
pub fn run() -> i32 {
    let cli = match args::Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let code = error.exit_code();
            let _ = error.print();
            return code;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    match runtime.block_on(execute(cli)) {
        Ok(None) => 0,
        Ok(Some(url)) => {
            eprintln!("Waiting for approval: {url}");
            4
        }
        Err(failure) => {
            eprintln!("{}", failure.text());
            failure.code()
        }
    }
}

/// The attachment that names the file at `path`, once it went to the server
async fn uploaded(
    session: &mut session::Session,
    store: &store::Store,
    path: &Path,
    send: &args::SendArgs,
) -> Result<Map<String, Value>, Failure> {
    let (size, name) = file_meta(path, send)?;
    let arguments = json!({ "file_name": name, "size": size, "mime_type": send.mime_type });
    let started = match session.call(store, "start_upload", &arguments).await {
        Ok(started) => started,
        // A server older than uploads takes a small file inside the call
        Err(Failure::UnknownTool(_)) => return file_attachment(path, send),
        Err(failure) => return Err(failure),
    };
    if started.is_error {
        return Err(Failure::Message(started.text));
    }
    let answer = started.structured.unwrap_or_default();
    let (Some(link), Some(id)) = (answer["link"].as_str(), answer["upload_id"].as_str()) else {
        return Err(Failure::Message(
            "The server didn't say where to send the file.".into(),
        ));
    };
    upload::send(link, path, size).await?;
    Ok(object([
        ("upload", Some(json!(id))),
        (
            "file_name",
            send.file_name.as_deref().map(|name| json!(name)),
        ),
        (
            "mime_type",
            send.mime_type.as_deref().map(|mime| json!(mime)),
        ),
    ]))
}

async fn execute(cli: args::Cli) -> Result<Option<String>, Failure> {
    let store = store::Store::user()?;
    let planned = work(&cli.command)?;
    match planned {
        Work::Login => {
            let server = cli.server.as_deref().unwrap_or(args::DEFAULT_SERVER);
            login::login(server, &store, true).await?;
            Ok(None)
        }
        Work::Logout => {
            login::logout(cli.server.as_deref(), cli.token.as_deref(), &store).await?;
            Ok(None)
        }
        Work::Skill(install) => {
            for path in skill::install(install)? {
                println!("{}", path.display());
            }
            Ok(None)
        }
        Work::Tool { name, arguments } => {
            let mut session =
                session::Session::resolve(cli.server.as_deref(), cli.token.as_deref(), &store)?;
            let reply = session.call(&store, name, &arguments).await?;
            present(&reply, cli.json)
        }
        Work::Send(send) => {
            let mut session =
                session::Session::resolve(cli.server.as_deref(), cli.token.as_deref(), &store)?;
            let mut arguments = send_args(send)?;
            if let Some(path) = &send.attachment {
                let attachment = uploaded(&mut session, &store, path, send).await?;
                arguments.insert("attachment".into(), Value::Object(attachment));
            }
            let reply = session
                .call(&store, "send_message", &Value::Object(arguments))
                .await?;
            present(&reply, cli.json)
        }
        Work::Attachment(get) => {
            let arguments = attachment_arguments(get);
            let mut session =
                session::Session::resolve(cli.server.as_deref(), cli.token.as_deref(), &store)?;
            let reply = session.call(&store, "get_attachment", &arguments).await?;
            let json = cli.json || !std::io::stdout().is_terminal();
            let shown = output::show(&reply, json)?;
            if !shown.stdout.is_empty() {
                println!("{}", shown.stdout);
            }
            let path = write_attachment(get, &reply)?;
            println!("Wrote {}", path.display());
            Ok(shown.approval)
        }
    }
}

fn present(reply: &api::ToolReply, json_flag: bool) -> Result<Option<String>, Failure> {
    let json = json_flag || !std::io::stdout().is_terminal();
    let shown = output::show(reply, json)?;
    if !shown.stdout.is_empty() {
        println!("{}", shown.stdout);
    }
    Ok(shown.approval)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    use axum::{
        Json, Router,
        extract::Form,
        http::StatusCode,
        routing::{get, post},
    };
    use chrono::{TimeDelta, Utc};
    use serde_json::{Value, json};

    use crate::{
        api::{self, Poll},
        store::{Credential, Store},
    };

    const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

    #[tokio::test]
    async fn login_whoami_and_logout_round_trip() {
        let state = Arc::new(Mutex::new(Flow::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let server = format!("http://{}", listener.local_addr().expect("addr"));
        let app = router(&state, &server);
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });

        let drafted = draft(&server);
        let pending = api::poll_device(
            &drafted.token_endpoint,
            &drafted.client_id,
            "whatomato_dc_test",
            &drafted,
            0,
        )
        .await
        .expect("poll");
        assert!(matches!(pending, Poll::Pending { .. }));

        let dir = std::env::temp_dir().join(format!(
            "whatomato-login-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let store = Store::at(dir.clone());
        crate::login::login(&server, &store, false)
            .await
            .expect("login");
        let saved = store.load().expect("load").expect("credential");
        assert_eq!(saved.access_token, "whatomato_at_one");

        let mut session = crate::session::Session::resolve(None, None, &store).expect("session");
        let reply = session
            .call(&store, "whoami", &json!({}))
            .await
            .expect("whoami");
        assert_eq!(reply.structured.expect("body")["connection_name"], "CLI");
        let refreshed = store.load().expect("load").expect("refreshed");
        assert_eq!(refreshed.access_token, "whatomato_at_two");
        assert!(state.lock().expect("flow").refused_once);

        crate::login::logout(None, None, &store)
            .await
            .expect("logout");
        assert!(state.lock().expect("flow").revoked);
        assert!(store.load().expect("load").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn send_falls_back_to_base64_when_start_upload_is_unknown() {
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let server = format!("http://{}", listener.local_addr().expect("addr"));
        let app = Router::new().route(
            "/mcp",
            post({
                let seen = Arc::clone(&seen);
                move |Json(body): Json<Value>| {
                    let seen = Arc::clone(&seen);
                    async move {
                        let name = body["params"]["name"].as_str().unwrap_or("").to_owned();
                        seen.lock().expect("seen").push(body.clone());
                        if name == "start_upload" {
                            // What rmcp, which every server runs, answers for a tool it lacks
                            return Json(json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "error": { "code": -32602, "message": "tool not found" }
                            }));
                        }
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": {
                                "isError": false,
                                "structuredContent": {"outcome": "queued"},
                                "content": [{"type": "text", "text": "{\"outcome\":\"queued\"}"}]
                            }
                        }))
                    }
                }
            }),
        );
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });

        let dir = std::env::temp_dir().join(format!(
            "whatomato-fallback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("note.txt");
        std::fs::write(&path, b"hello").unwrap();
        let cli = crate::args::Cli::parse_from([
            "whatomato",
            "--server",
            &server,
            "--token",
            "whatomato_ak_test",
            "send",
            "--type",
            "contact",
            "--recipient",
            "+8801711111111",
            "--body",
            "Hi",
            "--attachment",
            path.to_str().unwrap(),
        ]);
        crate::execute(cli.unwrap()).await.expect("send");
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls[0]["params"]["name"], "start_upload");
        assert_eq!(calls[1]["params"]["name"], "send_message");
        assert!(calls[1]["params"]["arguments"]["attachment"]["data"].is_string());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn draft(server: &str) -> Credential {
        Credential {
            server: server.to_owned(),
            client_id: format!("{server}/oauth/cli.json"),
            token_endpoint: format!("{server}/oauth/token"),
            revocation_endpoint: format!("{server}/oauth/revoke"),
            resource: format!("{server}/mcp"),
            access_token: String::new(),
            refresh_token: String::new(),
            expires_at: Utc::now() + TimeDelta::hours(1),
        }
    }

    fn router(state: &Arc<Mutex<Flow>>, server: &str) -> Router {
        Router::new()
            .route(
                "/.well-known/oauth-authorization-server",
                get({
                    let server = server.to_owned();
                    move || {
                        let server = server.clone();
                        async move { discovery(&server) }
                    }
                }),
            )
            .route(
                "/oauth/device_authorization",
                post({
                    let server = server.to_owned();
                    move |form: Form<HashMap<String, String>>| {
                        let server = server.clone();
                        async move { device(&server, &form) }
                    }
                }),
            )
            .route(
                "/oauth/token",
                post({
                    let state = Arc::clone(state);
                    move |form: Form<HashMap<String, String>>| {
                        let state = Arc::clone(&state);
                        async move { token(&state, &form) }
                    }
                }),
            )
            .route(
                "/oauth/revoke",
                post({
                    let state = Arc::clone(state);
                    move || {
                        let state = Arc::clone(&state);
                        async move {
                            state.lock().expect("flow").revoked = true;
                            StatusCode::OK
                        }
                    }
                }),
            )
            .route(
                "/mcp",
                post({
                    let state = Arc::clone(state);
                    move |request: axum::extract::Request| {
                        let state = Arc::clone(&state);
                        async move { mcp(&state, &request) }
                    }
                }),
            )
    }

    #[derive(Default)]
    struct Flow {
        polls: u32,
        revoked: bool,
        refused_once: bool,
    }

    fn discovery(server: &str) -> Json<Value> {
        Json(json!({
            "issuer": server,
            "token_endpoint": format!("{server}/oauth/token"),
            "revocation_endpoint": format!("{server}/oauth/revoke"),
            "device_authorization_endpoint": format!("{server}/oauth/device_authorization"),
        }))
    }

    fn device(server: &str, form: &Form<HashMap<String, String>>) -> Json<Value> {
        assert_eq!(
            form.0.get("client_id").map(String::as_str),
            Some(format!("{server}/oauth/cli.json").as_str())
        );
        Json(json!({
            "device_code": "whatomato_dc_test",
            "user_code": "WDJB-MJHT",
            "verification_uri": format!("{server}/device"),
            "verification_uri_complete": format!("{server}/device?code=WDJB-MJHT"),
            "expires_in": 600,
            "interval": 0
        }))
    }

    fn token(
        state: &Arc<Mutex<Flow>>,
        form: &Form<HashMap<String, String>>,
    ) -> (StatusCode, Json<Value>) {
        let grant = form.0.get("grant_type").map(String::as_str);
        if grant == Some(DEVICE_GRANT) {
            let first = {
                let mut flow = state.lock().expect("flow");
                flow.polls += 1;
                flow.polls == 1
            };
            if first {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "authorization_pending"})),
                );
            }
            return (
                StatusCode::OK,
                Json(json!({
                    "access_token": "whatomato_at_one",
                    "refresh_token": "whatomato_rt_one",
                    "expires_in": 3600,
                    "token_type": "Bearer"
                })),
            );
        }
        assert_eq!(grant, Some("refresh_token"));
        assert_eq!(
            form.0.get("refresh_token").map(String::as_str),
            Some("whatomato_rt_one")
        );
        (
            StatusCode::OK,
            Json(json!({
                "access_token": "whatomato_at_two",
                "refresh_token": "whatomato_rt_two",
                "expires_in": 3600,
                "token_type": "Bearer"
            })),
        )
    }

    fn mcp(
        state: &Arc<Mutex<Flow>>,
        request: &axum::extract::Request,
    ) -> (StatusCode, Json<Value>) {
        let auth = request
            .headers()
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        if auth.ends_with("whatomato_at_one") {
            state.lock().expect("flow").refused_once = true;
            return (StatusCode::UNAUTHORIZED, Json(json!({})));
        }
        (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "isError": false,
                    "structuredContent": {"connection_name": "CLI"},
                    "content": [{"type": "text", "text": "{\"connection_name\":\"CLI\"}"}]
                }
            })),
        )
    }
}
