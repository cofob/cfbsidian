//! `cfbsidian setup`: asks for the settings and writes the configuration.

use std::{
    io::{BufRead, IsTerminal, Read, Write},
    path::Path,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use inquire::{Confirm, Text, validator::Validation};
use toml::Table;
use url::Url;

use crate::{
    bucket::Bucket,
    config::{self, Config, check_public_url, is_in_environment},
    publish::Api,
    remotely_save::{Found, import},
};

const STORAGE: [&str; 6] =
    ["s3_endpoint", "s3_region", "s3_bucket", "s3_prefix", "s3_access_key_id", "s3_secret_access_key"];

pub async fn run(file: &Path) -> Result<()> {
    let mut config = config::read(file)?;
    if std::io::stdin().is_terminal() {
        ask(&mut config)?;
    } else {
        // For scripts: one link in each line. All other settings must be there already.
        for line in std::io::stdin().lock().lines() {
            let line = line?;
            if !line.trim().is_empty() {
                report(&import(&line, &mut config)?, &config);
            }
        }
    }
    // The server will also have the environment.
    let mut complete = config.clone();
    config::replace(&mut complete, config::variable)?;
    let checked = Config::new(complete)?;
    println!("Reading the bucket…");
    if let Err(error) = check(&checked).await {
        eprintln!("This configuration does not work: {error:#}");
        let save = std::io::stdin().is_terminal()
            && Confirm::new("Save the configuration nevertheless?").with_default(false).prompt()?;
        ensure!(save, "nothing was saved");
    }
    write(file, &config)?;
    println!("Saved {}. Start the server with `cfbsidian serve`.", file.display());
    if checked.owner_sub.is_none() {
        println!("Then sign in one time at {} to see your ID, and run the setup again.", checked.origin());
    }
    Ok(())
}

fn ask(config: &mut Table) -> Result<()> {
    links(config)?;
    let keys = Confirm::new("Use the S3 keys of the plugin?").with_default(true).with_help_message(
        "A separate key for this server is better: you can revoke it without a change on your devices",
    );
    if !keys.prompt()? {
        text(config, "s3_access_key_id", "Access key ID", None)?;
        secret(config, "s3_secret_access_key", "Secret access key")?;
    }
    if !is_in_environment("public_url") {
        public_url(config)?;
    }
    text(config, "oidc_issuer", "OpenID Connect issuer", Some("https://auth.example.com/realms/main"))?;
    if value(config, "oidc_client_id").is_empty() {
        config.insert("oidc_client_id".into(), "cfbsidian".into());
    }
    text(config, "oidc_client_id", "Client ID", None)?;
    secret(config, "oidc_client_secret", "Client secret")?;
    note_publish(config)?;
    if is_in_environment("owner_sub") {
        return Ok(());
    }
    let owner = Text::new("ID of your account (the claim `sub`)")
        .with_initial_value(value(config, "owner_sub"))
        .with_help_message("Leave it empty if you do not know it. The sign-in page will show it")
        .prompt()?;
    match owner.trim() {
        "" => drop(config.remove("owner_sub")),
        owner => drop(config.insert("owner_sub".into(), owner.into())),
    }
    Ok(())
}

/// Without a token, agents cannot publish notes.
fn note_publish(config: &mut Table) -> Result<()> {
    if !is_in_environment("note_publish_url") {
        let url = Text::new("Address of note-publish")
            .with_placeholder("https://note.example.com")
            .with_initial_value(value(config, "note_publish_url"))
            .with_help_message("Leave it empty if agents must not publish notes")
            .prompt()?;
        if url.trim().is_empty() {
            config.remove("note_publish_url");
            config.remove("note_publish_token");
            return Ok(());
        }
        config.insert("note_publish_url".into(), url.trim().into());
    }
    secret(config, "note_publish_token", "Token of note-publish, from its page with tokens")
}

fn public_url(config: &mut Table) -> Result<()> {
    let url = Text::new("Public URL")
        .with_placeholder("https://notes.example.com")
        .with_initial_value(value(config, "public_url"))
        .with_validator(|value: &str| {
            let result = Url::parse(value).context("this is not a URL").and_then(|url| check_public_url(&url));
            Ok(result.map_or_else(|error| Validation::Invalid(error.to_string().into()), |()| Validation::Valid))
        })
        .prompt()?;
    config.insert("public_url".into(), url.into());
    Ok(())
}

/// Asks for links until the storage and the password are known.
fn links(config: &mut Table) -> Result<()> {
    println!("In Obsidian, open the settings of Remotely Save, and go to \"Import and Export Partial Settings\".");
    println!("Copy the link of \"Export Basic And Advanced Part\", and the link of \"Export S3 Part\".");
    println!("The links contain your keys, so this program does not show them.\n");
    loop {
        let has_storage = STORAGE.iter().all(|key| config.contains_key(*key));
        let has_password = config.contains_key("password");
        let complete = has_storage && has_password;
        let question = match (has_storage, has_password) {
            (false, false) => "First link",
            (true, false) => "Link of the basic and advanced part",
            (false, true) => "Link of the S3 part",
            (true, true) => "Another link, or Enter to go on",
        };
        let link = hidden(question)?;
        if link.trim().is_empty() {
            if complete {
                return Ok(());
            }
            continue;
        }
        match import(&link, config) {
            Ok(found) => report(&found, config),
            Err(error) => eprintln!("  {error:#}"),
        }
        if STORAGE.iter().all(|key| config.contains_key(*key)) && config.contains_key("password") && !complete {
            return Ok(());
        }
    }
}

fn report(found: &Found, config: &Table) {
    match found {
        Found::Storage => println!(
            "  Storage: bucket {} at {}, prefix \"{}\"",
            value(config, "s3_bucket"),
            value(config, "s3_endpoint"),
            value(config, "s3_prefix")
        ),
        Found::Password => println!("  Password: found, the encryption is rclone-base64"),
    }
}

/// Reads one line without showing it. The line input of a terminal ends after 4096 bytes, and the prompts of `inquire`
/// lose parts of a long text, but a link can have some thousand characters.
fn hidden(question: &str) -> Result<String> {
    struct Raw;
    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }

    print!("? {question}: ");
    std::io::stdout().flush()?;
    let mut terminal = std::fs::File::open("/dev/tty").context("there is no terminal")?;
    crossterm::terminal::enable_raw_mode()?;
    let raw = Raw;
    let mut line = Vec::new();
    let mut buffer = [0; 4096];
    let result = loop {
        let count = terminal.read(&mut buffer)?;
        if count == 0 {
            break Err(anyhow!("the terminal is closed"));
        }
        if let Some(result) = add_input(&mut line, &buffer[..count]) {
            break result;
        }
    };
    drop(raw);
    println!("{}", if line.is_empty() { "" } else { "(hidden)" });
    result?;
    String::from_utf8(line).context("the text is not valid")
}

/// Adds keys to a line. Returns a result at its end.
fn add_input(line: &mut Vec<u8>, keys: &[u8]) -> Option<Result<()>> {
    const CONTROL_C: u8 = 3;
    const CONTROL_D: u8 = 4;
    const CONTROL_U: u8 = 21;
    for &key in keys {
        match key {
            b'\r' | b'\n' => return Some(Ok(())),
            CONTROL_C | CONTROL_D => return Some(Err(anyhow!("the setup was stopped"))),
            CONTROL_U => line.clear(),
            // Backspace removes one character, which can have several bytes.
            8 | 127 => while line.pop().is_some_and(|byte| byte & 0xc0 == 0x80) {},
            key if key >= b' ' => line.push(key),
            _ => {}
        }
    }
    None
}

fn value<'a>(config: &'a Table, key: &str) -> &'a str {
    config.get(key).and_then(|value| value.as_str()).unwrap_or_default()
}

fn text(config: &mut Table, key: &str, question: &str, example: Option<&str>) -> Result<()> {
    if is_in_environment(key) {
        return Ok(());
    }
    let mut prompt = Text::new(question)
        .with_initial_value(value(config, key))
        .with_validator(inquire::required!("a value is necessary"));
    prompt.placeholder = example;
    let answer = prompt.prompt()?.trim().to_owned();
    config.insert(key.into(), answer.into());
    Ok(())
}

/// Enter keeps the old value.
fn secret(config: &mut Table, key: &str, question: &str) -> Result<()> {
    if is_in_environment(key) {
        return Ok(());
    }
    let keep = if config.contains_key(key) { " (Enter keeps the old one)" } else { "" };
    let answer = hidden(&format!("{question}{keep}"))?;
    if !answer.trim().is_empty() {
        config.insert(key.into(), answer.trim().into());
    }
    Ok(())
}

/// Only one user can read the new file: the owner of the old file or of the folder. So the setup also works as root for
/// a service with its own user. The new file replaces the old one in one step.
fn write(file: &Path, config: &Table) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, fchown};

    let name = file.file_name().context("the configuration needs a file name")?.to_string_lossy();
    let new = file.with_file_name(format!(".{name}.new"));
    let result = (|| {
        let _ = std::fs::remove_file(&new);
        let folder = file.parent().filter(|folder| !folder.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let owner = std::fs::metadata(file).or_else(|_| std::fs::metadata(folder))?;
        let mut output = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        if output.metadata()?.uid() != owner.uid() {
            fchown(&output, Some(owner.uid()), Some(owner.gid()))?;
        }
        output.write_all(toml::to_string(config)?.as_bytes())?;
        output.sync_all()?;
        std::fs::rename(&new, file)?;
        anyhow::Ok(())
    })();
    result.with_context(|| format!("cannot write {}", file.display()))
}

/// Reads the bucket and changes nothing.
pub async fn check(config: &Config) -> Result<()> {
    let bucket = Bucket::new(&config.storage)?;
    let objects = bucket.list().await.context("cannot list the files")?;
    let count = |filter: &dyn Fn(&str) -> bool| objects.iter().filter(|object| filter(&object.path)).count();
    let notes = count(&|path| path.ends_with(".md"));
    let hidden = count(&|path| crate::path::Rules::new(&config.hidden_paths).is_hidden(path));
    let size: u64 = objects.iter().map(|object| object.size).sum();
    println!("  {} files with {} MB: {notes} notes, {hidden} hidden", objects.len(), size / 1_000_000);
    let Some(object) = objects.iter().filter(|object| object.path.ends_with(".md")).min_by_key(|object| object.size)
    else {
        return Ok(());
    };
    let file = bucket.get(&object.path).await?.context("a file disappeared")?;
    ensure!(file.object.version == object.version, "the storage sends different ETags for the same file");
    println!("  The names and the content are readable with this password");
    check_note_publish(config).await?;
    Ok(())
}

async fn check_note_publish(config: &Config) -> Result<()> {
    let Some((url, token)) = config.note_publish() else {
        println!("  Agents cannot publish notes, because there is no token of note-publish");
        return Ok(());
    };
    match Api::new(url, token)?.me().await {
        Ok(name) => println!("  Agents with the right to publish can use {url} as {name}"),
        Err(error) => bail!("note-publish does not work: {error}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn hidden_input_has_simple_keys() {
        let mut line = Vec::new();
        assert!(add_input(&mut line, "old\x15ключb".as_bytes()).is_none());
        assert!(add_input(&mut line, b"\x7f\x7f1\x1b").is_none());
        assert!(add_input(&mut line, b"\rrest").unwrap().is_ok());
        assert_eq!(line, "клю1".as_bytes());
        assert!(add_input(&mut line, b"\x03").unwrap().is_err());
    }

    #[test]
    fn only_the_user_can_read_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "old = true").unwrap();
        let config: Table = "password = 'a \"b\" \\ я'\nread_only = true".parse().unwrap();
        write(&file, &config).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(crate::config::load(&file).unwrap(), config);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
