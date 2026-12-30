# cfbsidian

An MCP server for your Obsidian vault. It works on the encrypted S3 bucket of [Remotely Save](https://github.com/remotely-save/remotely-save), so your agents can read, search, and edit notes from everywhere, and the changes reach your devices with the usual sync.

It is one static binary with SQLite. You sign in with OpenID Connect, for example with Keycloak, and approve each MCP client in the browser.

## Requirements

- Remotely Save with S3 and the encryption `rclone-base64`. The server is made for Cloudflare R2.
- An OpenID Connect client with the redirect URI `https://<host>/auth/callback`. In Keycloak: client authentication on, standard flow, PKCE `S256`.

## Run

```sh
cfbsidian setup    # makes config.toml
cfbsidian check    # tests the keys and the password, and changes nothing
cfbsidian serve
```

`setup` asks for two links from the settings of Remotely Save, in the section "Import and Export Partial Settings": **Export S3 Part** and **Export Basic And Advanced Part**. They contain the bucket, the keys, and the encryption password. A separate R2 key for the server is better, because you can revoke it alone. It needs the permission "Object Read & Write" for this bucket.

If you do not know the ID of your account, leave it empty, sign in one time, and run `setup` again. Put the server behind an HTTPS proxy that keeps the `Host` header.

Then add `https://<host>/mcp` to your MCP client.

### Container

```sh
docker run --rm -it -v cfbsidian:/data ghcr.io/cofob/cfbsidian setup
docker run -d -p 127.0.0.1:8080:8080 -v cfbsidian:/data ghcr.io/cofob/cfbsidian
```

### NixOS

```nix
{
  inputs.cfbsidian.url = "github:cofob/cfbsidian";
  # In the modules of the machine:
  imports = [ inputs.cfbsidian.nixosModules.default ];
  services.cfbsidian = {
    enable = true;
    domain = "notes.example.com";
    configFile = config.age.secrets.cfbsidian.path;   # the file from `cfbsidian setup`
    nginx = true;   # with a certificate from ACME
  };
}
```

### Configuration

Environment variables replace the values of `config.toml`: `CFBSIDIAN_S3_BUCKET` replaces `s3_bucket`, and `CFBSIDIAN_PASSWORD_FILE` names a file with the `password`.

| Key | |
|---|---|
| `read_only` | Hides all tools that change something |
| `hidden_paths` | Folders and files that agents do not see, for example `["Private"]` |
| `note_publish_url`, `note_publish_token` | A [note-publish](https://github.com/cofob/note-publish) server, and a token from its page with tokens |
| `sync_after` | Seconds until a tool looks at the bucket again, 30 if you leave it out |
| `listen`, `data_dir` | `127.0.0.1:8080` and `data` |

## Tools

| | |
|---|---|
| Read | `list_files` `search_notes` `grep_notes` `read_note` `note_links` `list_tags` `note_history` `read_attachment` `read_updates` `vault_sync` |
| Write | `create_note` `edit_note` `append_note` `write_note` `move_file` `delete_note` `restore_note` `create_upload_url` |
| Publish | `publish_note` `update_share` `unpublish_note`, and `list_shares` for all clients |

- `search_notes` knows the forms of Russian and English words.
- `read_updates` tells what changed since its last call, with the differences. The server remembers the last call for each connection.
- `edit_note` takes replacements or a unified diff. Wrong line numbers in a diff are not a problem if the place is clear.
- `move_file` corrects the links in all notes.
- Attachments cannot be deleted.
- `publish_note` shows a note on the web, with its pictures, files, and embedded notes. The property `share_link` of the note has the link and the key, so the Obsidian plugin of note-publish (0.2 or later) and agents change the same share. `preview` lists the files without publishing them.

## Good to know

- **Agents can read everything that is not hidden**, also passwords in notes. Names with a dot at the start, such as `.obsidian`, are always hidden.
- **Publishing is a separate right**, and it is off by default when you approve a client. A client with it can publish every note that it can read.
- **The database has the text of your notes without encryption.** Keep the data directory on an encrypted disk.
- **The server does not watch the bucket.** It lists the files when a tool needs them, at the start, and every 6 hours. Tools for one note ask only for this note. `vault_sync` lists them at once.
- **History:** the server keeps the texts that agents replaced or deleted for 90 days. Texts from your devices are there if the server saw them before the next change, and at most once an hour.
- **Conflicts:** each write checks that nobody changed the note in the bucket. But if you change a note on a device and an agent changes it before the next sync, Remotely Save keeps only the newer one.

## Develop

```sh
nix develop
cargo test
cargo run --example mock_oidc &   # signs in everybody as "owner"
```

`tests/rclone/make.sh` makes the encrypted test files with rclone, and `tests/note-publish/make.ts` makes those of note-publish. `scripts/build.sh` makes the static binaries. For a release, set the version in `Cargo.toml` and push the tag `vX.Y.Z` or `vX.Y.Z-rc.N`.
