//! An MCP server for an Obsidian vault that Remotely Save keeps in an encrypted bucket.

pub mod app;
mod auth;
pub mod bucket;
pub mod config;
pub mod crypt;
mod database;
mod db;
mod edit;
pub mod error;
mod fetch;
mod files;
mod http;
mod index;
mod links;
mod markdown;
mod mcp;
mod oauth;
mod pages;
mod path;
mod publish;
mod remotely_save;
mod search;
mod secret;
pub mod setup;
mod updates;
mod vault;

use std::time::Duration;

use ::http::{HeaderValue, header};
use axum::{Router, extract::DefaultBodyLimit, routing::get};
use tower_http::{set_header::SetResponseHeaderLayer, trace::TraceLayer};

use app::App;

/// The pages have no scripts, so scripts are not allowed.
const CSP: &str = "default-src 'none'; style-src 'self'; font-src 'self'; img-src 'self' data:; base-uri 'none'; \
frame-ancestors 'none'";

/// Tools read the bucket when they need it. This only keeps the index from getting too old.
const SCHEDULE: Duration = Duration::from_secs(6 * 60 * 60);

pub fn router(app: App) -> Router {
    let header = |name, value| SetResponseHeaderLayer::if_not_present(name, HeaderValue::from_static(value));
    let tickets = get(files::download).put(files::upload).layer(DefaultBodyLimit::disable());
    Router::new()
        .merge(pages::router(&app))
        .merge(auth::router())
        .merge(oauth::router())
        .merge(mcp::router(&app))
        .route("/t/{token}", tickets)
        .route("/healthz", get(|| async { "ok" }))
        .with_state(app)
        .layer(header(header::CONTENT_SECURITY_POLICY, CSP))
        .layer(header(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(header(header::REFERRER_POLICY, "same-origin"))
        .layer(TraceLayer::new_for_http().make_span_with(|request: &axum::extract::Request| {
            // Links contain secrets, so the log has only the first part of a path.
            let path = request.uri().path().split('/').nth(1).unwrap_or_default();
            tracing::debug_span!("request", method = %request.method(), path)
        }))
}

/// Keeps the index and the database in order until the program ends.
pub async fn work(app: App) {
    let mut interval = tokio::time::interval(SCHEDULE);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if let Err(error) = app.sync().await {
            tracing::warn!("cannot read the bucket: {error:?}");
        }
        if let Err(error) = app.clean_up().await {
            tracing::warn!("clean-up failed: {error:?}");
        }
    }
}

/// All HTTPS clients of the program need this first.
pub fn set_up_tls() {
    // The other provider needs a C toolchain that is hard to use for musl.
    #[expect(deprecated, reason = "it has no post-quantum algorithms, which is not a problem here")]
    let provider = rustls::crypto::ring::default_provider();
    // Fails only if a provider is there already, which is fine.
    let _ = provider.install_default();
}
