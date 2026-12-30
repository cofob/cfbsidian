//! The API of a note-publish server.

use std::{collections::HashSet, time::Duration};

use reqwest::{Method, RequestBuilder};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::error::{Result, bad};

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    pub url: String,
    token: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Share {
    pub id: i64,
    pub slug: String,
    pub encrypted: i64,
    pub history_mode: String,
    pub title: Option<String>,
    pub updated_at: i64,
    /// The newest version. None before the first one.
    pub latest: Option<i64>,
}

/// A file of a version as the server stores it.
#[derive(Clone, Debug, Serialize)]
pub struct StoredFile {
    pub path: String,
    pub sha256: String,
    pub size: u64,
    pub mime: String,
    pub role: &'static str,
}

impl Api {
    pub fn new(url: &str, token: &str) -> anyhow::Result<Self> {
        // The time is enough for the largest file.
        let http = crate::http::builder().timeout(Duration::from_secs(120)).build()?;
        Ok(Self { http, url: url.trim_end_matches('/').to_owned(), token: token.to_owned() })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Result<Value> {
        let request = self.http.request(method, format!("{}{path}", self.url)).bearer_auth(&self.token);
        let answer = match body(request).send().await {
            Ok(answer) => answer,
            Err(error) => {
                tracing::warn!("note-publish does not answer: {error:#}");
                return bad("The note-publish server does not answer. Try again later.");
            }
        };
        let status = answer.status();
        let text = answer.text().await?;
        let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(value);
        }
        match value["error"].as_str() {
            Some(error) => bad(format!("The note-publish server refused it: {error}")),
            None => bad(format!("The note-publish server answered with status {status}")),
        }
    }

    async fn json<T: DeserializeOwned>(&self, method: Method, path: &str, body: Option<Value>) -> Result<T> {
        let value = self.send(method, path, |request| match &body {
            Some(body) => request.json(body),
            None => request,
        });
        Ok(serde_json::from_value(value.await?)?)
    }

    /// The name of the account. Tests the token.
    pub async fn me(&self) -> Result<String> {
        let me: Value = self.json(Method::GET, "/api/me", None).await?;
        Ok(me["name"].as_str().unwrap_or_default().to_owned())
    }

    pub async fn shares(&self) -> Result<Vec<Share>> {
        self.json(Method::GET, "/api/shares", None).await
    }

    pub async fn create(&self, encrypted: bool, history: &str, slug: Option<&str>) -> Result<Share> {
        let body = json!({ "kind": "note", "encrypted": encrypted, "history_mode": history, "slug": slug });
        self.json(Method::POST, "/api/shares", Some(body)).await
    }

    pub async fn update(&self, id: i64, slug: Option<&str>, history: Option<&str>) -> Result<Share> {
        let body = json!({ "slug": slug, "history_mode": history });
        self.json(Method::PATCH, &format!("/api/shares/{id}"), Some(body)).await
    }

    pub async fn delete(&self, id: i64) -> Result<()> {
        self.send(Method::DELETE, &format!("/api/shares/{id}"), |request| request).await.map(drop)
    }

    /// Returns the hashes that the server does not have.
    pub async fn missing(&self, id: i64, files: &[StoredFile]) -> Result<HashSet<String>> {
        #[derive(Deserialize)]
        struct Missing {
            missing: HashSet<String>,
        }
        let path = format!("/api/shares/{id}/versions/prepare");
        Ok(self.json::<Missing>(Method::POST, &path, Some(json!({ "files": files }))).await?.missing)
    }

    pub async fn upload(&self, hash: &str, content: Vec<u8>) -> Result<()> {
        let path = format!("/api/blobs/{hash}");
        self.send(Method::PUT, &path, |request| {
            request.header(http::header::CONTENT_TYPE, "application/octet-stream").body(content)
        })
        .await
        .map(drop)
    }

    /// Makes a version of the uploaded files, and returns its number.
    pub async fn commit(&self, id: i64, version: &Value) -> Result<i64> {
        #[derive(Deserialize)]
        struct Number {
            number: i64,
        }
        let path = format!("/api/shares/{id}/versions");
        Ok(self.json::<Number>(Method::POST, &path, Some(version.clone())).await?.number)
    }
}
