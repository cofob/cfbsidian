use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use http::{HeaderMap, HeaderValue, Method, header};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;

use crate::{
    app::App,
    db::{Statement, sql},
    error::{Error, Result},
    pages, secret,
};

const LIFETIME: i64 = 30 * 24 * 60 * 60;
const DAY: i64 = 24 * 60 * 60;

/// Browsers accept `__Host-` cookies only over HTTPS, so local development has no prefix.
pub fn cookie_name(app: &App, name: &str) -> String {
    let secure = app.config.public_url.scheme() == "https";
    format!("{}cfbsidian-{name}", if secure { "__Host-" } else { "" })
}

pub fn set_cookie(app: &App, name: &str, value: &str, max_age: i64) -> HeaderValue {
    let secure = if app.config.public_url.scheme() == "https" { "; Secure" } else { "" };
    let name = cookie_name(app, name);
    HeaderValue::from_str(&format!("{name}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}"))
        .expect("cookie values are base64url")
}

pub fn cookie<'a>(app: &App, headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let name = cookie_name(app, name);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// Creates a session and returns its cookie.
pub async fn start(app: &App) -> Result<HeaderValue> {
    let token = secret::random();
    let hash = secret::hash(&token);
    app.db.run(sql!("INSERT INTO session (hash, expires_at) VALUES (?, unixepoch() + ?)", hash, LIFETIME)).await?;
    Ok(set_cookie(app, "session", &token, LIFETIME))
}

#[derive(Deserialize)]
struct Session {
    /// Seconds until the session ends.
    rest: i64,
}

async fn find(app: &App, headers: &HeaderMap) -> Result<Option<Session>> {
    let Some(token) = cookie(app, headers, "session") else { return Ok(None) };
    let query = "SELECT expires_at - unixepoch() AS rest FROM session WHERE hash = ? AND expires_at > unixepoch()";
    app.db.optional(sql!(query, secret::hash(token))).await
}

pub async fn is_owner(app: &App, headers: &HeaderMap) -> Result<bool> {
    Ok(find(app, headers).await?.is_some())
}

/// Lets only the owner in. Changes must also come from a page of this site.
pub async fn require_owner(State(app): State<App>, request: Request, next: Next) -> Result<Response> {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        check_origin(&app, request.headers())?;
    }
    let Some(session) = find(&app, request.headers()).await? else {
        if request.method() != Method::GET {
            return Err(Error::Unauthorized);
        }
        let here = request.uri().path_and_query().map_or("/", |path| path.as_str());
        return Ok(login(here));
    };
    let token = cookie(&app, request.headers(), "session").unwrap_or_default().to_owned();
    let mut response = next.run(request).await;
    // Once a day, the 30 days start again.
    if session.rest < LIFETIME - DAY {
        app.db.run(extend(&token)).await?;
        response.headers_mut().append(header::SET_COOKIE, set_cookie(&app, "session", &token, LIFETIME));
    }
    Ok(response)
}

/// Sends the browser to the sign-in and back.
pub fn login(return_to: &str) -> Response {
    let return_to = utf8_percent_encode(return_to, NON_ALPHANUMERIC);
    Redirect::to(&format!("/auth/login?return_to={return_to}")).into_response()
}

fn extend(token: &str) -> Statement {
    sql!("UPDATE session SET expires_at = unixepoch() + ? WHERE hash = ?", LIFETIME, secret::hash(token))
}

fn check_origin(app: &App, headers: &HeaderMap) -> Result<()> {
    match headers.get(header::ORIGIN) {
        Some(origin) if origin.as_bytes() == app.config.origin().as_bytes() => Ok(()),
        _ => Err(Error::Forbidden("The request does not come from this site")),
    }
}

pub async fn logout(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    check_origin(&app, &headers)?;
    if let Some(token) = cookie(&app, &headers, "session") {
        app.db.run(sql!("DELETE FROM session WHERE hash = ?", secret::hash(token))).await?;
    }
    Ok(([(header::SET_COOKIE, set_cookie(&app, "session", "", 0))], pages::signed_out()).into_response())
}
