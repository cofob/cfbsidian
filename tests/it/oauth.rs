use reqwest::{Method, Response, StatusCode, header};
use serde_json::{Value, json};
use url::Url;

use crate::{Service, json, location};

const REDIRECT: &str = "http://localhost:4321/callback";
const VERIFIER: &str = "a-verifier-that-is-long-enough-for-the-specification";
/// base64url(sha256(VERIFIER))
fn challenge() -> String {
    use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER))
}

impl Service {
    async fn register(&self) -> String {
        let body = json!({ "client_name": "Test", "redirect_uris": ["http://localhost/callback"] });
        let answer = self.http.post(format!("{}/oauth/register", self.url)).json(&body).send().await.unwrap();
        assert_eq!(answer.status(), StatusCode::CREATED);
        json(answer).await["client_id"].as_str().unwrap().to_owned()
    }

    async fn authorize(&self, client: &str, changes: &[(&str, &str)]) -> Response {
        let (challenge, resource) = (challenge(), format!("{}/mcp", self.url));
        let mut fields = vec![
            ("response_type", "code"),
            ("client_id", client),
            ("redirect_uri", REDIRECT),
            ("state", "s"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("resource", &resource),
        ];
        fields.retain(|(name, _)| !changes.iter().any(|(changed, _)| changed == name));
        fields.extend(changes.iter().filter(|(_, value)| !value.is_empty()));
        let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
        self.request(Method::GET, &format!("/oauth/authorize?{query}")).send().await.unwrap()
    }

    /// Approves a client and returns the code.
    async fn approve(&self, client: &str, rights: &[&str]) -> String {
        let answer = self.authorize(client, &[]).await;
        let page = location(&answer);
        let consent = self.page(page).await;
        assert!(consent.contains("Connect Test?") && consent.contains("program on your device"));
        let mut fields = vec![("allow", "true")];
        fields.extend(rights.iter().map(|right| (*right, "1")));
        let decided = self.request(Method::POST, page).form(&fields).send().await.unwrap();
        let url: Url = location(&decided).parse().unwrap();
        let fields: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!((fields["state"].as_str(), fields["iss"].as_str()), ("s", self.url.as_str()));
        fields["code"].clone()
    }

    pub async fn consent_page(&self) -> String {
        let answer = self.authorize(&self.register().await, &[]).await;
        self.page(location(&answer)).await
    }

    async fn token(&self, fields: &[(&str, &str)]) -> Response {
        self.http.post(format!("{}/oauth/token", self.url)).form(fields).send().await.unwrap()
    }

    async fn exchange(&self, client: &str, code: &str) -> Response {
        self.token(&[
            ("grant_type", "authorization_code"),
            ("client_id", client),
            ("code", code),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ])
        .await
    }

    /// Goes through the whole flow and returns an access token.
    pub async fn access_token(&self, rights: &[&str]) -> String {
        let client = self.register().await;
        let code = self.approve(&client, rights).await;
        text(&json(self.exchange(&client, &code).await).await, "access_token")
    }

    async fn call_mcp(&self, token: &str) -> Response {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let request = self.http.post(format!("{}/mcp", self.url)).bearer_auth(token).json(&body);
        request.header(header::ACCEPT, "application/json, text/event-stream").send().await.unwrap()
    }
}

fn text(value: &Value, field: &str) -> String {
    value[field].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn metadata_leads_to_the_server() {
    let service = Service::start(&[]).await;
    let refused = service.call_mcp("wrong").await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let challenge = refused.headers()[header::WWW_AUTHENTICATE].to_str().unwrap();
    let metadata = challenge.split("resource_metadata=\"").nth(1).unwrap().trim_end_matches('"');
    let metadata = json(service.http.get(metadata).send().await.unwrap()).await;
    assert_eq!(metadata["resource"], format!("{}/mcp", service.url));
    let issuer = metadata["authorization_servers"][0].as_str().unwrap();
    let server = format!("{issuer}/.well-known/oauth-authorization-server");
    let server = json(service.http.get(server).send().await.unwrap()).await;
    assert_eq!(server["issuer"], issuer);
    assert_eq!(server["client_id_metadata_document_supported"], true);
}

#[tokio::test]
async fn pages_of_other_sites_can_connect() {
    let service = Service::start(&[]).await;
    for path in ["/mcp", "/oauth/token", "/oauth/register"] {
        let request = service.http.request(Method::OPTIONS, format!("{}{path}", service.url));
        let request = request.header(header::ORIGIN, "http://localhost:6274");
        let request = request.header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST");
        let answer = request.header(header::ACCESS_CONTROL_REQUEST_HEADERS, "authorization").send().await.unwrap();
        assert!(answer.status().is_success(), "{path}");
        assert_eq!(answer.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*", "{path}");
    }
}

#[tokio::test]
async fn codes_and_refresh_tokens_work_one_time() {
    let service = Service::start(&[]).await;
    let client = service.register().await;
    let code = service.approve(&client, &["write"]).await;
    let first = json(service.exchange(&client, &code).await).await;
    assert_eq!(first["scope"], "read write");
    assert_eq!(service.call_mcp(&text(&first, "access_token")).await.status(), StatusCode::OK);

    let refresh = async |token: &str| {
        service.token(&[("grant_type", "refresh_token"), ("client_id", &client), ("refresh_token", token)]).await
    };
    let second = json(refresh(&text(&first, "refresh_token")).await).await;
    assert_eq!(service.call_mcp(&text(&second, "access_token")).await.status(), StatusCode::OK);
    let stolen = refresh(&text(&first, "refresh_token")).await;
    assert_eq!(stolen.status(), StatusCode::BAD_REQUEST);
    assert_eq!(stolen.json::<Value>().await.unwrap()["error"], "invalid_grant");
    assert_eq!(service.call_mcp(&text(&second, "access_token")).await.status(), StatusCode::UNAUTHORIZED);

    let code = service.approve(&client, &["write"]).await;
    let tokens = json(service.exchange(&client, &code).await).await;
    assert_eq!(service.exchange(&client, &code).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(service.call_mcp(&text(&tokens, "access_token")).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn wrong_requests_are_refused() {
    let service = Service::start(&[]).await;
    let client = service.register().await;
    // No redirect to an address that the client did not register.
    for (name, value) in [("redirect_uri", "https://evil.example/"), ("client_id", "unknown")] {
        assert_eq!(service.authorize(&client, &[(name, value)]).await.status(), StatusCode::BAD_REQUEST, "{name}");
    }
    for (name, value, error) in [
        ("code_challenge", "", "invalid_request"),
        ("code_challenge_method", "plain", "invalid_request"),
        ("resource", "https://other.example/mcp", "invalid_target"),
        ("response_type", "token", "unsupported_response_type"),
    ] {
        let answer = service.authorize(&client, &[(name, value)]).await;
        assert!(location(&answer).starts_with(&format!("{REDIRECT}?error={error}")), "{name}");
    }

    let other = service.register().await;
    let code = service.approve(&client, &["write"]).await;
    assert_eq!(service.exchange(&other, &code).await.status(), StatusCode::BAD_REQUEST);
    let fields = [("grant_type", "authorization_code"), ("client_id", client.as_str()), ("code", code.as_str())];
    let wrong = [("code_verifier", "wrong")];
    assert_eq!(service.token(&[&fields[..], &wrong].concat()).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(service.exchange(&client, &code).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn only_the_owner_approves() {
    let mut service = Service::start(&[]).await;
    let client = service.register().await;
    let answer = service.authorize(&client, &[]).await;
    let page = location(&answer).to_owned();
    let foreign = service.http.post(format!("{}{page}", service.url)).header(header::COOKIE, &service.cookie);
    let foreign =
        foreign.header(header::ORIGIN, "https://evil.example").form(&[("allow", "true")]).send().await.unwrap();
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    let refused = service.request(Method::POST, &page).form(&[("allow", "false")]).send().await.unwrap();
    assert!(location(&refused).contains("error=access_denied"));
    let again = service.request(Method::GET, &page).send().await.unwrap();
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);

    let token = service.access_token(&["write"]).await;
    let connections = service.page("/").await;
    assert!(connections.contains("Read and write") && connections.contains(&format!("{}/mcp", service.url)));
    let action = connections.split("action=\"").nth(1).unwrap().split('"').next().unwrap();
    service.request(Method::POST, action).send().await.unwrap();
    assert_eq!(service.call_mcp(&token).await.status(), StatusCode::UNAUTHORIZED);

    service.cookie.clear();
    let answer = service.authorize(&client, &[]).await;
    assert!(location(&answer).starts_with("/auth/login?return_to=%2Foauth%2Fauthorize%3F"));
    let answer = service.request(Method::GET, "/").send().await.unwrap();
    assert_eq!(location(&answer), "/auth/login?return_to=%2F");
    let answer = service.request(Method::POST, &page).form(&[("allow", "true")]).send().await.unwrap();
    assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn private_metadata_documents_are_not_loaded() {
    let service = Service::start(&[]).await;
    for client in ["https://127.0.0.1/client.json", "https://localhost/client.json", "https://[::1]/client.json"] {
        assert_eq!(service.authorize(client, &[]).await.status(), StatusCode::BAD_REQUEST, "{client}");
    }
}

#[tokio::test]
async fn other_accounts_see_their_id() {
    let service = Service::prepare("", "somebody-else").await;
    let answer = service.sign_in("/").await;
    assert_eq!(answer.status(), StatusCode::FORBIDDEN);
    assert!(answer.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().starts_with("default-src 'none'"));
    assert!(answer.text().await.unwrap().contains("<code class=\"cf-code\">owner</code>"));
}
