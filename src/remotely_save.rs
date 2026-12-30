//! The links that the plugin Remotely Save makes for its settings: `obsidian://remotely-save?func=settings&data=…`.
//! One link has the storage, and another one has the password.

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use toml::Table;
use url::Url;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    s3: Option<S3>,
    service_type: Option<String>,
    password: Option<String>,
    encryption_method: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct S3 {
    s3_endpoint: String,
    s3_region: String,
    #[serde(rename = "s3AccessKeyID")]
    s3_access_key_id: String,
    s3_secret_access_key: String,
    s3_bucket_name: String,
    #[serde(default)]
    remote_prefix: String,
}

/// What a link had.
#[derive(Debug, PartialEq)]
pub enum Found {
    Storage,
    Password,
}

/// Copies the settings of a link into the configuration.
pub fn import(link: &str, config: &mut Table) -> Result<Found> {
    let url = Url::parse(link.trim()).context("this is not a link")?;
    ensure!(
        url.scheme() == "obsidian" && url.host_str() == Some("remotely-save"),
        "the link must start with obsidian://remotely-save"
    );
    let field = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value);
    ensure!(field("func").as_deref() == Some("settings"), "the link has no settings");
    let data = field("data").context("the link has no settings")?;
    // The error of the parser could show a part of a secret.
    let Ok(settings) = serde_json::from_str::<Settings>(&data) else { bail!("the link is damaged or not complete") };

    let mut set = |key: &str, value: String| config.insert(key.into(), value.into());
    if let Some(s3) = settings.s3 {
        ensure!(!s3.s3_bucket_name.is_empty(), "the plugin does not use S3");
        set("s3_endpoint", endpoint(&s3.s3_endpoint));
        set("s3_region", s3.s3_region);
        set("s3_bucket", s3.s3_bucket_name);
        set("s3_prefix", prefix(&s3.remote_prefix));
        set("s3_access_key_id", s3.s3_access_key_id);
        set("s3_secret_access_key", s3.s3_secret_access_key);
        return Ok(Found::Storage);
    }
    let Some(password) = settings.password else {
        bail!("the link is for another storage, but only S3 works here");
    };
    match settings.service_type.as_deref() {
        Some("s3") => {}
        other => bail!("the plugin uses the storage {}, but only S3 works here", other.unwrap_or("unknown")),
    }
    ensure!(!password.is_empty(), "the plugin has no encryption password, but this server needs one");
    match settings.encryption_method.as_deref() {
        Some("rclone-base64") => {}
        other => bail!("the plugin encrypts with {}, but only rclone-base64 works here", other.unwrap_or("unknown")),
    }
    set("password", password);
    Ok(Found::Password)
}

fn endpoint(value: &str) -> String {
    let value = value.trim().trim_end_matches('/');
    if value.contains("://") { value.to_owned() } else { format!("https://{value}") }
}

/// Without a slash at the start, and with one at the end.
fn prefix(value: &str) -> String {
    match value.trim().trim_matches('/') {
        "" | "." => String::new(),
        value => format!("{value}/"),
    }
}

#[cfg(test)]
pub mod tests {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    use serde_json::{Value, json};

    use super::*;

    /// Makes a link as the plugin does it.
    pub fn link(settings: &Value) -> String {
        let encode = |text: &str| utf8_percent_encode(text, NON_ALPHANUMERIC).to_string();
        let (vault, data) = (encode("Мои заметки"), encode(&settings.to_string()));
        format!("obsidian://remotely-save?func=settings&version=0.5.25&vault={vault}&data={data}")
    }

    pub fn storage() -> Value {
        json!({ "s3": {
            "s3Endpoint": "account.eu.r2.cloudflarestorage.com/", "s3Region": "us-east-1", "s3AccessKeyID": "id",
            "s3SecretAccessKey": "a+b/c=", "s3BucketName": "vault", "bypassCorsLocally": true, "remotePrefix": "/notes",
        }})
    }

    pub fn basic() -> Value {
        json!({ "password": "p+&=% \"пароль\"", "serviceType": "s3", "encryptionMethod": "rclone-base64", "lang": "auto" })
    }

    #[test]
    fn two_links_make_a_configuration() {
        for order in [[storage(), basic()], [basic(), storage()]] {
            let mut config = Table::new();
            let found = order.map(|settings| import(&link(&settings), &mut config).unwrap());
            assert!(found.contains(&Found::Storage) && found.contains(&Found::Password));
            let value = |key: &str| config[key].as_str().unwrap();
            assert_eq!(value("s3_endpoint"), "https://account.eu.r2.cloudflarestorage.com");
            assert_eq!(value("s3_region"), "us-east-1");
            assert_eq!(value("s3_prefix"), "notes/");
            assert_eq!(value("s3_secret_access_key"), "a+b/c=");
            assert_eq!(value("password"), "p+&=% \"пароль\"");
        }
    }

    #[test]
    fn other_links_are_refused() {
        let change = |key: &str, value: &str| {
            let mut settings = basic();
            settings[key] = value.into();
            link(&settings)
        };
        for (link, message) in [
            (change("encryptionMethod", "openssl-base64"), "openssl-base64"),
            (change("serviceType", "webdav"), "webdav"),
            (change("password", ""), "no encryption password"),
            (link(&json!({ "webdav": {} })), "another storage"),
            ("https://example.com/?func=settings".into(), "obsidian://remotely-save"),
            ("obsidian://remotely-save-cb?func=settings&data={}".into(), "obsidian://remotely-save"),
            ("obsidian://remotely-save?func=settings&data=%7B%22password%22%3A%22secr".into(), "damaged"),
            ("hello".into(), "not a link"),
        ] {
            let mut config = Table::new();
            let error = import(&link, &mut config).unwrap_err().to_string();
            assert!(error.contains(message), "{error}");
            assert!(config.is_empty() && !error.contains("secr"));
        }
    }
}
