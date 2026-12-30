//! Links that download one file or upload one new file without a sign-in.

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use http::{HeaderValue, header};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    app::App,
    db::sql,
    error::{Error, Result},
    path::file_name,
    secret,
};

const TICKET_SECONDS: i64 = 10 * 60;
pub const MAX_UPLOAD: usize = 50 * 1024 * 1024;

#[derive(Deserialize)]
struct Ticket {
    path: String,
    actor: String,
}

pub async fn link(app: &App, path: &str, upload: bool, actor: &str) -> Result<String> {
    let token = secret::random();
    let insert = "INSERT INTO ticket (hash, path, upload, actor, expires_at) VALUES (?, ?, ?, ?, unixepoch() + ?)";
    app.db.run(sql!(insert, secret::hash(&token), path, upload, actor, TICKET_SECONDS)).await?;
    Ok(format!("{}/t/{token}", app.config.origin()))
}

pub fn mime(path: &str) -> String {
    mime_guess::from_path(path).first_raw().unwrap_or("application/octet-stream").to_owned()
}

pub async fn download(State(app): State<App>, Path(token): Path<String>) -> Result<Response> {
    let query = "SELECT path, actor FROM ticket WHERE hash = ? AND NOT upload AND expires_at > unixepoch()";
    let ticket: Ticket = app.db.one(sql!(query, secret::hash(&token))).await?;
    let content = app.bucket.stream(&ticket.path).await?.ok_or(Error::NotFound)?;
    let name = utf8_percent_encode(file_name(&ticket.path), NON_ALPHANUMERIC);
    let mut response = Body::from_stream(content).into_response();
    let headers = response.headers_mut();
    let mime = HeaderValue::from_str(&mime(&ticket.path)).expect("the type is ASCII");
    headers.insert(header::CONTENT_TYPE, mime);
    // The files are from other people too, so a browser must not run them.
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename*=UTF-8''{name}")).expect("the name is percent-encoded"),
    );
    Ok(response)
}

pub async fn upload(State(app): State<App>, Path(token): Path<String>, body: Body) -> Result<Json<Value>> {
    let delete = "DELETE FROM ticket WHERE hash = ? AND upload AND expires_at > unixepoch() RETURNING path, actor";
    let ticket: Ticket = app.db.one(sql!(delete, secret::hash(&token))).await?;
    let content = to_bytes(body, MAX_UPLOAD).await.map_err(|_| Error::TooLarge)?;
    let entry = app.create(&ticket.path, &ticket.actor, &content).await?;
    Ok(Json(json!({ "path": entry.path, "size": entry.size })))
}
