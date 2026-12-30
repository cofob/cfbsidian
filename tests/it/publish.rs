use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::{
    Service,
    mcp::{Client, connect_as, fails, ok, read},
    note_publish::{Shared, TOKEN, router},
};

/// Starts a server that can publish, and a client with all rights.
async fn start(files: &[(&str, &str)]) -> (Service, Client, Shared, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let data = Shared::default();
    let router = router(data.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let config = format!("note_publish_url = '{url}'\nnote_publish_token = '{TOKEN}'\nsync_after = 0");
    let service = Service::start_with(files, &config).await;
    let client = connect_as(&service, &["write", "publish"], ProtocolVersion::V_2026_07_28).await;
    (service, client, data, url)
}

/// The content of the files of the newest version of a share that is not encrypted.
fn files(data: &Shared, share: i64) -> Vec<(String, String)> {
    let data = data.lock().unwrap();
    let version = data.versions[&share].last().unwrap();
    let file = |file: &Value| {
        let content = data.blobs[file["sha256"].as_str().unwrap()].clone();
        (file["path"].as_str().unwrap().to_owned(), String::from_utf8(content).unwrap())
    };
    version["files"].as_array().unwrap().iter().map(file).collect()
}

#[tokio::test]
async fn a_note_is_published_with_everything_that_it_shows() {
    let (service, client, data, url) = start(&[
        ("Work/Note.md", "---\ntags: a\n---\n# Title\nHello [[Private]] ![[Part]]\n![p](pic%20one.png) [[Other/doc.pdf|doc]] ![[Draw.excalidraw]]"),
        ("Work/Part.md", "---\nshare_link: https://x.example/s/abc#key\n---\npart ![[Note]] ![[deep.png]] ![[.hidden.png]]"),
        ("Work/pic one.png", "picture"),
        ("Work/.hidden.png", "hidden"),
        ("Other/doc.pdf", "document"),
        ("Other/deep.png", "deep"),
        ("Private.md", "private"),
        ("Draw.excalidraw.md", "drawing"),
    ])
    .await;
    let arguments = json!({ "path": "Note", "preview": true });
    let preview = ok(&client, "publish_note", arguments).await;
    assert_eq!((&preview["published"], &preview["url"]), (&json!(false), &Value::Null));
    assert!(data.lock().unwrap().shares.is_empty());

    let arguments = json!({ "path": "Note", "encrypted": false, "slug": "my-note", "history": "diff", "message": "m" });
    let result = ok(&client, "publish_note", arguments).await;
    assert_eq!((&result["url"], &result["version"]), (&json!(format!("{url}/s/my-note")), &json!(1)));
    assert_eq!(result["files"], preview["files"]);
    assert_eq!(result["skipped"][0]["path"], "Draw.excalidraw.md");

    let mut files = files(&data, 1);
    let manifest: Value = serde_json::from_str(&files.pop().unwrap().1).unwrap();
    files.sort();
    let paths: Vec<_> = files.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, ["Note.md", "Part.md", "_assets/Other/deep.png", "_assets/Other/doc.pdf", "pic one.png"]);
    // The key of another share does not leave the vault.
    assert_eq!(files[1].1, "part ![[Note]] ![[deep.png]] ![[.hidden.png]]");
    assert_eq!((&manifest["title"], &manifest["index"]), (&json!("Note"), &json!("Note.md")));
    let links = json!({
        "Note.md": { "Part": "Part.md", "pic one.png": "pic one.png", "Other/doc.pdf": "_assets/Other/doc.pdf" },
        "Part.md": { "Note": "Note.md", "deep.png": "_assets/Other/deep.png" },
    });
    assert_eq!(manifest["links"], links);
    assert_eq!(data.lock().unwrap().shares[&1]["description"], "Hello Private doc");

    let text = service.text("Work/Note.md").await.unwrap();
    assert!(text.starts_with(&format!("---\ntags: a\nshare_link: {url}/s/my-note\n---\n# Title\n")), "{text}");
}

#[tokio::test]
async fn an_encrypted_note_keeps_its_link() {
    let (service, client, data, url) = start(&[("a.md", "secret text ![[b.png]]"), ("b.png", "picture")]).await;
    let first = ok(&client, "publish_note", json!({ "path": "a" })).await;
    let link = first["url"].as_str().unwrap();
    let key = link.strip_prefix(&format!("{url}/s/random1#")).unwrap();
    assert_eq!(key.len(), 43);
    {
        let data = data.lock().unwrap();
        assert_eq!(data.shares[&1]["title"], Value::Null);
        assert!(data.versions[&1][0]["title"].is_null());
        let has = |needle: &str| {
            data.blobs.values().any(|blob| blob.windows(needle.len()).any(|part| part == needle.as_bytes()))
        };
        assert!(!has("secret") && !has("picture") && !has("a.md"));
        assert_eq!(data.uploads, 3);
    }
    assert_eq!(service.text("a.md").await.unwrap(), format!("---\nshare_link: {link}\n---\nsecret text ![[b.png]]"));

    // Only the note and the manifest are new. The link in the note is not a part of the published text.
    ok(&client, "append_note", json!({ "path": "a", "text": "more" })).await;
    let second = ok(&client, "publish_note", json!({ "path": "a" })).await;
    assert_eq!((&second["url"], &second["version"]), (&first["url"], &json!(2)));
    assert_eq!(data.lock().unwrap().uploads, 5);

    let shares = ok(&client, "list_shares", json!({})).await["shares"].clone();
    assert_eq!(
        (&shares[0]["path"], &shares[0]["url"], &shares[0]["latest_version"]),
        (&json!("a.md"), &first["url"], &json!(2))
    );
    for (arguments, message) in [
        (json!({ "path": "a", "encrypted": false }), "encryption of a share cannot change"),
        (json!({ "path": "a", "slug": "new" }), "update_share"),
        (json!({ "path": "b.png" }), "not a text file"),
        (json!({ "path": "a", "history": "all" }), "none, list, or diff"),
    ] {
        assert!(fails(&client, "publish_note", arguments).await.contains(message), "{message}");
    }

    let moved = ok(&client, "update_share", json!({ "path": "a", "slug": "short", "history": "list" })).await;
    assert_eq!(moved["url"], format!("{url}/s/short#{key}"));
    assert_eq!(data.lock().unwrap().shares[&1]["history_mode"], "list");
    ok(&client, "move_file", json!({ "path": "a", "new_path": "x/new" })).await;
    assert_eq!(ok(&client, "publish_note", json!({ "path": "new" })).await["url"], moved["url"]);

    let deleted = ok(&client, "delete_note", json!({ "path": "new" })).await;
    assert_eq!(deleted["still_published"], moved["url"]);
}

#[tokio::test]
async fn a_note_goes_offline() {
    let (service, client, data, _) = start(&[("a.md", "text")]).await;
    ok(&client, "publish_note", json!({ "path": "a" })).await;
    ok(&client, "unpublish_note", json!({ "path": "a" })).await;
    assert!(data.lock().unwrap().shares.is_empty());
    assert_eq!(service.text("a.md").await.unwrap(), "text");
    assert!(fails(&client, "unpublish_note", json!({ "path": "a" })).await.contains("not published"));

    // The owner deleted the share on the site.
    ok(&client, "publish_note", json!({ "path": "a" })).await;
    data.lock().unwrap().shares.clear();
    ok(&client, "unpublish_note", json!({ "path": "a" })).await;
    assert_eq!(service.text("a.md").await.unwrap(), "text");
}

#[tokio::test]
async fn mistakes_do_not_leave_shares() {
    let (service, client, data, url) = start(&[("a.md", "text")]).await;
    data.lock().unwrap().refuse_commits = true;
    assert!(fails(&client, "publish_note", json!({ "path": "a" })).await.contains("no space"));
    assert!(data.lock().unwrap().shares.is_empty());
    assert_eq!(service.text("a.md").await.unwrap(), "text");
    data.lock().unwrap().refuse_commits = false;

    ok(&client, "publish_note", json!({ "path": "a" })).await;
    let copy = service.text("a.md").await.unwrap();
    service.save("copy.md", &copy).await;
    ok(&client, "vault_sync", json!({})).await;
    for path in ["a", "copy"] {
        for tool in ["publish_note", "unpublish_note"] {
            let error = fails(&client, tool, json!({ "path": path })).await;
            assert!(error.contains("a.md") && error.contains("copy.md"), "{error}");
        }
    }
    service.save("copy.md", &format!("---\nshare_link: {url}/s/random1#wrong\n---\n")).await;
    service.device.delete("a.md").await.unwrap();
    ok(&client, "vault_sync", json!({})).await;
    assert!(fails(&client, "publish_note", json!({ "path": "copy" })).await.contains("no valid key"));
}

#[tokio::test]
async fn publishing_needs_its_own_right() {
    let (service, _, data, _) = start(&[("a.md", "text")]).await;
    let page = service.consent_page().await;
    assert!(page.contains(r#"name="publish" value="1">"#) && page.contains(r#"name="write" value="1" checked>"#));
    for (rights, count) in [(&["write"][..], 18), (&["publish"], 13), (&[], 10)] {
        let client = connect_as(&service, rights, ProtocolVersion::V_2026_07_28).await;
        let tools = client.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), count, "{rights:?}");
        let arguments = json!({ "path": "a.md" }).as_object().unwrap().clone();
        let call = CallToolRequestParams::new("publish_note").with_arguments(arguments);
        assert_eq!(client.call_tool(call).await.is_ok(), rights.contains(&"publish"));
    }
    assert_eq!(data.lock().unwrap().shares.len(), 1);

    let (_, text) =
        read(&connect_as(&service, &[], ProtocolVersion::V_2025_11_25).await, json!({ "path": "a.md" })).await;
    assert!(text.contains("share_link"));
}
