//! The pages for the owner: the approval of a client, and the list of connections. They need no scripts.

use axum::{
    Router,
    extract::{Path, State},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use http::{StatusCode, header};

use crate::{
    app::App,
    auth,
    error::Result,
    oauth::{self, Connection, Consent, Rights},
};

pub fn router(app: &App) -> Router<App> {
    let file = |mime: &'static str, content: &'static [u8]| {
        get(move || async move {
            ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=86400")], content)
        })
    };
    Router::new()
        .route("/", get(connections))
        .route("/consent/{id}", get(consent).post(oauth::decide))
        .route("/connections/{id}/delete", post(oauth::disconnect))
        .route_layer(middleware::from_fn_with_state(app.clone(), auth::require_owner))
        .route("/style.css", file("text/css", include_bytes!("../assets/design-system.css")))
        .route("/fonts/Manrope.woff2", file("font/woff2", include_bytes!("../assets/Manrope.woff2")))
        .route("/icon.svg", file("image/svg+xml", include_bytes!("../assets/icon.svg")))
}

/// For all text that comes from other programs.
fn escape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            '\'' => result.push_str("&#39;"),
            c => result.push(c),
        }
    }
    result
}

fn page(title: &str, content: &str) -> Html<String> {
    let title = escape(title);
    Html(format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<link rel="icon" href="/icon.svg">
<link rel="stylesheet" href="/style.css">
</head>
<body class="cf-app-shell">
<main class="cf-container" data-size="narrow">
<section class="cf-section">
<div class="cf-stack" data-gap="lg">
<h1 class="cf-heading" data-level="1" data-size="2xl">{title}</h1>
{content}
</div>
</section>
</main>
</body>
</html>
"#
    ))
}

fn alert(title: &str, text: &str) -> String {
    format!(
        r#"<div class="cf-alert" data-tone="warning" role="status"><div class="cf-alert__content">
<p class="cf-alert__title">{}</p><div class="cf-alert__description">{}</div></div></div>"#,
        escape(title),
        escape(text)
    )
}

fn checkbox(name: &str, checked: bool, text: &str) -> String {
    let checked = if checked { " checked" } else { "" };
    format!(
        r#"<label class="cf-checkbox"><input type="checkbox" name="{name}" value="1"{checked}>
<span class="cf-checkbox__control" aria-hidden="true"></span>
<span class="cf-checkbox__content"><span>{}</span></span></label>"#,
        escape(text)
    )
}

async fn consent(State(app): State<App>, Path(id): Path<String>) -> Result<Response> {
    let Consent { client, verified_host, redirect_to, loopback, rights } = match oauth::consent(&app, &id).await {
        Ok(consent) => consent,
        Err(error) => return Ok(problem(StatusCode::BAD_REQUEST, "This request is not valid", &error.to_string())),
    };
    let identity = match verified_host {
        Some(host) => format!("Published by {host}"),
        None => "Not verified. The app chose its name itself.".into(),
    };
    let warning = if loopback {
        let text = "Continue only if you started the connection yourself a moment ago.";
        alert("This is a program on your device", text)
    } else {
        String::new()
    };
    let write = if rights.write {
        checkbox("write", true, "Allow to create, change, move, and delete notes")
    } else {
        String::new()
    };
    let publish = match &app.note_publish {
        Some(api) if rights.publish => {
            let host = api.url.trim_start_matches("https://");
            checkbox("publish", false, &format!("Allow to publish notes on {host}, for everybody with the link"))
        }
        _ => String::new(),
    };
    let content = format!(
        r#"<p class="cf-text">It can read all notes and attachments of your vault.</p>
<dl class="cf-description-list">
<div><dt>Identity</dt><dd>{}</dd></div>
<div><dt>Sends the answer to</dt><dd>{}</dd></div>
</dl>
{warning}
<form method="post"><div class="cf-stack" data-gap="lg">
{write}
{publish}
<div class="cf-inline" data-gap="sm">
<button class="cf-button" type="submit" name="allow" value="true">Connect</button>
<button class="cf-button" data-variant="secondary" type="submit" name="allow" value="false">Refuse</button>
</div></div></form>"#,
        escape(&identity),
        escape(&redirect_to)
    );
    Ok(page(&format!("Connect {client}?"), &content).into_response())
}

async fn connections(State(app): State<App>) -> Result<Html<String>> {
    let connections = oauth::connections(&app).await?;
    let date = |seconds: i64| {
        let time = jiff::Timestamp::from_second(seconds).unwrap_or_default();
        time.strftime("%Y-%m-%d").to_string()
    };
    let row = |connection: &Connection| {
        format!(
            r#"<tr><th scope="row">{}</th><td>{}</td><td>{}</td><td>{}</td><td>
<form method="post" action="/connections/{}/delete">
<button class="cf-button" data-variant="secondary" data-size="sm" type="submit">Disconnect</button></form></td></tr>"#,
            escape(&connection.client),
            match Rights::new(&connection.scope) {
                Rights { write: true, publish: true } => "Read, write, and publish",
                Rights { write: true, publish: false } => "Read and write",
                Rights { write: false, publish: true } => "Read and publish",
                Rights { write: false, publish: false } => "Read",
            },
            date(connection.created_at),
            connection.last_used_at.map_or("Never".into(), date),
            connection.id
        )
    };
    let table = if connections.is_empty() {
        r#"<p class="cf-text" data-tone="muted">No connections</p>"#.into()
    } else {
        format!(
            r#"<div class="cf-table-container" role="group" aria-label="Connections" tabindex="0">
<table class="cf-table" aria-label="Connections"><thead><tr><th scope="col">Client</th><th scope="col">Access</th>
<th scope="col">Since</th><th scope="col">Last use</th><th scope="col"></th></tr></thead>
<tbody>{}</tbody></table></div>"#,
            connections.iter().map(row).collect::<String>()
        )
    };
    let content = format!(
        r#"<p class="cf-text">Add <code class="cf-code">{}</code> to your MCP client.</p>
{table}
<form method="post" action="/auth/logout">
<button class="cf-button" data-variant="secondary" type="submit">Sign out</button></form>"#,
        escape(&app.config.mcp_url())
    );
    Ok(page("Connections", &content))
}

pub fn not_owner(subject: &str) -> Response {
    let content = format!(
        r#"<p class="cf-text">If this is your vault, set <code class="cf-code">owner_sub</code> to the ID of your account
and start the server again.</p>
<dl class="cf-description-list"><div><dt>ID</dt><dd><code class="cf-code">{}</code></dd></div></dl>"#,
        escape(subject)
    );
    (StatusCode::FORBIDDEN, page("This account is not the owner", &content)).into_response()
}

pub fn signed_out() -> Html<String> {
    page("Signed out", r#"<div><a class="cf-button" href="/">Sign in</a></div>"#)
}

fn problem(status: StatusCode, title: &str, text: &str) -> Response {
    (status, page(title, &format!(r#"<p class="cf-text">{}</p>"#, escape(text)))).into_response()
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_cannot_add_html() {
        let page = super::page("Connect <img src=x>?", "").0;
        assert!(page.contains("Connect &lt;img src=x&gt;?") && !page.contains("<img"));
    }
}
