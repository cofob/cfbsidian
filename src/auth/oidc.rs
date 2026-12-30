use anyhow::{Context, anyhow};
use axum::{
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
};
use http::{HeaderMap, header};
use openidconnect::{
    AuthenticationFlow, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointMaybeSet, EndpointNotSet,
    EndpointSet, HttpRequest, HttpResponse, IssuerUrl, Nonce, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl,
    TokenResponse,
    core::{CoreClient, CoreProviderMetadata, CoreResponseType},
};
use serde::Deserialize;

use super::session;
use crate::{
    app::App,
    db::sql,
    error::{Result, bad},
    pages, secret,
};

const LOGIN_SECONDS: i64 = 10 * 60;

type Client =
    CoreClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointMaybeSet, EndpointMaybeSet>;

#[derive(Debug, thiserror::Error)]
#[error("{0:#}")]
struct HttpError(anyhow::Error);

async fn send(app: App, request: HttpRequest) -> Result<HttpResponse, HttpError> {
    app.http.send(request).await.map_err(HttpError)
}

/// Reads the metadata of the provider at each sign-in, so that the provider can also start later.
async fn client(app: &App) -> anyhow::Result<Client> {
    let http = |request| send(app.clone(), request);
    let metadata = CoreProviderMetadata::discover_async(IssuerUrl::new(app.config.oidc_issuer.clone())?, &http)
        .await
        .map_err(|error| anyhow!("cannot read the OpenID configuration: {error:?}"))?;
    let secret = app.config.oidc_client_secret.clone().map(ClientSecret::new);
    let redirect = RedirectUrl::new(format!("{}/auth/callback", app.config.origin()))?;
    Ok(CoreClient::from_provider_metadata(metadata, ClientId::new(app.config.oidc_client_id.clone()), secret)
        .set_redirect_uri(redirect))
}

#[derive(Deserialize)]
pub struct LoginQuery {
    return_to: Option<String>,
}

pub async fn login(State(app): State<App>, Query(query): Query<LoginQuery>) -> Result<Response> {
    let return_to = local_path(&app, query.return_to.as_deref().unwrap_or("/"));
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, state, nonce) = client(&app)
        .await?
        .authorize_url(
            AuthenticationFlow::<CoreResponseType>::AuthorizationCode,
            || CsrfToken::new(secret::random()),
            Nonce::new_random,
        )
        .set_pkce_challenge(challenge)
        .url();
    let hash = secret::hash(state.secret());
    let insert = "INSERT INTO login_flow (hash, nonce, verifier, return_to, expires_at)
        VALUES (?, ?, ?, ?, unixepoch() + ?)";
    app.db.run(sql!(insert, hash, nonce.secret(), verifier.secret(), return_to, LOGIN_SECONDS)).await?;
    // The cookie connects the sign-in to this browser.
    let cookie = session::set_cookie(&app, "login", state.secret(), LOGIN_SECONDS);
    Ok(([(header::SET_COOKIE, cookie)], Redirect::to(url.as_str())).into_response())
}

/// Returns the path and query of an address of this site, and `/` for all others.
fn local_path(app: &App, value: &str) -> String {
    match app.config.public_url.join(value) {
        Ok(url) if value.starts_with('/') && url.origin() == app.config.public_url.origin() => {
            url[url::Position::BeforePath..].to_owned()
        }
        _ => "/".into(),
    }
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct Flow {
    nonce: String,
    verifier: String,
    return_to: String,
}

pub async fn callback(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Result<Response> {
    let state = query.state.unwrap_or_default();
    if state.is_empty() || session::cookie(&app, &headers, "login") != Some(&state) {
        return bad("This sign-in is not valid in this browser. Open the site and sign in again.");
    }
    let hash = secret::hash(&state);
    let delete =
        "DELETE FROM login_flow WHERE hash = ? AND expires_at > unixepoch() RETURNING nonce, verifier, return_to";
    let Some(flow) = app.db.optional::<Flow>(sql!(delete, hash)).await? else {
        return bad("This sign-in is too old. Open the site and sign in again.");
    };
    let Some(code) = query.code else {
        let error = query.error_description.or(query.error).unwrap_or_default();
        return bad(format!("The identity provider refused the sign-in: {error}"));
    };
    let subject = subject(&app, code, flow.verifier, flow.nonce).await?;
    if app.config.owner_sub.as_deref() != Some(&subject) {
        return Ok(pages::not_owner(&subject));
    }
    let mut response = Redirect::to(&flow.return_to).into_response();
    response.headers_mut().append(header::SET_COOKIE, session::start(&app).await?);
    response.headers_mut().append(header::SET_COOKIE, session::set_cookie(&app, "login", "", 0));
    Ok(response)
}

/// Exchanges the code and returns the `sub` claim of the checked ID token.
async fn subject(app: &App, code: String, verifier: String, nonce: String) -> anyhow::Result<String> {
    let http = |request| send(app.clone(), request);
    let client = client(app).await?;
    let tokens = client
        .exchange_code(AuthorizationCode::new(code))?
        .set_pkce_verifier(PkceCodeVerifier::new(verifier))
        .request_async(&http)
        .await
        .map_err(|error| anyhow!("cannot exchange the code: {error:?}"))?;
    let token = tokens.id_token().context("the provider sent no ID token")?;
    let claims = token.claims(&client.id_token_verifier(), &Nonce::new(nonce))?;
    Ok(claims.subject().to_string())
}
