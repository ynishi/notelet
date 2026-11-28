# notelet-links

A Claude Code plugin that shows links to the notelet notes a session wrote.

## What it does

A `tool.call` hook records each successful call of these tools on a notelet MCP server (`mcp__notelet__*` and `mcp__notelet-local__*`, plus any server name with a `ui_servers` entry):

- `note_put`, `note_append`, `note_delete`
- `note_get` with `to_file` (a plain `note_get` is a read and is not recorded)

Path and version come from the tool's JSON result. Newest first, one entry per server and path, at most 30. Error and non-JSON results are ignored.

- A band above the prompt shows the last three as `path@vN`, prefixed with the MCP server name and linked to the note's page in that server's browser view (see Setting). A deleted note is shown as `(deleted vN)` without a link. The same path on two servers is two entries.
- `/notes` lists all of them with their URLs and toggles the band between the last three and all.

## Install

```
/plugin marketplace add ynishi/notelet
/plugin install notelet-links@notelet
```

## Setting

A notelet store holds named spaces, and one MCP server registration reaches one of them (by its token). One base URL cannot be right for two registrations, so the link is built per MCP server name. Set `ui_servers` through `/config` (plugin settings) to a JSON object from the MCP server name (the `<name>` in `mcp__<name>__note_put`) to its browser view:

```json
{
  "notelet":       { "base": "https://notes.example.com", "space": "alpha" },
  "notelet-local": { "base": "http://127.0.0.1:8490",     "space": "beta" }
}
```

- `base`: where the browser view is served, without `/ui`.
- `space` (optional): the space that server's token reaches (the tool `space_current` tells you). The link is then `<base>/ui/s/<space>/note/<path>`. Without it the link is `<base>/ui/note/<path>`, which the server redirects, after authentication, to the page in the token's space. **`space` is required when two servers share a base**: the old URL has the same login realm for every space, so a browser reuses one credential and the redirect lands in that token's space, and a link can open the other space's note at the same path. The form without `space` is only for a base that serves one registration.
- A server with no entry gets no link; it never borrows another server's base. `notelet` and `notelet-local` are always recorded; any other server name is recorded once it has an entry.
- An entry without a `base`, or with a `space` that is not a space name, is ignored.

On the desktop app a link is drawn only for an `https:` or `http://localhost` address; any other address is shown as plain text. Empty (the default) shows paths without links. No URL is written into the plugin.

**Migrating from `ui_base_url`.** That single setting is gone: one base cannot say which space a link belongs to, and the plugin cannot know it is unambiguous. Move its value into `ui_servers` under each server name you use (add `space` where you know it). Until you do, paths are shown without links.

## Privacy

Nothing leaves the client. The plugin only reads tool results the session already has; it makes no network request and changes nothing on the server.

## License

MIT OR Apache-2.0, at your option. See `LICENSE-MIT` and `LICENSE-APACHE`.
