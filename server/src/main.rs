use std::{
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
};

use axum::{
    Extension, Router,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
};
use server::{
    ClientIpHeader, PwnedPasswords, RateLimits,
    agents::events::Events,
    config::Config,
    crypto::Cipher,
    email::Mailer,
    oauth::client::Clients,
    push::Push,
    scheduler::Scheduler,
    state::AppState,
    whatsapp::{
        arrivals::{Arrivals, WaitSlots},
        inbox::Inbox,
        manager::WhatsApp,
        supervisor::Context,
    },
};
use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;
use tower_http::{
    compression::{
        CompressionLayer, CompressionLevel,
        predicate::{DefaultPredicate, NotForContentType, Predicate},
    },
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
    trace::TraceLayer,
};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};
use utoipa_scalar::{Scalar, Servable as ScalarServable};

#[tokio::main]
#[allow(clippy::too_many_lines)]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    // .env is a dev convenience; production supplies real environment variables
    dotenvy::dotenv().ok();
    let config = Config::from_env()?;

    let pool = PgPoolOptions::new().connect(&config.database_url).await?;
    sqlx::migrate!().run(&pool).await?;
    server::spawn_cleanup(pool.clone());

    let mailer = Mailer::new(config.smtp_url.as_deref(), config.email_from)?;
    tokio::spawn({
        let mailer = mailer.clone();
        async move { mailer.check().await }
    });
    tracing::info!("links in emails point at {}", config.app_url);
    let cipher = Cipher::new(&config.encryption_key);
    let app_url = Arc::new(config.app_url);
    let agent_reading = config.agent_access && config.agent_reading;
    let context = Context::new(
        pool.clone(),
        cipher.clone(),
        mailer.clone(),
        Arc::clone(&app_url),
    );
    let (whatsapp, arrivals) = open_whatsapp(context, agent_reading, &pool).await?;
    whatsapp.boot().await?;
    whatsapp.refresh_version_daily();
    let scheduler = Scheduler::spawn(
        pool.clone(),
        cipher.clone(),
        whatsapp.clone(),
        config.agent_access,
    );
    let push = Push::start(&pool, &cipher).await?;
    let events = Events::default();
    let state = AppState {
        pool: pool.clone(),
        mailer,
        app_url,
        rate_limits: RateLimits::default(),
        pwned_passwords: PwnedPasswords::hibp()?,
        oauth_clients: Clients::fetched()?,
        cipher,
        whatsapp: whatsapp.clone(),
        push,
        events: events.clone(),
        agent_access: config.agent_access,
        agent_reading,
        max_linked_accounts: config.max_linked_accounts,
        max_file_mb: config.max_file_mb,
        arrivals,
        waits: WaitSlots::default(),
    };

    let (router, api) = server::router();
    let (mcp, mcp_shutdown) = server::mcp::router(state.clone(), config.port);
    let uploads = server::uploads::router(state.clone());

    // `precompressed_*` serves the .br/.gz siblings the web build emits, so the
    // CompressionLayer below only ever has to compress API and docs responses.
    let assets = ServeDir::new(config.web_dir.join("assets"))
        .precompressed_br()
        .precompressed_gzip();

    // Only /assets/* filenames are content-hashed, so nothing else may be cached;
    // a 404 there must not be pinned either, or a mid-deploy miss sticks for a year.
    let assets_router =
        Router::new()
            .fallback_service(assets)
            .layer(SetResponseHeaderLayer::overriding(
                header::CACHE_CONTROL,
                |res: &Response| {
                    res.status()
                        .is_success()
                        .then(|| HeaderValue::from_static("public, max-age=31536000, immutable"))
                },
            ));
    let app = router
        .fallback_service(web_pages(&config.web_dir))
        .with_state(state)
        .merge(mcp)
        .merge(uploads)
        .merge(Scalar::with_url("/api/docs", api))
        .nest_service("/assets", assets_router)
        .layer(Extension(ClientIpHeader(config.client_ip_header)))
        .layer(compression())
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<_>| {
                // Path only, as query strings carry the tokens from emailed links. tower-http's own
                // target keeps RUST_LOG filtering this span as before.
                tracing::debug_span!(
                    target: "tower_http::trace::make_span",
                    "request",
                    method = %request.method(),
                    path = logged_path(request.uri().path()),
                )
            }),
        );

    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, config.port)).await?;
    tracing::info!("server running on http://{}", listener.local_addr()?);

    // The peer address is what the rate limit keys on when no CLIENT_IP_HEADER is set
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        // Pages left open hold a stream each, which would keep the server from stopping
        events.close();
    })
    .await?;
    // Only now: cancelling while serve drains would cut off agent calls still running
    mcp_shutdown.cancel();

    // Sends finish on their clients, and clients flush their keys to the database, so they stop in
    // this order before the pool closes
    scheduler.shutdown().await;
    whatsapp.shutdown().await;
    pool.close().await;
    tracing::info!("server stopped");
    Ok(())
}

/// Upload tokens sit in the path; the log names the route without them
fn logged_path(path: &str) -> &str {
    if path.starts_with("/uploads/") {
        "/uploads/{token}"
    } else {
        path
    }
}

/// The web app's pages: every path that isn't a file gets `index.html`, with a 404 when the app has no
/// page there
fn web_pages(web_dir: &Path) -> Router {
    let index = ServeFile::new(web_dir.join("index.html"))
        .precompressed_br()
        .precompressed_gzip();
    let web = ServeDir::new(web_dir)
        .precompressed_br()
        .precompressed_gzip()
        .fallback(index);
    Router::new()
        .fallback_service(web)
        .layer(middleware::from_fn(bare_root))
        .layer(middleware::from_fn(app_page))
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        // No page, the consent page least of all, may be drawn inside another site's frame
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'none'"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
}

/// The hosted instance's home page answers `/` at the edge, where a route can't match a query string,
/// so `/?fbclid=…` from a shared link goes to plain `/`. The app's own `/` ignores a query anyway.
async fn bare_root(request: Request, next: Next) -> Response {
    if request.uri().path() == "/" && request.uri().query().is_some() {
        return Redirect::to("/").into_response();
    }
    next.run(request).await
}

/// Keeps the app's pages out of search engines: they're empty until the app runs. Files stay open to
/// them, since the hosted instance's home page shows the favicon from here.
async fn app_page(request: Request, next: Next) -> Response {
    let found = is_app_page(request.uri().path());
    let mut response = next.run(request).await;
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"text/html"));
    if html {
        response
            .headers_mut()
            .insert("x-robots-tag", HeaderValue::from_static("noindex"));
        if !found {
            *response.status_mut() = StatusCode::NOT_FOUND;
        }
    }
    response
}

/// The routes in `web/src/routes`
fn is_app_page(path: &str) -> bool {
    let path = path.strip_suffix('/').unwrap_or(path);
    match path {
        "" | "/index.html" | "/agents" | "/contacts" | "/device" | "/forgot-password"
        | "/history" | "/messages" | "/reset-password" | "/settings" | "/signin" | "/signup"
        | "/templates" | "/verify-email" | "/whatsapp" => true,
        _ => ["/agents/", "/contacts/"]
            .iter()
            .filter_map(|parent| path.strip_prefix(parent))
            .any(|page| !page.is_empty() && !page.contains('/')),
    }
}

fn compression() -> CompressionLayer<impl Predicate> {
    CompressionLayer::new()
        .br(true)
        .gzip(true)
        .quality(CompressionLevel::Fastest)
        // woff2 is already compressed; encoding it only adds bytes
        .compress_when(DefaultPredicate::new().and(NotForContentType::const_new("font/")))
}

fn init_tracing() {
    tracing_subscriber::registry()
        .with(
            // Libraries stay at warn: the WhatsApp library logs phone numbers and pair codes at info
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("warn,server=debug,tower_http=debug")),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();
}

/// Resolves on Ctrl-C, or on the SIGTERM that `docker stop` sends. As PID 1 in the container the
/// server gets no default SIGTERM handling, so without this Docker kills it once its timeout runs out.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install the Ctrl-C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install the SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down, letting in-flight requests finish");
}

async fn open_whatsapp(
    context: Context,
    reading: bool,
    pool: &sqlx::PgPool,
) -> anyhow::Result<(WhatsApp, Arrivals)> {
    let arrivals = Arrivals::default();
    let whatsapp = WhatsApp::new(with_inbox(context, reading, pool, arrivals.clone()).await?);
    Ok((whatsapp, arrivals))
}

/// With reading on, the context that keeps the messages of the chats agents may read
async fn with_inbox(
    context: Context,
    reading: bool,
    pool: &sqlx::PgPool,
    arrivals: Arrivals,
) -> anyhow::Result<Context> {
    if !reading {
        return Ok(context);
    }
    let inbox = Inbox::start(pool.clone(), arrivals);
    // Before any account connects, so its first messages aren't dropped as unreadable
    inbox.readers().reload(pool).await?;
    Ok(context.with_inbox(inbox))
}

#[cfg(test)]
mod tests {
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode, header},
        middleware,
    };
    use tower::ServiceExt;

    use super::{app_page, bare_root, is_app_page};

    async fn get(uri: &str) -> (StatusCode, Option<String>) {
        let app = Router::new()
            .fallback(|| async { "page" })
            .layer(middleware::from_fn(bare_root));
        let response = app
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|value| value.to_str().unwrap().to_owned());
        (response.status(), location)
    }

    #[tokio::test]
    async fn the_root_drops_its_query_and_other_pages_keep_theirs() {
        assert_eq!(
            get("/?fbclid=1").await,
            (StatusCode::SEE_OTHER, Some("/".into()))
        );
        assert_eq!(get("/?").await, (StatusCode::SEE_OTHER, Some("/".into())));
        assert_eq!(get("/").await, (StatusCode::OK, None));
        assert_eq!(get("/verify-email?token=t").await, (StatusCode::OK, None));
    }

    async fn page(uri: &str, content_type: &'static str) -> (StatusCode, bool) {
        let app = Router::new()
            .fallback(move || async move { ([(header::CONTENT_TYPE, content_type)], "page") })
            .layer(middleware::from_fn(app_page));
        let response = app
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let noindex = response.headers().contains_key("x-robots-tag");
        (response.status(), noindex)
    }

    #[tokio::test]
    async fn only_the_apps_own_pages_are_found_and_none_are_indexed() {
        for uri in ["/", "/signin", "/agents/?approval=1", "/contacts/42"] {
            assert_eq!(page(uri, "text/html").await, (StatusCode::OK, true));
        }
        for uri in ["/pricing", "/llms.txt", "/agents/a/b", "/signin/x"] {
            assert_eq!(page(uri, "text/html").await, (StatusCode::NOT_FOUND, true));
        }
        assert_eq!(
            page("/favicon-32.png", "image/png").await,
            (StatusCode::OK, false)
        );
    }

    #[test]
    fn every_route_of_the_web_app_is_found() {
        let tree = concat!(env!("CARGO_MANIFEST_DIR"), "/../web/src/routeTree.gen.ts");
        let tree = std::fs::read_to_string(tree).unwrap();
        let routes: Vec<_> = tree
            .split_once("interface FileRoutesByFullPath {")
            .and_then(|(_, rest)| rest.split_once('}'))
            .unwrap()
            .0
            .lines()
            .filter_map(|line| line.trim().strip_prefix('\'')?.split('\'').next())
            .collect();
        assert!(routes.contains(&"/signin"));
        for route in routes {
            assert!(is_app_page(route), "{route} is missing from is_app_page");
        }
    }
}
