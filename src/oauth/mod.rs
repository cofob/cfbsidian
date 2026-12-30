//! An OAuth 2.1 authorization server for MCP clients. The owner approves each client in the browser.

mod authorize;
mod bearer;
mod clients;
mod token;

use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use http::StatusCode;
use serde_json::{Value, json};
use tower_http::cors::CorsLayer;

use crate::app::App;

pub use authorize::{Connection, Consent, connections, consent, decide, disconnect};
pub use bearer::{Access, require_token};

pub const READ: &str = "read";
pub const READ_WRITE: &str = "read write";

pub fn router() -> Router<App> {
    // These endpoints use no cookies, so pages of other sites can call them.
    let public = Router::new()
        .route("/.well-known/oauth-protected-resource", get(resource_metadata))
        .route("/.well-known/oauth-protected-resource/mcp", get(resource_metadata))
        .route("/.well-known/oauth-authorization-server", get(server_metadata))
        .route("/oauth/register", post(clients::register))
        .route("/oauth/token", post(token::token))
        .route("/oauth/revoke", post(token::revoke))
        .route_layer(CorsLayer::permissive());
    public.route("/oauth/authorize", get(authorize::authorize))
}

async fn resource_metadata(State(app): State<App>) -> Json<Value> {
    Json(json!({
        "resource": app.config.mcp_url(),
        "resource_name": "cfbsidian",
        "authorization_servers": [app.config.origin()],
        "scopes_supported": ["read", "write"],
        "bearer_methods_supported": ["header"],
    }))
}

async fn server_metadata(State(app): State<App>) -> Json<Value> {
    let origin = app.config.origin();
    Json(json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "revocation_endpoint": format!("{origin}/oauth/revoke"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["read", "write"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true,
    }))
}

/// An error in the format of RFC 6749.
struct OAuthError(&'static str, String);

impl IntoResponse for OAuthError {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, Json(json!({ "error": self.0, "error_description": self.1 }))).into_response()
    }
}

impl From<crate::error::Error> for OAuthError {
    fn from(error: crate::error::Error) -> Self {
        if let crate::error::Error::Internal(error) = &error {
            tracing::error!("{error:#}");
        }
        Self("server_error", error.to_string())
    }
}
