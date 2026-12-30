use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};
use http::{HeaderMap, StatusCode, header};
use serde::Deserialize;

use super::Rights;
use crate::{
    app::App,
    db::{flag, sql},
    error::Result,
    secret,
};

/// The approval behind a request of an MCP client.
#[derive(Clone, Debug)]
pub struct Access {
    /// The connection.
    pub grant: i64,
    /// `mcp:<client>`, for the history.
    pub actor: String,
    pub rights: Rights,
}

/// Lets in only requests with an access token.
pub async fn require_token(State(app): State<App>, mut request: Request, next: Next) -> Result<Response> {
    let token = bearer(request.headers()).map(secret::hash);
    let access = match &token {
        Some(hash) => access(&app, hash).await?,
        None => None,
    };
    let Some(access) = access else {
        let error = if token.is_some() { r#"error="invalid_token", "# } else { "" };
        return Ok(challenge(&app, StatusCode::UNAUTHORIZED, error));
    };
    // The header is in requests since 2026-07-28. Tools check the scope again for older clients.
    if is_forbidden_call(request.headers(), access.rights) {
        return Ok(challenge(&app, StatusCode::FORBIDDEN, r#"error="insufficient_scope", "#));
    }
    request.extensions_mut().insert(access);
    Ok(next.run(request).await)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

fn is_forbidden_call(headers: &HeaderMap, rights: Rights) -> bool {
    let is = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    is("mcp-method") == Some("tools/call") && is("mcp-name").is_some_and(|name| !crate::mcp::is_allowed(name, rights))
}

/// Tells the client where it gets a token, and for which scopes.
fn challenge(app: &App, status: StatusCode, error: &str) -> Response {
    let origin = app.config.origin();
    let scope = Rights::possible(app).scope();
    let value = format!(
        r#"Bearer {error}scope="{scope}", resource_metadata="{origin}/.well-known/oauth-protected-resource/mcp""#
    );
    (status, [(header::WWW_AUTHENTICATE, value)]).into_response()
}

#[derive(Deserialize)]
struct Found {
    id: i64,
    name: String,
    scope: String,
    /// The time of the last use changes at most once a minute.
    #[serde(deserialize_with = "flag")]
    stale: bool,
}

async fn access(app: &App, hash: &str) -> Result<Option<Access>> {
    let query = "SELECT g.id, c.name, g.scope, coalesce(g.last_used_at, 0) < unixepoch() - 60 AS stale
        FROM oauth_token t JOIN oauth_grant g ON g.id = t.grant_id JOIN oauth_client c ON c.id = g.client_id
        WHERE t.hash = ? AND NOT t.refresh AND t.expires_at > unixepoch()";
    let Some(found) = app.db.optional::<Found>(sql!(query, hash)).await? else { return Ok(None) };
    if found.stale {
        app.db.run(sql!("UPDATE oauth_grant SET last_used_at = unixepoch() WHERE id = ?", found.id)).await?;
    }
    let actor = format!("mcp:{}", found.name);
    Ok(Some(Access { grant: found.id, actor, rights: Rights::new(&found.scope).and(Rights::possible(app)) }))
}
