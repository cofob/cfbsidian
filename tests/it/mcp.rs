use base64::{Engine, prelude::BASE64_STANDARD};
use rmcp::{
    ClientLifecycleMode, ClientServiceExt, RoleClient,
    model::{CallToolRequestParams, CallToolResult, ClientConfig, ContentBlock, ProtocolVersion},
    service::RunningService,
    transport::{StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig},
};
use serde_json::{Value, json};

use crate::{Service, json};

const NEW: ProtocolVersion = ProtocolVersion::V_2026_07_28;

pub type Client = RunningService<RoleClient, ClientConfig>;

async fn connect_with(service: &Service, write: bool, version: ProtocolVersion) -> Client {
    connect_as(service, if write { &["write"] } else { &[] }, version).await
}

pub async fn connect_as(service: &Service, rights: &[&str], version: ProtocolVersion) -> Client {
    let config = StreamableHttpClientTransportConfig::with_uri(format!("{}/mcp", service.url))
        .auth_header(service.access_token(rights).await);
    // Old clients start with `initialize`, new ones with `server/discover`.
    let mode = match version == ProtocolVersion::V_2026_07_28 {
        true => ClientLifecycleMode::Discover { preferred_versions: vec![version.clone()] },
        false => ClientLifecycleMode::Initialize,
    };
    let info = ClientConfig::default().with_protocol_version(version);
    info.serve_with_lifecycle(StreamableHttpClientTransport::from_config(config), mode).await.unwrap()
}

pub async fn call(client: &Client, name: &'static str, arguments: Value) -> CallToolResult {
    let arguments = arguments.as_object().unwrap().clone();
    client.call_tool(CallToolRequestParams::new(name).with_arguments(arguments)).await.unwrap()
}

/// Calls a tool that must succeed, and returns its structured result.
pub async fn ok(client: &Client, name: &'static str, arguments: Value) -> Value {
    let result = call(client, name, arguments).await;
    assert_ne!(result.is_error, Some(true), "{name}: {result:?}");
    result.structured_content.unwrap()
}

/// Calls a tool that must fail, and returns its message.
pub async fn fails(client: &Client, name: &'static str, arguments: Value) -> String {
    let result = call(client, name, arguments).await;
    assert_eq!(result.is_error, Some(true), "{name}: {result:?}");
    block(&result, 0)
}

pub fn block(result: &CallToolResult, index: usize) -> String {
    result.content[index].as_text().unwrap().text.clone()
}

/// Returns the information about a note, and its text.
pub async fn read(client: &Client, arguments: Value) -> (Value, String) {
    let result = call(client, "read_note", arguments).await;
    assert_ne!(result.is_error, Some(true), "{result:?}");
    (serde_json::from_str(&block(&result, 0)).unwrap(), block(&result, 1))
}

pub async fn connect(service: &Service) -> Client {
    connect_with(service, true, NEW).await
}

#[tokio::test]
async fn tools_work_with_old_and_new_protocols() {
    for version in [NEW, ProtocolVersion::V_2025_11_25] {
        let service = Service::start(&[("Старая.md", "# Привет\nтекст")]).await;
        let client = connect_with(&service, true, version).await;
        let tools = client.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 18);
        assert!(tools.iter().all(|tool| tool.description.is_some() && tool.annotations.is_some()));
        let (info, text) = read(&client, json!({ "path": "старая" })).await;
        assert_eq!((info["path"].as_str(), text.as_str()), (Some("Старая.md"), "# Привет\nтекст"));
        let new = ok(&client, "create_note", json!({ "path": "New/Note", "text": "a\n" })).await;
        assert_eq!(new["path"], "New/Note.md");
        assert_eq!(service.text("New/Note.md").await.unwrap(), "a\n");
        client.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn readers_cannot_write() {
    let writer_on_read_only = Service::start_with(&[("a.md", "a")], "read_only = true").await;
    let service = Service::start(&[("a.md", "a")]).await;
    for (service, write, version) in
        [(&service, false, NEW), (&service, false, ProtocolVersion::V_2025_11_25), (&writer_on_read_only, true, NEW)]
    {
        let client = connect_with(service, write, version).await;
        assert_eq!(client.list_all_tools().await.unwrap().len(), 10);
        let arguments = json!({ "path": "a.md" }).as_object().unwrap().clone();
        assert!(client.call_tool(CallToolRequestParams::new("delete_note").with_arguments(arguments)).await.is_err());
        assert_eq!(service.text("a.md").await.unwrap(), "a");
        assert_eq!(read(&client, json!({ "path": "a.md" })).await.1, "a");
    }
}

#[tokio::test]
async fn attachments_go_in_and_out() {
    let service = Service::start(&[("img/Фото.png", "image"), ("note.md", "![[Фото.png]]")]).await;
    let client = connect(&service).await;
    let result = call(&client, "read_attachment", json!({ "path": "Фото.png" })).await;
    let ContentBlock::ResourceLink(link) = &result.content[0] else { panic!("the first block is a link") };
    let answer = service.http.get(&link.uri).send().await.unwrap();
    assert!(answer.headers()["content-disposition"].to_str().unwrap().starts_with("attachment;"));
    assert_eq!(answer.text().await.unwrap(), "image");
    assert_eq!(result.content[1].as_image().unwrap().data, BASE64_STANDARD.encode("image"));
    assert!(fails(&client, "read_note", json!({ "path": "Фото.png" })).await.contains("read_attachment"));
    assert!(fails(&client, "delete_note", json!({ "path": "Фото.png" })).await.contains("cannot be restored"));

    let upload = ok(&client, "create_upload_url", json!({ "path": "img/b.bin" })).await;
    let url = upload["url"].as_str().unwrap();
    let content: Vec<u8> = (0..200_000).map(|index| (index % 251) as u8).collect();
    let put = || service.http.put(url).body(content.clone()).send();
    assert_eq!(json(put().await.unwrap()).await["size"], 200_000);
    assert_eq!(put().await.unwrap().status(), 404);
    let result = call(&client, "read_attachment", json!({ "path": "img/b.bin" })).await;
    let ContentBlock::ResourceLink(link) = &result.content[0] else { panic!("the first block is a link") };
    assert_eq!(service.http.get(&link.uri).send().await.unwrap().bytes().await.unwrap(), content);
    // A link for a download cannot upload.
    assert_eq!(service.http.put(&link.uri).body("x").send().await.unwrap().status(), 404);
    assert!(fails(&client, "create_upload_url", json!({ "path": ".obsidian/x.js" })).await.contains("hidden"));
}
