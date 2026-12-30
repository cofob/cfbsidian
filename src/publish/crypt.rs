//! The end-to-end encryption of note-publish: the same as `web/src/lib/crypto.ts` there.

use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::secret;

const NONCE: usize = 12;

/// The key in the link of a share.
pub struct Secret {
    text: String,
    data: Aes256Gcm,
    /// Equal files must give equal blobs, so the nonce is a MAC of the content.
    nonce: [u8; 32],
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("each length is fine");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

impl Secret {
    pub fn random() -> Self {
        Self::new(&secret::random()).expect("the new key has the right length")
    }

    pub fn new(text: &str) -> Result<Self> {
        let raw = BASE64_URL_SAFE_NO_PAD.decode(text).context("the key in the link is not valid")?;
        ensure!(raw.len() == 32, "the key in the link has a wrong length");
        Ok(Self {
            text: text.to_owned(),
            data: Aes256Gcm::new(&hmac(&raw, b"note-publish/enc").into()),
            nonce: hmac(&raw, b"note-publish/nonce"),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn encrypt(&self, content: &[u8]) -> Result<Vec<u8>> {
        let nonce = &hmac(&self.nonce, content)[..NONCE];
        let encrypted = self.data.encrypt(nonce.into(), content).map_err(|_| anyhow!("cannot encrypt a file"))?;
        Ok([nonce, &encrypted].concat())
    }

    /// The name of a file on the server, which says nothing about the path.
    pub fn id(&self, path: &str) -> String {
        secret::hash(format!("{}\n{path}", self.text))[..24].to_owned()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// `tests/note-publish/make.ts` made this file with the code of note-publish.
    #[test]
    fn blobs_are_the_same_as_in_note_publish() {
        let cases: Value = serde_json::from_str(include_str!("../../tests/note-publish/crypto.json")).unwrap();
        let secret = Secret::new(cases["secret"].as_str().unwrap()).unwrap();
        for case in cases["files"].as_array().unwrap() {
            let content = case["content"].as_str().unwrap();
            assert_eq!(secret.id(case["path"].as_str().unwrap()), case["id"]);
            assert_eq!(BASE64_URL_SAFE_NO_PAD.encode(secret.encrypt(content.as_bytes()).unwrap()), case["blob"]);
        }
        assert_eq!(cases["files"].as_array().unwrap().len(), 3);
        assert!(Secret::new("short").is_err() && Secret::new("not base64!").is_err());
    }
}
