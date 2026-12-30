use std::path::PathBuf;

use cfbsidian::{
    app::App,
    config::{self, Config},
    router, set_up_tls, setup, work,
};
use clap::{Parser, Subcommand};
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

/// An MCP server for an Obsidian vault that Remotely Save keeps in an encrypted S3 bucket.
///
/// Environment variables replace the values of the configuration file. For example, CFBSIDIAN_S3_BUCKET replaces
/// `s3_bucket`, and CFBSIDIAN_PASSWORD_FILE names a file with the `password`.
#[derive(Parser)]
#[command(version)]
struct Options {
    /// The configuration file
    #[arg(long, short, global = true, env = "CFBSIDIAN_CONFIG", default_value = "config.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Asks for the links of Remotely Save and for all other settings, and writes the configuration file
    ///
    /// Without a terminal, it reads one link from each line of the standard input.
    Setup,
    /// Tests the keys and the password, and changes nothing
    Check,
    /// Starts the server
    Serve,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
    set_up_tls();
    let options = Options::parse();
    match options.command {
        Command::Setup => setup::run(&options.config).await,
        Command::Check => setup::check(&Config::new(config::load(&options.config)?)?).await,
        Command::Serve => serve(Config::new(config::load(&options.config)?)?).await,
    }
}

async fn serve(config: Config) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    let app = App::open(config)?;
    tracing::info!("listening on {} for {}", listener.local_addr()?, app.config.origin());
    if app.config.owner_sub.is_none() {
        tracing::warn!("owner_sub is not set, so nobody can sign in. Sign in one time to see your ID.");
    }
    tokio::spawn(work(app.clone()));
    let mut terminate = signal(SignalKind::terminate())?;
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
        })
        .await?;
    Ok(())
}
