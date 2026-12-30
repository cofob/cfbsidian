use serde_json::{Value, json};

use crate::{
    PASSWORD, Service,
    mcp::{block, call, connect, fails, ok, read},
    store::Trouble,
};

fn paths(files: &Value) -> Vec<&str> {
    files.as_array().unwrap().iter().map(|file| file["path"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn files_are_listed() {
    let service =
        Service::start(&[("a.md", "a"), ("x/b.md", "b"), ("x/y/c.md", "c"), ("x/y/d.png", "d"), ("Ю/e.md", "e")]);
    let service = service.await;
    let client = connect(&service).await;
    let all = ok(&client, "list_files", json!({})).await;
    assert_eq!(paths(&all["files"]), ["a.md", "x/b.md", "x/y/c.md", "x/y/d.png", "Ю/e.md"]);
    let top = ok(&client, "list_files", json!({ "depth": 1 })).await;
    assert_eq!(paths(&top["files"]), ["a.md"]);
    assert_eq!(top["folders"], json!([{ "path": "x", "files": 3 }, { "path": "Ю", "files": 1 }]));
    let inner = ok(&client, "list_files", json!({ "folder": "/X/", "depth": 1 })).await;
    assert_eq!((paths(&inner["files"]), paths(&inner["folders"])), (vec!["x/b.md"], vec!["x/y"]));
    let few = ok(&client, "list_files", json!({ "by_date": true, "limit": 2 })).await;
    assert_eq!((few["files"].as_array().unwrap().len(), &few["more"]), (2, &json!(3)));
    assert!(fails(&client, "list_files", json!({ "folder": "z" })).await.contains("no folder"));
    assert!(fails(&client, "list_files", json!({ "dir": "x" })).await.contains("unknown field"));
}

#[tokio::test]
async fn notes_are_found() {
    let service = Service::start(&[
        ("Серверы/Настройка.md", "---\ntags: [infra/linux]\n---\nНастроить nginx на сервере\nещё строка"),
        ("Рецепты.md", "Яблочный пирог #еда\nНастройки духовки"),
        ("data.csv", "nginx,1\n"),
    ]);
    let service = service.await;
    let client = connect(&service).await;
    let search = async |arguments: Value| ok(&client, "search_notes", arguments).await["notes"].clone();
    let found = search(json!({ "query": "настройка серверов" })).await;
    assert_eq!(paths(&found), ["Серверы/Настройка.md"]);
    assert_eq!(found[0]["lines"][0], json!({ "line": 4, "text": "Настроить nginx на сервере" }));
    assert_eq!(paths(&search(json!({ "query": "nginx" })).await).len(), 2);
    assert_eq!(paths(&search(json!({ "query": "nginx", "folder": "серверы" })).await).len(), 1);
    assert_eq!(paths(&search(json!({ "query": "настройки -пирог" })).await), ["Серверы/Настройка.md"]);
    assert_eq!(paths(&search(json!({ "tag": "#infra" })).await), ["Серверы/Настройка.md"]);
    assert_eq!(paths(&search(json!({ "query": "духовка", "tag": "еда" })).await), ["Рецепты.md"]);
    assert_eq!(search(json!({ "query": "нет такого" })).await, json!([]));
    assert!(fails(&client, "search_notes", json!({})).await.contains("query or a tag"));

    let tags = ok(&client, "list_tags", json!({})).await;
    assert_eq!(tags["tags"], json!([{ "tag": "infra/linux", "notes": 1 }, { "tag": "еда", "notes": 1 }]));

    let lines = ok(&client, "grep_notes", json!({ "pattern": "NGINX.*1", "ignore_case": true })).await;
    assert_eq!(lines["files"], json!([{ "path": "data.csv", "lines": [{ "line": 1, "text": "nginx,1" }] }]));
    let lines = ok(&client, "grep_notes", json!({ "pattern": "^ещё", "context": 1 })).await;
    assert_eq!(lines["files"][0]["lines"].as_array().unwrap().len(), 2);
    let lines = ok(&client, "grep_notes", json!({ "pattern": ".", "limit": 2 })).await;
    assert_eq!(lines["more"], true);
    assert!(fails(&client, "grep_notes", json!({ "pattern": "(" })).await.contains("not valid"));
}

#[tokio::test]
async fn notes_are_read_in_parts() {
    let long = format!("# Start\n{}## End\nlast", "0123456789\n".repeat(8000));
    let service = Service::start(&[("long.md", &long), ("a/Same.md", "1"), ("b/Same.md", "2")]).await;
    let client = connect(&service).await;
    let result = call(&client, "read_note", json!({ "path": "long.md" })).await;
    let info: Value = serde_json::from_str(&block(&result, 0)).unwrap();
    assert_eq!((&info["lines"], &info["headings"][1]), (&json!(8003), &json!({ "line": 8002, "text": "## End" })));
    assert!(block(&result, 2).contains(&format!("[{}, 8003]", info["last_line"].as_u64().unwrap() + 1)));
    assert_eq!(read(&client, json!({ "path": "long", "section": "end" })).await.1, "## End\nlast");
    assert_eq!(read(&client, json!({ "path": "long", "lines": [8002, 9000] })).await.1, "## End\nlast");
    assert!(fails(&client, "read_note", json!({ "path": "long", "lines": [9000, 9001] })).await.contains("1 to 8003"));
    let error = fails(&client, "read_note", json!({ "path": "Same" })).await;
    assert!(error.contains("a/Same.md") && error.contains("b/Same.md"));
    assert!(fails(&client, "read_note", json!({ "path": "x/Sam" })).await.contains("a/Same.md"));
}

#[tokio::test]
async fn hidden_files_do_not_exist() {
    let files = [
        (".obsidian/plugins/remotely-save/data.json", "secret keys"),
        ("Private/diary.md", "secret thoughts"),
        ("a.md", "[[diary]] text"),
    ];
    let service = Service::start_with(&files, "hidden_paths = ['private']").await;
    let client = connect(&service).await;
    assert_eq!(paths(&ok(&client, "list_files", json!({})).await["files"]), ["a.md"]);
    assert_eq!(ok(&client, "grep_notes", json!({ "pattern": "secret" })).await["files"], json!([]));
    assert_eq!(ok(&client, "search_notes", json!({ "query": "secret" })).await["notes"], json!([]));
    for path in [files[0].0, files[1].0, "diary", "Private/../Private/diary.md"] {
        for tool in ["read_note", "read_attachment", "delete_note", "note_links"] {
            let error = fails(&client, tool, json!({ "path": path })).await;
            assert!(error.starts_with("There is no file") && !error.contains("Similar"), "{error}");
        }
        for (tool, arguments) in [
            ("create_note", json!({ "path": path, "text": "x" })),
            ("move_file", json!({ "path": "a.md", "new_path": path })),
        ] {
            if path != "diary" {
                fails(&client, tool, arguments).await;
            }
        }
    }
    assert_eq!(service.text(files[0].0).await.unwrap(), "secret keys");
    assert_eq!(ok(&client, "note_links", json!({ "path": "a" })).await["broken"], json!(["diary"]));
}

#[tokio::test]
async fn notes_change_in_all_ways() {
    let service = Service::start(&[("a.md", "# A\none\n\n# B\ntwo\n"), ("dos.md", "one\r\ntwo\r\n")]).await;
    let client = connect(&service).await;
    let edit = json!([{ "old_text": "one", "new_text": "1" }, { "old_text": "two", "new_text": "2" }]);
    ok(&client, "edit_note", json!({ "path": "a", "edits": edit })).await;
    ok(&client, "edit_note", json!({ "path": "a", "patch": "@@ -1,2 +1,2 @@\n # A\n-1\n+one\n+more\n" })).await;
    ok(&client, "append_note", json!({ "path": "a", "text": "end", "section": "A" })).await;
    let last = ok(&client, "append_note", json!({ "path": "a", "text": "- x" })).await;
    let text = "# A\none\nmore\nend\n\n# B\n2\n- x\n";
    assert_eq!(service.text("a.md").await.unwrap(), text);
    assert_eq!(read(&client, json!({ "path": "a" })).await.0["version"], last["version"]);

    // Nothing changes if one part is wrong.
    let edit = json!([{ "old_text": "one", "new_text": "1" }, { "old_text": "three", "new_text": "3" }]);
    assert!(fails(&client, "edit_note", json!({ "path": "a", "edits": edit })).await.contains("Edit 2"));
    assert!(fails(&client, "edit_note", json!({ "path": "a", "patch": "@@\n-nine\n+9" })).await.contains("Hunk 1"));
    assert!(fails(&client, "edit_note", json!({ "path": "a" })).await.contains("either edits or patch"));
    let both = json!({ "path": "a", "patch": "-one\n+1", "edits": [{ "old_text": "one", "new_text": "1" }] });
    assert!(fails(&client, "edit_note", both).await.contains("either edits or patch"));
    assert_eq!(service.text("a.md").await.unwrap(), text);

    ok(&client, "edit_note", json!({ "path": "dos.md", "patch": "@@\n one\n-two\n+2\n+3" })).await;
    assert_eq!(service.text("dos.md").await.unwrap(), "one\r\n2\r\n3\r\n");

    let write = |version: &Value| json!({ "path": "a", "text": "new", "version": version });
    assert!(fails(&client, "write_note", write(&json!("old"))).await.contains("Read it again"));
    ok(&client, "write_note", write(&last["version"])).await;
    assert_eq!(service.text("a.md").await.unwrap(), "new");

    for path in ["A.md", "a", "DOS"] {
        let error = fails(&client, "create_note", json!({ "path": path, "text": "x" })).await;
        assert!(error.contains("exists already"), "{error}");
    }
}

#[tokio::test]
async fn changes_of_devices_are_not_lost() {
    let service = Service::start(&[("a.md", "one\n")]).await;
    let client = connect(&service).await;
    // The index is old, but the answer is not.
    service.save("a.md", "one\ntwo\n").await;
    assert_eq!(read(&client, json!({ "path": "a.md" })).await.1, "one\ntwo\n");
    service.save("new.md", "new").await;
    assert_eq!(read(&client, json!({ "path": "new.md" })).await.1, "new");

    // A device writes between the read and the write of the server.
    let cipher = cfbsidian::crypt::Cipher::new(PASSWORD).unwrap();
    let race = || Some(Trouble::Race(cipher.encrypt(b"device\n").into()));
    *service.store.trouble.lock().unwrap() = race();
    ok(&client, "append_note", json!({ "path": "a.md", "text": "agent" })).await;
    assert_eq!(service.text("a.md").await.unwrap(), "device\nagent\n");
    *service.store.trouble.lock().unwrap() = race();
    let version = read(&client, json!({ "path": "a.md" })).await.0["version"].clone();
    let write = json!({ "path": "a.md", "text": "agent", "version": version });
    assert!(fails(&client, "write_note", write).await.contains("Read it again"));
    assert_eq!(service.text("a.md").await.unwrap(), "device\n");
    *service.store.trouble.lock().unwrap() = race();
    assert!(fails(&client, "create_note", json!({ "path": "b.md", "text": "agent" })).await.contains("exists"));
    assert_eq!(service.text("b.md").await.unwrap(), "device\n");

    // The second try must not add the text again.
    *service.store.trouble.lock().unwrap() = Some(Trouble::LostAnswer);
    ok(&client, "append_note", json!({ "path": "a.md", "text": "once" })).await;
    assert_eq!(service.text("a.md").await.unwrap(), "device\nonce\n");

    service.device.delete("a.md").await.unwrap();
    assert!(fails(&client, "read_note", json!({ "path": "a.md" })).await.contains("does not exist anymore"));
    assert!(fails(&client, "append_note", json!({ "path": "a.md", "text": "x" })).await.contains("no file"));
    assert_eq!(service.text("a.md").await, None);
}

#[tokio::test]
async fn an_unusable_bucket_keeps_the_index() {
    let service = Service::start(&[("a.md", "one"), ("b.md", "two")]).await;
    let client = connect(&service).await;
    for path in ["a.md", "b.md"] {
        service.device.delete(path).await.unwrap();
    }
    assert!(service.app.sync().await.is_err());
    assert_eq!(paths(&ok(&client, "list_files", json!({})).await["files"]), ["a.md", "b.md"]);
    let other = cfbsidian::bucket::Bucket::with_store(service.store.clone(), "wrong", "notes/").unwrap();
    service.save("a.md", "one").await;
    assert!(other.list().await.unwrap_err().to_string().contains("password"));
    service.app.sync().await.unwrap();
    assert_eq!(paths(&ok(&client, "list_files", json!({})).await["files"]), ["a.md"]);
}

#[tokio::test]
async fn old_texts_come_back() {
    let service = Service::start(&[("a.md", "first"), ("b.md", "other")]).await;
    let client = connect(&service).await;
    let history = async |arguments: Value| -> Vec<Value> {
        let result = call(&client, "note_history", arguments).await;
        serde_json::from_str::<Value>(&block(&result, 0)).unwrap()["revisions"].as_array().unwrap().clone()
    };
    ok(&client, "edit_note", json!({ "path": "a", "patch": "-first\n+second" })).await;
    // A device replaces the text of the agent.
    service.save("a.md", "third").await;
    service.app.sync().await.unwrap();
    // Two more changes in the same hour do not fill the history.
    for text in ["fourth", "fifth"] {
        service.save("a.md", text).await;
        service.app.sync().await.unwrap();
    }
    let revisions = history(json!({ "path": "a.md" })).await;
    let actors: Vec<_> =
        revisions.iter().map(|item| (item["written_by"].clone(), item["replaced_by"].clone())).collect();
    assert_eq!(actors, [(json!("mcp:Test"), json!("obsidian")), (json!("obsidian"), json!("mcp:Test"))]);
    let old = call(&client, "note_history", json!({ "revision_id": revisions[0]["revision_id"] })).await;
    assert_eq!(block(&old, 1), "second");
    ok(&client, "restore_note", json!({ "revision_id": revisions[0]["revision_id"] })).await;
    assert_eq!(service.text("a.md").await.unwrap(), "second");
    assert_eq!(history(json!({ "path": "a.md" })).await.len(), 3);

    ok(&client, "delete_note", json!({ "path": "a.md" })).await;
    assert_eq!(service.text("a.md").await, None);
    let deleted = history(json!({ "path": "a" })).await[0].clone();
    assert_eq!(deleted["deleted"], true);
    assert_eq!(history(json!({})).await.len(), 4);
    ok(&client, "restore_note", json!({ "revision_id": deleted["revision_id"] })).await;
    assert_eq!(service.text("a.md").await.unwrap(), "second");
    assert!(fails(&client, "restore_note", json!({ "revision_id": 99 })).await.contains("no revision"));
}

#[tokio::test]
async fn links_follow_a_moved_file() {
    let service = Service::start(&[
        ("Old.md", "[[Old#Part]] [p](img/p.png) ![[p.png]]"),
        ("img/p.png", "image"),
        ("a/One.md", "[[Old]] [[old|text]] [x](../Old.md#h) `[[Old]]`"),
        ("a/Two.md", "[[Other]] nothing"),
        ("Other.md", "![[Old]]"),
    ]);
    let service = service.await;
    let client = connect(&service).await;
    let links = ok(&client, "note_links", json!({ "path": "Old" })).await;
    assert_eq!(
        (&links["outgoing"], paths(&links["incoming"])),
        (&json!(["Old.md", "img/p.png"]), vec!["Old.md", "Other.md", "a/One.md"])
    );

    let moved = ok(&client, "move_file", json!({ "path": "Old", "new_path": "b/New name" })).await;
    assert_eq!(moved["path"], "b/New name.md");
    assert_eq!(moved["updated_notes"].as_array().unwrap().len(), 3);
    assert_eq!(service.text("Old.md").await, None);
    let text = async |path| service.text(path).await.unwrap();
    // The path from the root of the vault still works, so it stays.
    assert_eq!(text("b/New name.md").await, "[[New name#Part]] [p](img/p.png) ![[p.png]]");
    assert_eq!(text("a/One.md").await, "[[New name]] [[New name|text]] [x](../b/New%20name.md#h) `[[Old]]`");
    assert_eq!(text("Other.md").await, "![[New name]]");
    let links = ok(&client, "note_links", json!({ "path": "New name" })).await;
    assert_eq!((links["broken"].clone(), paths(&links["incoming"]).len()), (json!([]), 3));

    // To a folder, with an attachment. The bare link still works, so it stays.
    ok(&client, "move_file", json!({ "path": "p.png", "new_path": "assets/" })).await;
    assert_eq!(text("b/New name.md").await, "[[New name#Part]] [p](../assets/p.png) ![[p.png]]");
    assert_eq!(text("assets/p.png").await, "image");

    for (new_path, message) in
        [("OTHER.md", "exists already"), ("b/new Name.md", "upper case"), ("x/../y.md", "not valid")]
    {
        let error = fails(&client, "move_file", json!({ "path": "New name", "new_path": new_path })).await;
        assert!(error.contains(message), "{error}");
    }
}

#[tokio::test]
async fn the_bucket_is_read_when_a_tool_needs_it() {
    let service = Service::start(&[("a.md", "one")]).await;
    let client = connect(&service).await;
    let find = async |client| paths(&ok(client, "list_files", json!({})).await["files"]).len();
    service.save("b.md", "two").await;
    // The last look was a moment ago.
    assert_eq!(find(&client).await, 1);
    let sync = async || ok(&client, "vault_sync", json!({})).await;
    assert_eq!(sync().await, json!({ "changed": 1, "removed": 0, "failed": 0 }));
    assert_eq!(find(&client).await, 2);
    service.device.delete("a.md").await.unwrap();
    assert_eq!(sync().await, json!({ "changed": 0, "removed": 1, "failed": 0 }));
    assert_eq!(sync().await, json!({ "changed": 0, "removed": 0, "failed": 0 }));
    service.device.delete("b.md").await.unwrap();
    assert!(fails(&client, "vault_sync", json!({})).await.contains("Try again later"));

    let service = Service::start_with(&[("a.md", "one")], "sync_after = 0").await;
    let client = connect(&service).await;
    service.save("b.md", "two").await;
    assert_eq!(find(&client).await, 2);
    service.save("b.md", "three").await;
    let found = ok(&client, "search_notes", json!({ "query": "three" })).await;
    assert_eq!(paths(&found["notes"]), ["b.md"]);
    // On some devices, both names are the same file.
    service.save("New.md", "device").await;
    assert!(fails(&client, "create_note", json!({ "path": "new.md", "text": "x" })).await.contains("New.md exists"));

    for path in ["a.md", "b.md", "New.md"] {
        service.device.delete(path).await.unwrap();
    }
    let result = call(&client, "list_files", json!({})).await;
    assert_eq!(result.structured_content.as_ref().unwrap()["files"].as_array().unwrap().len(), 3);
    assert!(block(&result, 1).contains("newest changes can be missing"));
}

#[tokio::test]
async fn each_connection_has_its_own_updates() {
    let service = Service::start_with(&[("a.md", "one\ntwo\n"), ("b.md", "b"), ("p.png", "p")], "sync_after = 0").await;
    let (first, second) = (connect(&service).await, connect(&service).await);
    let updates = async |client, arguments| {
        let answer = ok(client, "read_updates", arguments).await;
        let short =
            |update: &Value| format!("{} {}", update["kind"].as_str().unwrap(), update["path"].as_str().unwrap());
        (answer["updates"].as_array().unwrap().iter().map(short).collect::<Vec<_>>(), answer)
    };
    // The files were there before.
    assert_eq!(updates(&first, json!({})).await.0, [""; 0]);

    service.save("a.md", "one\n2\n").await;
    ok(&second, "create_note", json!({ "path": "new.md", "text": "x" })).await;
    ok(&second, "move_file", json!({ "path": "b.md", "new_path": "c.md" })).await;
    service.save("p.png", "other").await;
    let (list, answer) = updates(&first, json!({})).await;
    assert_eq!(list, ["changed a.md", "created new.md", "moved c.md", "changed p.png"]);
    let news = &answer["updates"];
    assert_eq!((&news[0]["by"], &news[0]["diff"]), (&json!(["obsidian"]), &json!("@@ -1,2 +1,2 @@\n one\n-two\n+2\n")));
    assert_eq!((&news[1]["by"], &news[2]["moved_from"]), (&json!(["mcp:Test"]), &json!("b.md")));
    assert_eq!(updates(&first, json!({})).await.0, [""; 0]);

    // The other connection has its own place, and it goes on after each page.
    let (page, answer) = updates(&second, json!({ "limit": 3 })).await;
    assert_eq!((page.len(), &answer["more"]), (3, &json!(true)));
    let (page, answer) = updates(&second, json!({})).await;
    assert_eq!((page, &answer["more"]), (vec!["changed p.png".to_owned()], &json!(false)));

    // A date gives old updates again.
    assert_eq!(updates(&first, json!({ "since": "2020-01-01" })).await.0.len(), 4);
    assert_eq!(updates(&first, json!({ "since": "2100-01-01T00:00:00Z" })).await.0, [""; 0]);
    service.device.delete("c.md").await.unwrap();
    assert_eq!(updates(&first, json!({ "since": "2100-01-01" })).await.0, [""; 0]);
    // The call above did not show it, so it is still new.
    assert_eq!(updates(&first, json!({})).await.0, ["deleted c.md"]);
    // The next one shows everything, so nothing is new after it.
    assert_eq!(updates(&second, json!({ "since": "2020-01-01" })).await.0.len(), 4);
    assert_eq!(updates(&second, json!({})).await.0, [""; 0]);
    assert!(fails(&first, "read_updates", json!({ "since": "yesterday" })).await.contains("is not a time"));
}
