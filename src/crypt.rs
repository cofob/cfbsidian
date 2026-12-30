//! The encryption of rclone crypt with file names in base64, as the plugin Remotely Save uses it.

use aes::Aes256;
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use crypto_secretbox::{KeyInit, XSalsa20Poly1305, aead::Aead};
use eme_mode::{
    DynamicEme,
    cipher::{KeyIvInit, block_padding::Pkcs7},
};

use anyhow::{Context, Result, anyhow, ensure};

const MAGIC: &[u8] = b"RCLONE\0\0";
const NONCE: usize = 24;
const HEADER: usize = MAGIC.len() + NONCE;
const TAG: usize = 16;
const BLOCK: usize = 64 * 1024;
/// rclone uses it if there is no second password, and the plugin never has one.
const SALT: [u8; 16] = [0xa8, 0x0d, 0xf4, 0x3a, 0x8f, 0xbd, 0x03, 0x08, 0xa7, 0xca, 0xb8, 0x3e, 0x58, 0x1f, 0x86, 0xb1];

#[derive(Clone)]
pub struct Cipher {
    data: XSalsa20Poly1305,
    name_key: [u8; 32],
    name_tweak: [u8; 16],
}

impl Cipher {
    /// Takes some tens of milliseconds.
    pub fn new(password: &str) -> Result<Self> {
        ensure!(!password.is_empty(), "the encryption password is empty");
        let mut key = [0; 80];
        let params = scrypt::Params::new(14, 8, 1, 32).map_err(|error| anyhow!("{error}"))?;
        scrypt::scrypt(password.as_bytes(), &SALT, &params, &mut key).map_err(|error| anyhow!("{error}"))?;
        let mut name_key = [0; 32];
        let mut name_tweak = [0; 16];
        name_key.copy_from_slice(&key[32..64]);
        name_tweak.copy_from_slice(&key[64..]);
        Ok(Self { data: XSalsa20Poly1305::new(key[..32].into()), name_key, name_tweak })
    }

    fn names(&self) -> DynamicEme<Aes256> {
        DynamicEme::new(&self.name_key.into(), &self.name_tweak.into())
    }

    /// The same path always gives the same key.
    pub fn encrypt_path(&self, path: &str) -> String {
        let segments = path.split('/').map(|name| {
            let mut buffer = name.as_bytes().to_vec();
            buffer.resize((name.len() / 16 + 1) * 16, 0);
            let name = self.names().encrypt_padded_mut::<Pkcs7>(&mut buffer, name.len());
            BASE64_URL_SAFE_NO_PAD.encode(name.expect("the buffer has space for the padding"))
        });
        segments.collect::<Vec<_>>().join("/")
    }

    pub fn decrypt_path(&self, key: &str) -> Result<String> {
        let segments = key.split('/').map(|name| {
            let mut name = BASE64_URL_SAFE_NO_PAD.decode(name).context("the name is not base64")?;
            ensure!(!name.is_empty() && name.len() % 16 == 0 && name.len() <= 2048, "the name has a wrong length");
            let name = self.names().decrypt_padded_mut::<Pkcs7>(&mut name).map_err(|_| anyhow!("wrong password"))?;
            String::from_utf8(name.to_vec()).context("wrong password")
        });
        Ok(segments.collect::<Result<Vec<_>>>()?.join("/"))
    }

    pub fn encrypt(&self, content: &[u8]) -> Vec<u8> {
        self.encrypt_with(content, rand::random())
    }

    fn encrypt_with(&self, content: &[u8], mut nonce: [u8; NONCE]) -> Vec<u8> {
        let mut result = Vec::with_capacity(encrypted_size(content.len()));
        result.extend_from_slice(MAGIC);
        result.extend_from_slice(&nonce);
        for block in content.chunks(BLOCK) {
            result.extend(self.data.encrypt(&nonce.into(), block).expect("a block is not too long"));
            increment(&mut nonce);
        }
        result
    }

    pub fn decrypt(&self, content: &[u8]) -> Result<Vec<u8>> {
        let mut decryptor = self.decryptor();
        let mut result = decryptor.push(content)?;
        result.extend(decryptor.finish()?);
        Ok(result)
    }

    /// Decrypts a file that comes in parts.
    pub fn decryptor(&self) -> Decryptor {
        Decryptor { cipher: self.data.clone(), nonce: None, rest: Vec::new() }
    }
}

pub struct Decryptor {
    cipher: XSalsa20Poly1305,
    /// None before the header.
    nonce: Option<[u8; NONCE]>,
    /// The part of a block that came until now.
    rest: Vec<u8>,
}

impl Decryptor {
    /// Returns the content of all blocks that are complete now.
    pub fn push(&mut self, part: &[u8]) -> Result<Vec<u8>> {
        self.rest.extend_from_slice(part);
        if self.nonce.is_none() {
            if self.rest.len() < HEADER {
                return Ok(Vec::new());
            }
            ensure!(self.rest.starts_with(MAGIC), "this is not a file of rclone crypt");
            self.nonce = Some(self.rest[MAGIC.len()..HEADER].try_into()?);
            self.rest.drain(..HEADER);
        }
        let complete = self.rest.len() / (TAG + BLOCK) * (TAG + BLOCK);
        let blocks: Vec<u8> = self.rest.drain(..complete).collect();
        self.open(&blocks)
    }

    /// Returns the content of the last block, which can be shorter.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        ensure!(self.nonce.is_some(), "this is not a file of rclone crypt");
        let block = std::mem::take(&mut self.rest);
        self.open(&block)
    }

    fn open(&mut self, blocks: &[u8]) -> Result<Vec<u8>> {
        let nonce = self.nonce.as_mut().context("the header is missing")?;
        let mut result = Vec::with_capacity(blocks.len());
        for block in blocks.chunks(TAG + BLOCK) {
            let block = self.cipher.decrypt(&(*nonce).into(), block);
            result.extend(block.map_err(|_| anyhow!("the file is damaged, or the password is wrong"))?);
            increment(nonce);
        }
        Ok(result)
    }
}

/// Adds one to a number with the lowest byte first.
fn increment(nonce: &mut [u8; NONCE]) {
    for byte in nonce {
        *byte = byte.wrapping_add(1);
        if *byte != 0 {
            break;
        }
    }
}

fn encrypted_size(size: usize) -> usize {
    HEADER + size + size.div_ceil(BLOCK) * TAG
}

/// The size of the content from the size of the object.
pub fn decrypted_size(size: u64) -> u64 {
    let content = size.saturating_sub(HEADER as u64);
    content.saturating_sub(content.div_ceil((TAG + BLOCK) as u64) * TAG as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/rclone/make.sh` made these files with rclone.
    const PASSWORD: &str = "correct horse / пароль";
    const NAMES: &str = include_str!("../tests/rclone/names.tsv");
    const SMALL: &[u8] = include_bytes!("../tests/rclone/small.bin");
    const LARGE: &[u8] = include_bytes!("../tests/rclone/large.bin");
    const EMPTY: &[u8] = include_bytes!("../tests/rclone/empty.bin");

    fn large() -> Vec<u8> {
        b"0123456789abcdef".iter().copied().cycle().take(BLOCK + 1).collect()
    }

    #[test]
    fn names_are_the_same_as_in_rclone() {
        let cipher = Cipher::new(PASSWORD).unwrap();
        assert_eq!(NAMES.lines().count(), 6);
        for line in NAMES.lines() {
            let (path, key) = line.split_once('\t').unwrap();
            assert_eq!(cipher.encrypt_path(path), key, "{path}");
            assert_eq!(cipher.decrypt_path(key).unwrap(), path);
        }
        assert!(Cipher::new("wrong").unwrap().decrypt_path(&cipher.encrypt_path("a/b.md")).is_err());
        assert!(cipher.decrypt_path("not encrypted.md").is_err());
    }

    #[test]
    fn files_are_the_same_as_in_rclone() {
        let cipher = Cipher::new(PASSWORD).unwrap();
        for (file, content) in [(EMPTY, vec![]), (SMALL, "Привет\n".into()), (LARGE, large())] {
            assert_eq!(cipher.decrypt(file).unwrap(), content);
            assert_eq!(decrypted_size(file.len() as u64), content.len() as u64);
            let nonce = file[MAGIC.len()..HEADER].try_into().unwrap();
            assert_eq!(cipher.encrypt_with(&content, nonce), file);
        }
    }

    #[test]
    fn content_survives_and_damage_is_found() {
        let cipher = Cipher::new(PASSWORD).unwrap();
        for size in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 3 * BLOCK] {
            let content = vec![7; size];
            let mut file = cipher.encrypt(&content);
            assert_eq!(file.len(), encrypted_size(size));
            assert_eq!(decrypted_size(file.len() as u64), size as u64);
            assert_eq!(cipher.decrypt(&file).unwrap(), content);
            if size > 0 {
                *file.last_mut().unwrap() ^= 1;
                assert!(cipher.decrypt(&file).is_err());
            }
        }
    }

    #[test]
    fn nonces_carry() {
        let mut nonce = [0; NONCE];
        nonce[..2].fill(255);
        increment(&mut nonce);
        assert_eq!(nonce[..4], [0, 0, 1, 0]);
    }
}
