//! A small copy of the API of note-publish, with its checks.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, patch, post, put},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const TOKEN: &str = "np_test";

#[derive(Default)]
pub struct Data {
    pub shares: BTreeMap<i64, Value>,
    /// The versions of each share.
    pub versions: HashMap<i64, Vec<Value>>,
    pub blobs: HashMap<String, Vec<u8>>,
    pub uploads: usize,
    pub refuse_commits: bool,
}

pub type Shared = Arc<Mutex<Data>>;
type Answer = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn refuse<T>(status: u16, error: &str) -> Result<T, (StatusCode, Json<Value>)> {
    Err((StatusCode::from_u16(status).unwrap(), Json(json!({ "error": error }))))
}

fn check(headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    if headers["authorization"] == format!("Bearer {TOKEN}") { Ok(()) } else { refuse(401, "invalid token") }
}

pub fn router(data: Shared) -> Router {
    Router::new()
        .route("/api/shares", get(list).post(create))
        .route("/api/shares/{id}", patch(update).delete(remove))
        .route("/api/shares/{id}/versions/prepare", post(prepare))
        .route("/api/shares/{id}/versions", post(commit))
        .route("/api/blobs/{hash}", put(upload))
        .with_state(data)
}

async fn list(State(data): State<Shared>, headers: HeaderMap) -> Answer {
    check(&headers)?;
    Ok(Json(data.lock().unwrap().shares.values().rev().cloned().collect()))
}

async fn create(State(data): State<Shared>, headers: HeaderMap, Json(new): Json<Value>) -> Answer {
    check(&headers)?;
    let mut data = data.lock().unwrap();
    let id = data.shares.len() as i64 + 1;
    let slug = new["slug"].as_str().map_or(format!("random{id}"), str::to_owned);
    if data.shares.values().any(|share| share["slug"] == slug) {
        return refuse(409, "slug is taken");
    }
    let share = json!({
        "id": id, "slug": slug, "kind": new["kind"], "encrypted": i64::from(new["encrypted"] == true),
        "history_mode": new["history_mode"], "title": null, "description": null, "updated_at": 1_800_000_000, "latest": null,
    });
    data.shares.insert(id, share.clone());
    Ok(Json(share))
}

async fn update(State(data): State<Shared>, Path(id): Path<i64>, Json(change): Json<Value>) -> Answer {
    let mut data = data.lock().unwrap();
    let Some(share) = data.shares.get_mut(&id) else { return refuse(404, "not found") };
    for key in ["slug", "history_mode"] {
        if !change[key].is_null() {
            share[key] = change[key].clone();
        }
    }
    Ok(Json(share.clone()))
}

async fn remove(State(data): State<Shared>, Path(id): Path<i64>) -> StatusCode {
    match data.lock().unwrap().shares.remove(&id) {
        Some(_) => StatusCode::NO_CONTENT,
        None => StatusCode::NOT_FOUND,
    }
}

async fn prepare(State(data): State<Shared>, Path(_): Path<i64>, Json(version): Json<Value>) -> Answer {
    let data = data.lock().unwrap();
    let files = version["files"].as_array().unwrap();
    assert_eq!(files.iter().filter(|file| file["role"] == "manifest").count(), 1);
    let hashes = files.iter().map(|file| file["sha256"].as_str().unwrap());
    let missing: Vec<_> = hashes.filter(|hash| !data.blobs.contains_key(*hash)).collect();
    Ok(Json(json!({ "missing": missing })))
}

async fn upload(State(data): State<Shared>, Path(hash): Path<String>, body: Bytes) -> StatusCode {
    let real: String = Sha256::digest(&body).iter().map(|byte| format!("{byte:02x}")).collect();
    if real != hash {
        return StatusCode::BAD_REQUEST;
    }
    let mut data = data.lock().unwrap();
    data.uploads += 1;
    data.blobs.insert(hash, body.to_vec());
    StatusCode::NO_CONTENT
}

async fn commit(State(data): State<Shared>, Path(id): Path<i64>, Json(version): Json<Value>) -> Answer {
    let mut data = data.lock().unwrap();
    if data.refuse_commits {
        return refuse(500, "no space");
    }
    for file in version["files"].as_array().unwrap() {
        if data.blobs.get(file["sha256"].as_str().unwrap()).is_none_or(|blob| file["size"] != blob.len()) {
            return refuse(400, "blob is not uploaded");
        }
    }
    let versions = data.versions.entry(id).or_default();
    versions.push(version.clone());
    let number = versions.len();
    let share = data.shares.get_mut(&id).unwrap();
    share["latest"] = number.into();
    if share["encrypted"] == 0 {
        share["title"] = version["title"].clone();
        share["description"] = version["description"].clone();
    }
    Ok(Json(json!({ "number": number, "url": "" })))
}
