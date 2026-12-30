//! The configuration: a TOML file, and environment variables that replace its values.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use toml::{Table, Value};
use url::Url;

#[derive(Clone, Deserialize)]
pub struct Config {
    /// Address that browsers and MCP clients use, for example https://notes.example.com
    pub public_url: Url,
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// Hides all tools that change something.
    #[serde(default)]
    pub read_only: bool,
    /// A tool that needs all files looks at the bucket if the last look was before this number of seconds.
    #[serde(default = "default_sync_after")]
    pub sync_after: u64,
    /// Folders and files that agents do not see. Names that start with a dot are always hidden.
    #[serde(default)]
    pub hidden_paths: Vec<String>,

    pub oidc_issuer: String,
    #[serde(default = "default_client_id")]
    pub oidc_client_id: String,
    pub oidc_client_secret: Option<String>,
    /// The `sub` claim of the only account that can sign in.
    pub owner_sub: Option<String>,

    /// A note-publish server, for example https://note.example.com, and a token from its page with tokens.
    pub note_publish_url: Option<Url>,
    pub note_publish_token: Option<String>,

    #[serde(flatten)]
    pub storage: Storage,
}

/// The bucket of Remotely Save.
#[derive(Clone, Deserialize)]
pub struct Storage {
    pub s3_endpoint: String,
    #[serde(default = "default_region")]
    pub s3_region: String,
    pub s3_bucket: String,
    #[serde(default)]
    pub s3_prefix: String,
    pub s3_access_key_id: String,
    pub s3_secret_access_key: String,
    /// The encryption password of the plugin.
    pub password: String,
}

/// All keys of the file. `CFBSIDIAN_S3_BUCKET` replaces `s3_bucket`, and `CFBSIDIAN_S3_BUCKET_FILE` names a file with
/// the value.
const KEYS: [&str; 19] = [
    "public_url",
    "listen",
    "data_dir",
    "read_only",
    "sync_after",
    "hidden_paths",
    "oidc_issuer",
    "oidc_client_id",
    "oidc_client_secret",
    "owner_sub",
    "note_publish_url",
    "note_publish_token",
    "s3_endpoint",
    "s3_region",
    "s3_bucket",
    "s3_prefix",
    "s3_access_key_id",
    "s3_secret_access_key",
    "password",
];

fn default_listen() -> SocketAddr {
    ([127, 0, 0, 1], 8080).into()
}

fn default_data_dir() -> PathBuf {
    "data".into()
}

fn default_sync_after() -> u64 {
    30
}

fn default_client_id() -> String {
    "cfbsidian".into()
}

fn default_region() -> String {
    "auto".into()
}

/// Reads the file, which can be absent.
pub fn read(file: &Path) -> Result<Table> {
    match std::fs::read_to_string(file) {
        Ok(text) => text.parse().with_context(|| format!("{} is not valid", file.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Table::new()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", file.display())),
    }
}

/// The file with the values from the environment.
pub fn load(file: &Path) -> Result<Table> {
    let mut table = read(file)?;
    replace(&mut table, variable)?;
    Ok(table)
}

pub fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Whether the environment has this key, so that its value in the file is not important.
pub fn is_in_environment(key: &str) -> bool {
    let name = format!("CFBSIDIAN_{}", key.to_uppercase());
    variable(&name).or_else(|| variable(&format!("{name}_FILE"))).is_some()
}

pub fn replace(table: &mut Table, variable: impl Fn(&str) -> Option<String>) -> Result<()> {
    for key in KEYS {
        let name = format!("CFBSIDIAN_{}", key.to_uppercase());
        let value = match (variable(&name), variable(&format!("{name}_FILE"))) {
            (Some(value), _) => value,
            (None, Some(file)) => {
                let text = std::fs::read_to_string(&file).with_context(|| format!("cannot read {file}"))?;
                text.trim().to_owned()
            }
            (None, None) => continue,
        };
        let value = match key {
            "read_only" => Value::Boolean(value.parse().with_context(|| format!("{name} must be true or false"))?),
            "sync_after" => Value::Integer(value.parse().with_context(|| format!("{name} must be a number"))?),
            "hidden_paths" => Value::Array(value.split(',').map(|path| path.trim().into()).collect()),
            _ => Value::String(value),
        };
        table.insert(key.into(), value);
    }
    Ok(())
}

impl Config {
    pub fn new(table: Table) -> Result<Self> {
        let unknown = table.keys().find(|key| !KEYS.contains(&key.as_str()));
        ensure!(unknown.is_none(), "the configuration has the unknown key {}", unknown.unwrap());
        let config: Self = table.try_into().context("the configuration is not complete: run `cfbsidian setup`")?;
        check_public_url(&config.public_url)?;
        if let Some(url) = &config.note_publish_url {
            check_public_url(url).context("note_publish_url is not valid")?;
        }
        Ok(config)
    }

    /// The public URL without a slash at the end.
    pub fn origin(&self) -> String {
        self.public_url.origin().ascii_serialization()
    }

    /// The address and the token of note-publish, if both are there.
    pub fn note_publish(&self) -> Option<(&str, &str)> {
        Some((self.note_publish_url.as_ref()?.as_str(), self.note_publish_token.as_deref()?))
    }

    pub fn mcp_url(&self) -> String {
        format!("{}/mcp", self.origin())
    }
}

pub fn check_public_url(url: &Url) -> Result<()> {
    ensure!(
        url.has_host() && url.path() == "/" && url.query().is_none(),
        "the public URL must have only a scheme, a host, and a port"
    );
    ensure!(url.scheme() == "https" || is_loopback(url), "the public URL must start with https://");
    Ok(())
}

pub fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
        public_url = "https://notes.example.com"
        oidc_issuer = "https://auth.example.com"
        s3_endpoint = "https://s3.example.com"
        s3_bucket = "vault"
        s3_access_key_id = "id"
        s3_secret_access_key = "key"
        password = "from the file"
    "#;

    #[test]
    fn variables_replace_the_file() {
        let secret = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(secret.path(), "from a secret\n").unwrap();
        let mut table: Table = FILE.parse().unwrap();
        replace(&mut table, |name| match name {
            "CFBSIDIAN_READ_ONLY" => Some("true".into()),
            "CFBSIDIAN_SYNC_AFTER" => Some("5".into()),
            "CFBSIDIAN_HIDDEN_PATHS" => Some("Trash, My/Private".into()),
            "CFBSIDIAN_PASSWORD_FILE" => Some(secret.path().display().to_string()),
            _ => None,
        })
        .unwrap();
        let config = Config::new(table).unwrap();
        assert!(config.read_only);
        assert_eq!(config.sync_after, 5);
        assert_eq!(config.hidden_paths, ["Trash", "My/Private"]);
        assert_eq!(config.storage.password, "from a secret");
        assert_eq!(config.storage.s3_region, "auto");
    }

    #[test]
    fn mistakes_are_errors() {
        let config = |extra: &str| Config::new(format!("{extra}\n{FILE}").parse().unwrap());
        assert!(config("").is_ok());
        assert!(config("read_onli = true").is_err());
        assert!(Config::new(FILE.replace("https://notes", "http://notes").parse().unwrap()).is_err());
        assert!(Config::new(Table::new()).err().unwrap().to_string().contains("cfbsidian setup"));
    }
}
