use std::{ops::Deref, sync::Arc, time::Instant};

use tokio::sync::Mutex;

use crate::{
    bucket::Bucket,
    config::Config,
    database::Database,
    db::{Db, sql},
    error::Result,
    http::Http,
    path::Rules,
    publish::Api,
};

/// Old texts stay for this time.
const HISTORY_DAYS: i64 = 90;

pub struct State {
    pub config: Config,
    pub db: Db,
    pub http: Http,
    pub bucket: Bucket,
    pub rules: Rules,
    /// None if the configuration has no token.
    pub note_publish: Option<Api>,
    /// Only one change of the bucket or of the index at a time. The value is the start of the last complete sync.
    pub changes: Mutex<Option<Instant>>,
}

#[derive(Clone)]
pub struct App(Arc<State>);

impl Deref for App {
    type Target = State;
    fn deref(&self) -> &State {
        &self.0
    }
}

impl App {
    pub fn open(config: Config) -> anyhow::Result<Self> {
        let bucket = Bucket::new(&config.storage)?;
        Self::with_bucket(config, bucket)
    }

    pub fn with_bucket(config: Config, bucket: Bucket) -> anyhow::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&config.data_dir)?;
        let file = config.data_dir.join("cfbsidian.db");
        let db = Db::new(Database::open(&file)?);
        // It has the text of all notes.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        let rules = Rules::new(&config.hidden_paths);
        let note_publish = config.note_publish().map(|(url, token)| Api::new(url, token)).transpose()?;
        Ok(Self(Arc::new(State {
            config,
            db,
            http: Http::new()?,
            bucket,
            rules,
            note_publish,
            changes: Mutex::default(),
        })))
    }

    /// Deletes rows that are too old.
    pub async fn clean_up(&self) -> Result<()> {
        let old = |table: &str| sql!(format!("DELETE FROM {table} WHERE expires_at < unixepoch()"));
        let mut statements: Vec<_> =
            ["session", "login_flow", "ticket", "oauth_request", "oauth_code", "oauth_token"].map(old).into();
        statements.extend([
            sql!("DELETE FROM change WHERE at < unixepoch() - ? * 86400", HISTORY_DAYS),
            sql!("DELETE FROM revision WHERE replaced_at < unixepoch() - ? * 86400", HISTORY_DAYS),
            sql!(
                "DELETE FROM oauth_grant WHERE NOT EXISTS (SELECT 1 FROM oauth_token WHERE grant_id = oauth_grant.id)
                AND NOT EXISTS (SELECT 1 FROM oauth_code WHERE grant_id = oauth_grant.id)"
            ),
            sql!(
                "DELETE FROM oauth_client WHERE created_at < unixepoch() - 86400
                AND NOT EXISTS (SELECT 1 FROM oauth_grant WHERE client_id = oauth_client.id)
                AND NOT EXISTS (SELECT 1 FROM oauth_request WHERE client_id = oauth_client.id)"
            ),
        ]);
        self.db.batch(statements).await.map(drop)
    }
}
