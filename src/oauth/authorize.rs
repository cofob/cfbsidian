//! The authorization endpoint, and the approval by the owner.

use axum::{
    Form,
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect, Response},
};
use http::{HeaderMap, Uri};
use serde::Deserialize;
use url::Url;

use super::{Rights, clients};
use crate::{
    app::App,
    auth,
    config::is_loopback,
    db::sql,
    error::{Result, bad},
    secret,
};

const REQUEST_SECONDS: i64 = 10 * 60;
const CODE_SECONDS: i64 = 60;

#[derive(Deserialize)]
pub struct AuthorizeQuery {
    client_id: String,
    redirect_uri: Option<String>,
    response_type: Option<String>,
    state: Option<String>,
    scope: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    resource: Option<String>,
}

/// Only the owner gets past the first lines, so nobody else can start requests to other servers.
pub async fn authorize(
    State(app): State<App>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<AuthorizeQuery>,
) -> Result<Response> {
    if !auth::is_owner(&app, &headers).await? {
        return Ok(auth::login(uri.path_and_query().map_or("/", |path| path.as_str())));
    }
    let client = clients::find(&app, query.client_id.clone()).await?;
    let redirect_uri = match &query.redirect_uri {
        Some(uri) if client.redirect_uris.iter().any(|known| clients::matches(known, uri)) => uri.clone(),
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        // Without a known address there is no safe place for the error.
        _ => return bad("The redirect URI does not belong to this client"),
    };
    let request = match check(&app, &query) {
        Ok((challenge, scope)) => (challenge, scope),
        Err((error, description)) => {
            let fields = [("error", error), ("error_description", description)];
            let url = answer_url(&app, &redirect_uri, query.state.as_deref(), &fields)?;
            return Ok(Redirect::to(&url).into_response());
        }
    };
    let (challenge, scope) = (request.0.to_owned(), request.1);
    let id = secret::random();
    let page = format!("/consent/{id}");
    let insert = "INSERT INTO oauth_request (id, client_id, redirect_uri, state, scope, challenge, expires_at)
        VALUES (?, ?, ?, ?, ?, ?, unixepoch() + ?)";
    app.db.run(sql!(insert, id, client.id, redirect_uri, query.state, scope, challenge, REQUEST_SECONDS)).await?;
    Ok(Redirect::to(&page).into_response())
}

/// Returns the PKCE challenge and the scope.
fn check<'a>(app: &App, query: &'a AuthorizeQuery) -> Result<(&'a str, String), (&'static str, &'static str)> {
    if query.response_type.as_deref() != Some("code") {
        return Err(("unsupported_response_type", "Only the response type code is supported"));
    }
    let challenge = query.code_challenge.as_deref().filter(|challenge| challenge.len() == 43);
    let (Some(challenge), Some("S256")) = (challenge, query.code_challenge_method.as_deref()) else {
        return Err(("invalid_request", "PKCE with S256 is required"));
    };
    if !is_our_resource(app, query.resource.as_deref()) {
        return Err(("invalid_target", "The resource is not this MCP server"));
    }
    let scope = query.scope.as_deref().unwrap_or_default();
    let asked = Rights::new(scope);
    // Clients that ask for nothing want everything. The owner decides later.
    let write = asked.write || !scope.split_whitespace().any(|scope| scope == "read");
    Ok((challenge, Rights { write, ..asked }.scope()))
}

/// Old clients send no resource. Tokens of this server work only for this server.
pub fn is_our_resource(app: &App, resource: Option<&str>) -> bool {
    let Some(resource) = resource else { return true };
    let resource = resource.trim_end_matches('/');
    resource == app.config.mcp_url() || resource == app.config.origin()
}

/// Adds the fields of an answer, the state, and the issuer (RFC 9207) to a redirect URI.
fn answer_url(app: &App, redirect_uri: &str, state: Option<&str>, fields: &[(&str, &str)]) -> Result<String> {
    let mut url = Url::parse(redirect_uri)?;
    url.query_pairs_mut()
        .extend_pairs(fields)
        .extend_pairs(state.map(|state| ("state", state)))
        .append_pair("iss", &app.config.origin());
    Ok(url.into())
}

/// What the owner must know before the approval.
pub struct Consent {
    pub client: String,
    /// The host that published the metadata of the client. None for a client that registered itself.
    pub verified_host: Option<String>,
    pub redirect_to: String,
    /// The answer goes to a program on the computer of the browser.
    pub loopback: bool,
    /// What the owner can allow.
    pub rights: Rights,
}

pub async fn consent(app: &App, id: &str) -> Result<Consent> {
    #[derive(Deserialize)]
    struct Asked {
        client_id: String,
        name: String,
        redirect_uri: String,
        scope: String,
    }
    let query = "SELECT client_id, name, redirect_uri, scope FROM oauth_request JOIN oauth_client c ON c.id = client_id
        WHERE oauth_request.id = ? AND expires_at > unixepoch()";
    let Some(asked) = app.db.optional::<Asked>(sql!(query, id)).await? else { return too_old() };
    let redirect = Url::parse(&asked.redirect_uri)?;
    let host = |url: &Url| url.host_str().map(str::to_owned);
    Ok(Consent {
        client: asked.name,
        verified_host: Url::parse(&asked.client_id).ok().as_ref().and_then(host),
        redirect_to: host(&redirect)
            .filter(|_| redirect.scheme().starts_with("http"))
            .unwrap_or(format!("{}:", redirect.scheme())),
        loopback: is_loopback(&redirect),
        rights: offered(app, &asked.scope),
    })
}

/// Old clients do not know the right to publish, so the page shows it to the owner in any case.
fn offered(app: &App, scope: &str) -> Rights {
    Rights { publish: true, ..Rights::new(scope) }.and(Rights::possible(app))
}

fn too_old<T>() -> Result<T> {
    bad("This request is too old, or it is already answered. Start the connection again.")
}

#[derive(Deserialize)]
pub struct Decision {
    allow: bool,
    /// The owner can give less than the client asks for. A checkbox that is off sends nothing.
    write: Option<String>,
    publish: Option<String>,
}

pub async fn decide(
    State(app): State<App>,
    Path(id): Path<String>,
    Form(decision): Form<Decision>,
) -> Result<Redirect> {
    let code = secret::random();
    let hash = secret::hash(&code);
    #[derive(Deserialize)]
    struct Request {
        client_id: String,
        redirect_uri: String,
        state: Option<String>,
        scope: String,
        challenge: String,
    }
    let delete = "DELETE FROM oauth_request WHERE id = ? AND expires_at > unixepoch()
        RETURNING client_id, redirect_uri, state, scope, challenge";
    let Some(request) = app.db.optional::<Request>(sql!(delete, id)).await? else { return too_old() };
    if decision.allow {
        let allowed = Rights { write: decision.write.is_some(), publish: decision.publish.is_some() };
        let scope = allowed.and(offered(&app, &request.scope)).scope();
        let code = "INSERT INTO oauth_code (hash, grant_id, redirect_uri, challenge, expires_at)
            VALUES (?, last_insert_rowid(), ?, ?, unixepoch() + ?)";
        app.db
            .batch(vec![
                sql!("INSERT INTO oauth_grant (client_id, scope) VALUES (?, ?)", request.client_id, scope),
                sql!(code, hash, request.redirect_uri, request.challenge, CODE_SECONDS),
            ])
            .await?;
    }
    let field = if decision.allow { ("code", code.as_str()) } else { ("error", "access_denied") };
    Ok(Redirect::to(&answer_url(&app, &request.redirect_uri, request.state.as_deref(), &[field])?))
}

#[derive(Deserialize)]
pub struct Connection {
    pub id: i64,
    pub client: String,
    pub scope: String,
    /// Unix seconds.
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

pub async fn connections(app: &App) -> Result<Vec<Connection>> {
    let query = "SELECT g.id, c.name AS client, g.scope, g.created_at, g.last_used_at
        FROM oauth_grant g JOIN oauth_client c ON c.id = g.client_id ORDER BY g.id DESC";
    app.db.all(sql!(query)).await
}

pub async fn disconnect(State(app): State<App>, Path(id): Path<i64>) -> Result<Redirect> {
    app.db.run(sql!("DELETE FROM oauth_grant WHERE id = ?", id)).await?;
    Ok(Redirect::to("/"))
}
