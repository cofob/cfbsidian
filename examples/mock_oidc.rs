//! An identity provider for development and tests. It signs in everybody at once as the account `owner`.
//! The key next to this file is public, so never use this program for anything else.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Form, Json, Router,
    extract::{Query, State},
    response::Redirect,
    routing::{get, post},
};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use openidconnect::{
    EmptyAdditionalClaims, JsonWebKeyId, Nonce, PrivateSigningKey, StandardClaims, SubjectIdentifier,
    core::{CoreIdToken, CoreIdTokenClaims, CoreJsonWebKeySet, CoreJwsSigningAlgorithm, CoreRsaPrivateSigningKey},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

type Fields = HashMap<String, String>;

struct Provider {
    issuer: String,
    key: CoreRsaPrivateSigningKey,
    /// The authorization request of each code.
    codes: Mutex<HashMap<String, Fields>>,
}

pub async fn serve(listener: TcpListener) {
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let id = Some(JsonWebKeyId::new("mock".into()));
    let key = CoreRsaPrivateSigningKey::from_pem(include_str!("mock_oidc.pem"), id).unwrap();
    let provider = Arc::new(Provider { issuer, key, codes: Mutex::default() });
    let router = Router::new()
        .route("/.well-known/openid-configuration", get(configuration))
        .route("/keys", get(keys))
        .route("/auth", get(authorize))
        .route("/token", post(token))
        .with_state(provider);
    axum::serve(listener, router).await.unwrap();
}

async fn configuration(State(provider): State<Arc<Provider>>) -> Json<Value> {
    let issuer = &provider.issuer;
    Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/auth"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/keys"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
    }))
}

async fn keys(State(provider): State<Arc<Provider>>) -> Json<CoreJsonWebKeySet> {
    Json(CoreJsonWebKeySet::new(vec![provider.key.as_verification_key()]))
}

async fn authorize(State(provider): State<Arc<Provider>>, Query(request): Query<Fields>) -> Redirect {
    let code = BASE64_URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>());
    let url = format!("{}?code={code}&state={}", request["redirect_uri"], request["state"]);
    provider.codes.lock().unwrap().insert(code, request);
    Redirect::to(&url)
}

async fn token(State(provider): State<Arc<Provider>>, Form(form): Form<Fields>) -> Json<Value> {
    let request = provider.codes.lock().unwrap().remove(&form["code"]).expect("the code is new");
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
    assert_eq!(challenge, request["code_challenge"]);
    let now = std::time::SystemTime::now();
    let claims = CoreIdTokenClaims::new(
        openidconnect::IssuerUrl::new(provider.issuer.clone()).unwrap(),
        vec![openidconnect::Audience::new(request["client_id"].clone())],
        (now + std::time::Duration::from_secs(300)).into(),
        now.into(),
        StandardClaims::new(SubjectIdentifier::new("owner".into())),
        EmptyAdditionalClaims {},
    )
    .set_nonce(Some(Nonce::new(request["nonce"].clone())));
    let algorithm = CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256;
    let token = CoreIdToken::new(claims, &provider.key, algorithm, None, None).unwrap();
    Json(json!({ "access_token": "unused", "token_type": "Bearer", "id_token": token }))
}

#[allow(dead_code, reason = "the tests use only `serve`")]
#[tokio::main]
async fn main() {
    let listener = TcpListener::bind("127.0.0.1:9000").await.unwrap();
    println!("CFBRELLO_OIDC_ISSUER=http://127.0.0.1:9000 CFBRELLO_OWNER_SUB=owner");
    serve(listener).await;
}
