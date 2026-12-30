use axum::{Form, Json, extract::State};
use http::{StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{OAuthError, authorize::is_our_resource, clients};
use crate::{
    app::App,
    db::{Db, flag, sql},
    error::Result,
    secret,
};

const ACCESS_SECONDS: i64 = 60 * 60;
const REFRESH_SECONDS: i64 = 90 * 24 * 60 * 60;

#[derive(Deserialize)]
pub struct TokenForm {
    grant_type: String,
    client_id: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
}

type Answer = ([(header::HeaderName, &'static str); 1], Json<Value>);

pub async fn token(State(app): State<App>, Form(form): Form<TokenForm>) -> Result<Answer, OAuthError> {
    if !is_our_resource(&app, form.resource.as_deref()) {
        return Err(OAuthError("invalid_target", "The resource is not this MCP server".into()));
    }
    let grant = match form.grant_type.as_str() {
        "authorization_code" => use_code(&app.db, &form).await?,
        "refresh_token" => use_refresh_token(&app.db, &form).await?,
        _ => return Err(OAuthError("unsupported_grant_type", "This grant type is not supported".into())),
    };
    let Some(grant) = grant else {
        return Err(OAuthError("invalid_grant", "The code or the token is not valid".into()));
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(issue(&app.db, grant).await?)))
}

struct Grant {
    id: i64,
    scope: String,
}

#[derive(Deserialize)]
struct Code {
    grant_id: i64,
    redirect_uri: String,
    challenge: String,
    client_id: String,
    scope: String,
    #[serde(deserialize_with = "flag")]
    used: bool,
}

async fn use_code(db: &Db, form: &TokenForm) -> Result<Option<Grant>> {
    let (Some(code), Some(verifier)) = (&form.code, &form.code_verifier) else { return Ok(None) };
    let hash = secret::hash(code);
    let query = "SELECT grant_id, redirect_uri, challenge, used, client_id, scope
        FROM oauth_code JOIN oauth_grant g ON g.id = grant_id WHERE hash = ? AND expires_at > unixepoch()";
    let Some(code) = db.optional::<Code>(sql!(query, hash)).await? else { return Ok(None) };
    let same_redirect = form.redirect_uri.as_deref().is_none_or(|uri| clients::matches(&code.redirect_uri, uri));
    let valid = secret::challenge(verifier) == code.challenge && same_redirect;
    if !code.used && (!valid || form.client_id.as_deref() != Some(&code.client_id)) {
        return Ok(None);
    }
    use_once(db, "oauth_code", &hash, Grant { id: code.grant_id, scope: code.scope }).await
}

#[derive(Deserialize)]
struct RefreshToken {
    grant_id: i64,
    client_id: String,
    scope: String,
    #[serde(deserialize_with = "flag")]
    used: bool,
}

async fn use_refresh_token(db: &Db, form: &TokenForm) -> Result<Option<Grant>> {
    let Some(token) = &form.refresh_token else { return Ok(None) };
    let hash = secret::hash(token);
    let query = "SELECT grant_id, used, client_id, scope FROM oauth_token JOIN oauth_grant g ON g.id = grant_id
        WHERE hash = ? AND refresh AND expires_at > unixepoch()";
    let Some(token) = db.optional::<RefreshToken>(sql!(query, hash)).await? else { return Ok(None) };
    if !token.used && form.client_id.as_deref() != Some(&token.client_id) {
        return Ok(None);
    }
    use_once(db, "oauth_token", &hash, Grant { id: token.grant_id, scope: token.scope }).await
}

/// Codes and refresh tokens work one time. The second use shows that another person has them too, so it revokes
/// the whole grant. Of two uses at the same moment, the database lets only one through.
async fn use_once(db: &Db, table: &str, hash: &str, grant: Grant) -> Result<Option<Grant>> {
    #[derive(Deserialize)]
    struct Used {}
    let update = format!("UPDATE {table} SET used = 1 WHERE hash = ? AND NOT used RETURNING 1 AS used");
    if db.optional::<Used>(sql!(update, hash)).await?.is_some() {
        return Ok(Some(grant));
    }
    db.run(sql!("DELETE FROM oauth_grant WHERE id = ?", grant.id)).await?;
    Ok(None)
}

async fn issue(db: &Db, grant: Grant) -> Result<Value> {
    let (access, refresh) = (secret::random(), secret::random());
    let insert = |token: &str, is_refresh: bool, seconds: i64| {
        sql!(
            "INSERT INTO oauth_token (hash, grant_id, refresh, expires_at) VALUES (?, ?, ?, unixepoch() + ?)",
            secret::hash(token),
            grant.id,
            is_refresh,
            seconds
        )
    };
    db.batch(vec![insert(&access, false, ACCESS_SECONDS), insert(&refresh, true, REFRESH_SECONDS)]).await?;
    Ok(json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": ACCESS_SECONDS,
        "refresh_token": refresh,
        "scope": grant.scope,
    }))
}

#[derive(Deserialize)]
pub struct RevokeForm {
    token: String,
}

/// Revokes the whole grant. An unknown token is also a success (RFC 7009).
pub async fn revoke(State(app): State<App>, Form(form): Form<RevokeForm>) -> Result<StatusCode> {
    let delete = "DELETE FROM oauth_grant WHERE id = (SELECT grant_id FROM oauth_token WHERE hash = ?)";
    app.db.run(sql!(delete, secret::hash(&form.token))).await?;
    Ok(StatusCode::OK)
}
