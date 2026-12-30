//! Tests of the complete server over HTTP, with a bucket in the memory.

mod mcp;
#[path = "../../examples/mock_oidc.rs"]
mod mock_oidc;
mod note_publish;
mod oauth;
mod publish;
mod store;
mod vault;

use std::sync::Arc;

use cfbsidian::{
    app::App,
    bucket::{Bucket, Expect},
    config::Config,
};
use reqwest::{Method, RequestBuilder, Response, header, redirect::Policy};
use serde_json::Value;
use store::Store;
use tokio::net::TcpListener;

const PASSWORD: &str = "пароль";

/// A running server with its own bucket and its own identity provider.
struct Service {
    url: String,
    http: reqwest::Client,
    cookie: String,
    app: App,
    store: Arc<Store>,
    /// Another program with the same bucket, as the plugin on a device.
    device: Bucket,
    _data: tempfile::TempDir,
}

impl Service {
    /// Starts the server with some files and signs in as the owner.
    async fn start(files: &[(&str, &str)]) -> Self {
        Self::start_with(files, "").await
    }

    /// `extra` is a part of the configuration.
    async fn start_with(files: &[(&str, &str)], extra: &str) -> Self {
        let mut service = Self::prepare(extra, "owner").await;
        for (path, text) in files {
            service.save(path, text).await;
        }
        service.app.sync().await.unwrap();
        let answer = service.sign_in("/consent/x").await;
        assert_eq!(answer.status(), 303);
        assert_eq!(location(&answer), "/consent/x");
        service.cookie = cookie(&answer, "cfbsidian-session");
        service
    }

    async fn prepare(extra: &str, owner: &str) -> Self {
        cfbsidian::set_up_tls();
        let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", provider.local_addr().unwrap());
        tokio::spawn(mock_oidc::serve(provider));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());

        let data = tempfile::tempdir().unwrap();
        let config = format!(
            "{extra}\npublic_url = '{url}'\noidc_issuer = '{issuer}'\nowner_sub = '{owner}'\ndata_dir = '{}'\n\
             s3_endpoint = ''\ns3_bucket = ''\ns3_access_key_id = ''\ns3_secret_access_key = ''\npassword = ''",
            data.path().display()
        );
        let store = Arc::new(Store::default());
        let bucket = Bucket::with_store(store.clone(), PASSWORD, "notes/").unwrap();
        let app = App::with_bucket(Config::new(config.parse().unwrap()).unwrap(), bucket.clone()).unwrap();
        let router = cfbsidian::router(app.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = reqwest::Client::builder().redirect(Policy::none()).build().unwrap();
        Self { url, http, cookie: String::new(), app, store, device: bucket, _data: data }
    }

    /// Writes a file as a device does it. The server does not know it yet.
    async fn save(&self, path: &str, text: &str) {
        let old = self.device.get(path).await.unwrap();
        let expect = old.as_ref().map_or(Expect::Nothing, |old| Expect::Version(&old.object.version));
        self.device.put(path, text.as_bytes(), expect, old.as_ref()).await.unwrap();
    }

    /// The text of a file as the devices see it.
    async fn text(&self, path: &str) -> Option<String> {
        let file = self.device.get(path).await.unwrap()?;
        Some(String::from_utf8(file.content).unwrap())
    }

    /// Goes through the identity provider and returns the last answer.
    async fn sign_in(&self, return_to: &str) -> Response {
        let login = self.http.get(format!("{}/auth/login?return_to={return_to}", self.url)).send().await.unwrap();
        let provider = self.http.get(location(&login)).send().await.unwrap();
        let request = self.http.get(location(&provider)).header(header::COOKIE, cookie(&login, "cfbsidian-login"));
        request.send().await.unwrap()
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.url))
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, &self.url)
    }

    async fn page(&self, path: &str) -> String {
        let answer = self.request(Method::GET, path).send().await.unwrap();
        assert!(answer.status().is_success(), "{path}: {}", answer.status());
        answer.text().await.unwrap()
    }
}

async fn json(response: Response) -> Value {
    let status = response.status();
    let text = response.text().await.unwrap();
    assert!(status.is_success(), "{status}: {text}");
    serde_json::from_str(&text).unwrap()
}

fn location(response: &Response) -> &str {
    response.headers().get(header::LOCATION).expect("the answer is a redirect").to_str().unwrap()
}

fn cookie(response: &Response, name: &str) -> String {
    let mut cookies = response.headers().get_all(header::SET_COOKIE).iter().map(|value| value.to_str().unwrap());
    let cookie = cookies.find(|cookie| cookie.starts_with(name)).expect("the answer sets the cookie");
    cookie.split(';').next().unwrap().to_owned()
}
