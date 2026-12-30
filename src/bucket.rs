//! The encrypted files in the bucket of Remotely Save.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use futures_util::{Stream, StreamExt, TryStreamExt};
use object_store::{
    Attribute, Attributes, ClientOptions, CopyMode, CopyOptions, Error as StoreError, GetOptions, ObjectMeta,
    ObjectStore, ObjectStoreExt, PutMode, PutOptions, RetryConfig, UpdateVersion,
    aws::{AmazonS3Builder, S3ConditionalPut, S3CopyIfNotExists},
    client::{HttpClient, HttpConnector},
    path::Path,
};

use crate::{
    config::Storage,
    crypt::{Cipher, decrypted_size},
};

/// The header of an encrypted file. Smaller objects are markers of folders.
const SMALLEST: u64 = 32;

#[derive(Clone)]
pub struct Bucket {
    store: Arc<dyn ObjectStore>,
    cipher: Cipher,
    prefix: String,
}

/// Makes connections with the certificates in the binary, because a container can have none.
#[derive(Debug)]
struct Connector;

impl HttpConnector for Connector {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        // The time is enough for the largest upload.
        let client = crate::http::builder().http1_only().timeout(Duration::from_secs(120)).build();
        let client = client.map_err(|error| StoreError::Generic { store: "S3", source: error.into() })?;
        Ok(HttpClient::new(client))
    }
}

/// A file in the bucket, without its content.
#[derive(Clone, Debug)]
pub struct Object {
    pub path: String,
    pub size: u64,
    /// Changes with each write.
    pub version: String,
    /// Unix seconds.
    pub modified: i64,
}

pub struct File {
    pub content: Vec<u8>,
    pub object: Object,
    /// Unix seconds. The plugin writes them, but they can be missing.
    created: Option<i64>,
}

/// What must be true when a write starts.
pub enum Expect<'a> {
    Nothing,
    Version(&'a str),
}

/// The file changed or appeared before the write.
#[derive(Debug, thiserror::Error)]
#[error("another change came first")]
pub struct Conflict;

impl Bucket {
    pub fn new(storage: &Storage) -> Result<Self> {
        let endpoint = &storage.s3_endpoint;
        // Other requests wait for a change, so it must not take minutes.
        let retry = RetryConfig { max_retries: 3, retry_timeout: Duration::from_secs(20), ..Default::default() };
        let store = AmazonS3Builder::new()
            .with_http_connector(Connector)
            .with_retry(retry)
            .with_endpoint(endpoint)
            .with_allow_http(endpoint.starts_with("http://"))
            .with_region(&storage.s3_region)
            .with_bucket_name(&storage.s3_bucket)
            .with_access_key_id(&storage.s3_access_key_id)
            .with_secret_access_key(&storage.s3_secret_access_key)
            .with_conditional_put(S3ConditionalPut::ETagMatch)
            .with_copy_if_not_exists(S3CopyIfNotExists::HeaderWithStatus(
                "cf-copy-destination-if-none-match".into(),
                "*".into(),
                http::StatusCode::PRECONDITION_FAILED,
            ))
            .build()?;
        Self::with_store(Arc::new(store), &storage.password, &storage.s3_prefix)
    }

    pub fn with_store(store: Arc<dyn ObjectStore>, password: &str, prefix: &str) -> Result<Self> {
        Ok(Self { store, cipher: Cipher::new(password)?, prefix: prefix.to_owned() })
    }

    fn key(&self, path: &str) -> Path {
        Path::from(format!("{}{}", self.prefix, self.cipher.encrypt_path(path)))
    }

    /// Lists all files. A name from another program is skipped, but at least one name must fit the password.
    pub async fn list(&self) -> Result<Vec<Object>> {
        let prefix = (!self.prefix.is_empty()).then(|| Path::from(self.prefix.as_str()));
        let all: Vec<ObjectMeta> = self.store.list(prefix.as_ref()).try_collect().await?;
        let mut objects = Vec::with_capacity(all.len());
        let mut unknown = 0;
        for meta in all.iter().filter(|meta| meta.size >= SMALLEST) {
            let name = meta.location.as_ref().strip_prefix(&self.prefix).context("the name has no prefix")?;
            match self.cipher.decrypt_path(name) {
                Ok(path) => objects.push(object(path, meta)?),
                Err(_) => unknown += 1,
            }
        }
        ensure!(!objects.is_empty() || unknown == 0, "no file name in the bucket fits the encryption password");
        if unknown > 0 {
            tracing::debug!("{unknown} names in the bucket are not from the plugin");
        }
        Ok(objects)
    }

    /// Returns None if there is no such file.
    pub async fn head(&self, path: &str) -> Result<Option<Object>> {
        match self.store.head(&self.key(path)).await {
            Ok(meta) => Ok(Some(object(path.to_owned(), &meta)?)),
            Err(StoreError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn get(&self, path: &str) -> Result<Option<File>> {
        match self.store.get(&self.key(path)).await {
            Ok(answer) => Ok(Some(self.file(path, answer).await?)),
            Err(StoreError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Loads the file only if it has another version now.
    pub async fn get_newer(&self, path: &str, version: &str) -> Result<Newer> {
        let options = GetOptions { if_none_match: Some(version.to_owned()), ..Default::default() };
        match self.store.get_opts(&self.key(path), options).await {
            Ok(answer) => Ok(Newer::File(self.file(path, answer).await?)),
            Err(StoreError::NotModified { .. }) => Ok(Newer::Same),
            Err(StoreError::NotFound { .. }) => Ok(Newer::Gone),
            Err(error) => Err(error.into()),
        }
    }

    async fn file(&self, path: &str, answer: object_store::GetResult) -> Result<File> {
        let seconds = |name: &'static str| {
            let value = answer.attributes.get(&Attribute::Metadata(name.into()))?;
            // Old versions of the plugin wrote milliseconds.
            let value = value.parse::<f64>().ok().filter(|&value| value > 0.0)?;
            Some(if value >= 1e12 { value / 1000.0 } else { value } as i64)
        };
        let (modified, created) = (seconds("mtime"), seconds("ctime"));
        let mut object = object(path.to_owned(), &answer.meta)?;
        object.modified = modified.unwrap_or(object.modified);
        let content = answer.bytes().await?;
        let content = self.cipher.decrypt(&content).with_context(|| format!("cannot decrypt {path}"))?;
        Ok(File { content, object, created })
    }

    /// Streams the content, for large files.
    pub async fn stream(&self, path: &str) -> Result<Option<impl Stream<Item = Result<Bytes>> + Send + 'static>> {
        let answer = match self.store.get(&self.key(path)).await {
            Ok(answer) => answer,
            Err(StoreError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let state = (answer.into_stream(), Some(self.cipher.decryptor()));
        Ok(Some(futures_util::stream::try_unfold(state, |(mut parts, decryptor)| async move {
            let Some(mut decryptor) = decryptor else { return Ok(None) };
            Ok(match parts.next().await {
                Some(part) => Some((decryptor.push(&part?)?.into(), (parts, Some(decryptor)))),
                None => Some((decryptor.finish()?.into(), (parts, None))),
            })
        })))
    }

    /// Writes a file. `old` is the file that it replaces.
    pub async fn put(&self, path: &str, content: &[u8], expect: Expect<'_>, old: Option<&File>) -> Result<Object> {
        let now = jiff::Timestamp::now().as_second();
        let created = old.and_then(|old| old.created).unwrap_or(now);
        // The plugin writes and reads these times.
        let attributes = Attributes::from_iter([
            (Attribute::ContentType, "application/octet-stream".to_owned()),
            (Attribute::Metadata("mtime".into()), now.to_string()),
            (Attribute::Metadata("ctime".into()), created.to_string()),
        ]);
        let mode = match expect {
            Expect::Nothing => PutMode::Create,
            Expect::Version(version) => {
                PutMode::Update(UpdateVersion { e_tag: Some(version.to_owned()), version: None })
            }
        };
        let options = PutOptions { mode, attributes, ..Default::default() };
        let result = self.store.put_opts(&self.key(path), self.cipher.encrypt(content).into(), options).await;
        let version = conflict(result)?.e_tag.context("the storage sent no ETag")?;
        Ok(Object { path: path.to_owned(), size: content.len() as u64, version, modified: now })
    }

    /// Copies a file to a path that does not exist. The content stays encrypted, because it does not depend on the name.
    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        let options = CopyOptions { mode: CopyMode::Create, ..Default::default() };
        conflict(self.store.copy_opts(&self.key(from), &self.key(to), options).await)
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        match self.store.delete(&self.key(path)).await {
            Ok(()) | Err(StoreError::NotFound { .. }) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

pub enum Newer {
    Same,
    Gone,
    File(File),
}

fn object(path: String, meta: &ObjectMeta) -> Result<Object> {
    let version = meta.e_tag.clone().context("the storage sent no ETag")?;
    Ok(Object { path, size: decrypted_size(meta.size), version, modified: meta.last_modified.timestamp() })
}

fn conflict<T>(result: object_store::Result<T>) -> Result<T> {
    match result {
        Err(StoreError::AlreadyExists { .. } | StoreError::Precondition { .. }) => Err(Conflict.into()),
        result => Ok(result?),
    }
}
