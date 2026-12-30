//! Registration of clients: metadata documents (CIMD) and dynamic registration (DCR).

use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use super::OAuthError;
use crate::{
    app::App,
    config::is_loopback,
    db::{Statement, json_text, sql},
    error::{Error, Result, bad},
    fetch, secret,
};

/// Clients without an approval that can register in one hour.
const HOURLY_LIMIT: i64 = 60;
const MAX_DOCUMENT: usize = 64 * 1024;

#[derive(Deserialize)]
pub struct Client {
    pub id: String,
    pub name: String,
    #[serde(deserialize_with = "json_text")]
    pub redirect_uris: Vec<String>,
}

#[derive(Deserialize)]
pub struct Metadata {
    client_id: Option<String>,
    client_name: Option<String>,
    redirect_uris: Vec<String>,
}

impl Metadata {
    fn check(&self) -> Result<(), String> {
        if self.redirect_uris.is_empty() || self.redirect_uris.len() > 20 {
            return Err("The client needs from 1 to 20 redirect URIs".into());
        }
        match self.redirect_uris.iter().find(|uri| !is_redirect_uri(uri)) {
            Some(uri) => Err(format!("The redirect URI {uri} is not allowed")),
            None => Ok(()),
        }
    }

    fn name(&self, default: &str) -> String {
        let name = self.client_name.as_deref().unwrap_or_default();
        let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
        if name.trim().is_empty() { default.to_owned() } else { name.trim().to_owned() }
    }
}

/// HTTPS, HTTP to this computer, or the private scheme of an app.
fn is_redirect_uri(uri: &str) -> bool {
    let Ok(url) = Url::parse(uri) else { return false };
    uri.len() <= 2000
        && url.fragment().is_none()
        && match url.scheme() {
            "https" => true,
            "http" => is_loopback(&url),
            scheme => !matches!(scheme, "javascript" | "data" | "vbscript" | "file" | "blob" | "about" | "ws" | "wss"),
        }
}

/// Exact comparison, but the port of a loopback address can be different (RFC 8252, section 7.3).
pub fn matches(registered: &str, requested: &str) -> bool {
    if registered == requested {
        return true;
    }
    let (Ok(mut registered), Ok(mut requested)) = (Url::parse(registered), Url::parse(requested)) else {
        return false;
    };
    let loopback = |url: &Url| url.scheme() == "http" && is_loopback(url);
    if !loopback(&registered) || !loopback(&requested) {
        return false;
    }
    registered.set_port(None).is_ok() && requested.set_port(None).is_ok() && registered == requested
}

pub async fn register(
    State(app): State<App>,
    Json(metadata): Json<Metadata>,
) -> Result<(StatusCode, Json<Value>), OAuthError> {
    metadata.check().map_err(|error| OAuthError("invalid_redirect_uri", error))?;
    let id = secret::random();
    let name = metadata.name("Unknown client");
    let answer = json!({
        "client_id": id,
        "client_name": name,
        "redirect_uris": metadata.redirect_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    #[derive(Deserialize)]
    struct Recent {
        count: i64,
    }
    let recent = "SELECT count(*) AS count FROM oauth_client WHERE created_at > unixepoch() - 3600
        AND NOT EXISTS (SELECT 1 FROM oauth_grant WHERE client_id = oauth_client.id)";
    if app.db.one::<Recent>(sql!(recent)).await?.count >= HOURLY_LIMIT {
        return Err(OAuthError("server_error", "Too many clients registered in the last hour".into()));
    }
    app.db.run(save(&Client { id, name, redirect_uris: metadata.redirect_uris })).await?;
    Ok((StatusCode::CREATED, Json(answer)))
}

fn save(client: &Client) -> Statement {
    let uris = json!(client.redirect_uris).to_string();
    sql!(
        "INSERT INTO oauth_client (id, name, redirect_uris) VALUES (?, ?, ?)
         ON CONFLICT DO UPDATE SET name = excluded.name, redirect_uris = excluded.redirect_uris",
        client.id,
        client.name,
        uris
    )
}

/// Finds a client. An ID that is a URL is the address of its metadata document.
pub async fn find(app: &App, id: String) -> Result<Client> {
    if id.starts_with("https://") {
        let url = Url::parse(&id).map_err(|_| Error::BadRequest("The client ID is not a valid URL".into()))?;
        let document = fetch::document(&app.http, &url, MAX_DOCUMENT).await?;
        let client = from_document(&id, &url, &document)?;
        app.db.run(save(&client)).await?;
        return Ok(client);
    }
    let client = app.db.optional(sql!("SELECT id, name, redirect_uris FROM oauth_client WHERE id = ?", id)).await?;
    client.ok_or_else(|| Error::BadRequest("The client is not registered".into()))
}

fn from_document(id: &str, url: &Url, document: &[u8]) -> Result<Client> {
    // The host says who the client is, so the page of the approval shows it next to the name.
    if url.path() == "/" || url.fragment().is_some() {
        return bad("The client ID must be a URL with a path");
    }
    let Ok(metadata) = serde_json::from_slice::<Metadata>(document) else {
        return bad("The client metadata document is not valid");
    };
    if metadata.client_id.as_deref() != Some(id) {
        return bad("The client metadata document is for another client");
    }
    metadata.check().map_err(Error::BadRequest)?;
    let name = metadata.name(url.host_str().unwrap_or_default());
    Ok(Client { id: id.to_owned(), name, redirect_uris: metadata.redirect_uris })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_ports_are_ignored() {
        assert!(matches("http://localhost/callback", "http://localhost:3118/callback"));
        assert!(matches("http://127.0.0.1:1/callback", "http://127.0.0.1:2/callback"));
        assert!(!matches("http://localhost/callback", "http://localhost:3118/other"));
        assert!(!matches("http://localhost/callback", "http://127.0.0.1/callback"));
        assert!(!matches("https://a.example/cb", "https://a.example:8443/cb"));
        assert!(!matches("http://localhost/callback", "http://localhost@evil.example/callback"));
    }

    #[test]
    fn dangerous_redirect_uris_are_refused() {
        for uri in ["https://claude.ai/cb", "http://localhost:1/cb", "cursor://anysphere.cursor/cb"] {
            assert!(is_redirect_uri(uri), "{uri}");
        }
        for uri in ["http://example.com/cb", "javascript:alert(1)", "data:text/html,x", "https://a.b/#x", "x"] {
            assert!(!is_redirect_uri(uri), "{uri}");
        }
    }

    #[test]
    fn documents_must_name_their_own_address() {
        let id = "https://app.example/client.json";
        let parse = |id: &str, body: Value| from_document(id, &id.parse().unwrap(), body.to_string().as_bytes());
        let uris = json!(["https://app.example/cb"]);
        let client = parse(id, json!({ "client_id": id, "redirect_uris": uris })).unwrap();
        assert_eq!(client.name, "app.example");
        assert!(parse(id, json!({ "client_id": "https://b.example/x", "redirect_uris": uris })).is_err());
        assert!(parse(id, json!({ "redirect_uris": uris })).is_err());
        assert!(parse(id, json!({ "client_id": id, "redirect_uris": [] })).is_err());
        assert!(
            parse("https://app.example/", json!({ "client_id": "https://app.example/", "redirect_uris": uris }))
                .is_err()
        );
    }
}
