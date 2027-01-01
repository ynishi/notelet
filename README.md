# notelet

A thin, hosted store for Markdown notes that coding agents read and write over MCP. Notes live in named spaces; within a space, one table of notes keyed by path, one append-only history table, optimistic locking, a filter that is a thin wrapper over SQL, and the tools listed below. Nothing else.

## Why

Agents accumulate working state: journals, design drafts, private lists. Keep it as files inside a repository checkout and it leaks (an agent quotes a path or a paragraph into a public file) and scatters (every host, worktree and archive ends up with a different copy). Keep it in a feature-rich knowledge tool and the tool costs more to maintain than the notes are worth. notelet is the minimum in between, and it is reachable from every harness and account you use because it is just an HTTP endpoint with a bearer token.

## What it is

```
Space       a named, closed set of notes; the name is [a-z0-9][a-z0-9-]{0,31}, unique, and can change
Note        (space, path) -> body (Markdown), version, updated_at, updated_by
Revision    the body a put replaced or a delete removed, keyed by (space, path, version)
Filter      field (path | updated_at | updated_by) x op (eq ne like ilike gt lt gte lte) x value
Page        limit (1..=1000; dump 1..=100; history 1..=50; out of range is refused) + exclusive keyset cursor
```

Paths are slash-separated segments of `[A-Za-z0-9._-]`; the tree (`projects/<repo>/journal.md`, `tasks/<task>/...`, `lists/<name>.md`) is a naming convention served by the prefix listing, not a directory object.

The list is generated from the tool router (also served as `notelet://guides/tools`); run `just gen-docs` after changing a tool.

<!-- tools:begin -->
| tool | does | local only | read-only | destructive | idempotent | open world |
|---|---|---|---|---|---|---|
| `note_append` | Append text to the end of a note (created if missing), on its own line. | | no | no | no | no |
| `note_delete` | Remove a note. | | no | yes | yes | no |
| `note_dump` | Paths and full bodies under a prefix, ordered by path and paged: default 20, max 100 (bodies are heavy; a limit outside 1..=100 is refused with kind=Validation); pass next_cursor as cursor (exclusive). | | yes | - | - | no |
| `note_get` | Read one note: path, body (Markdown), version, updated_at, updated_by, size, truncated. | `to_file` | yes (local: no) | - (local: yes) | - (local: yes) | no |
| `note_history` | Bodies that note_put replaced or note_delete removed for this path, newest first (default 20, max 50; a limit outside 1..=50 is refused with kind=Validation). | | yes | - | - | no |
| `note_list` | List notes (path, version, updated_at, updated_by, size in bytes (UTF-8); no body) under a prefix, filtered by ANDed predicates {field, op, value}. | | yes | - | - | no |
| `note_put` | Create or replace a note's whole body with optimistic locking. | `from_file`, `on_conflict` | no | yes | yes | no |
| `note_restore` | Rewrite a conflict file (written by note_put with on_conflict="mark") to one section's body, exactly as it was before marking; local mode only. | the tool | no | yes | yes | no |
| `note_search` | Find notes whose path or body contains the text (case-insensitive substring, no wildcards) under a prefix. | | yes | - | - | no |
| `space_current` | The space this connection is in, as {id, name}. | | yes | - | - | no |
<!-- tools:end -->

Writes answer `{ path, version, updated_at, size, sha256, changed }` so a caller can verify a round trip without reading the body back.

Bulk loading is not a tool: the operator runs `notelet-mcp import <dir> --space <name> [--prefix <p>] [--dry-run]` and `notelet-mcp export <dir> --space <name> [--prefix <p>]` against the database directly. Neither, nor `space` below, works with a remote store.

The guides the server publishes as MCP resources (`notelet://guides/onboarding`, `locking`, `filters`) are the usage documentation; this README does not repeat them.

## Install

```sh
cargo install notelet-mcp          # binary: notelet-mcp
```

Or a prebuilt binary from the [latest release](https://github.com/ynishi/notelet/releases/latest)
— macOS (Apple Silicon, Intel), Linux (aarch64, x86_64) and Windows (x86_64). The
installers put `notelet-mcp` in `$CARGO_HOME/bin`, where `cargo install` would:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ynishi/notelet/releases/latest/download/notelet-mcp-installer.sh | sh
brew install ynishi/tap/notelet-mcp
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ynishi/notelet/releases/latest/download/notelet-mcp-installer.ps1 | iex"
```

## Run

Requirements: a Postgres database, or (for `serve`, `stdio` and `watch` only) another notelet to forward to. Local development points at a hosted dev database; there is no local Docker setup to maintain.

```sh
export NOTELET_DATABASE_URL=postgres://...      # or DATABASE_URL
export NOTELET_TOKEN=...                        # one shared token (needs NOTELET_SPACE); or NOTELET_TOKEN_FILE=~/.notelet/token
export NOTELET_TOKENS_FILE=~/.notelet/tokens    # one token per client (below); or NOTELET_TOKENS="alpha/dev:<sha256> beta/dev:<sha256>"
export NOTELET_SPACE=alpha                      # database only: the space when there are no per-token spaces (stdio, loopback serve without tokens, the single NOTELET_TOKEN); required there, there is no default space
export NOTELET_BIND=127.0.0.1:8490              # default; non-loopback requires a token
export NOTELET_FILE_ROOT=/path/to/work          # an existing directory, as an absolute path (notelet does not expand `~` or `$HOME`), outside any repository checkout: switches on local mode (to_file / from_file / note_restore) for stdio, and for a loopback serve with a token; unset = no file access
export NOTELET_WRITE_FILES='notes/*/drafts/* lists/*'  # local mode only: note paths whose file a put or append also writes, see "Writing the file of a note"; unset = none
export RUST_LOG=info                            # log level; default info
notelet-mcp serve                               # streamable HTTP at /mcp, /healthz open
notelet-mcp stdio                               # one local client over stdin/stdout
notelet-mcp migrate                             # apply migrations and exit
notelet-mcp watch --include 'runs/*/logs/*' --ext log,txt  # put files under NOTELET_FILE_ROOT to a remote, see "Watching the file root"
notelet-mcp service install --name notes -- --include 'runs/*/logs/*' --ext log,txt  # watch as a systemd user service (Linux only)
notelet-mcp space list                          # operator commands for spaces, see "Spaces" below
notelet-mcp import ./notes --space alpha --prefix projects/x  # file tree -> notes (--dry-run to preview)
notelet-mcp export ./backup --space alpha       # notes -> file tree
notelet-mcp token dev --space alpha             # new token for a client + its NOTELET_TOKENS entry (no database needed)
```

### One token per client

`updated_by` records which credential authenticated a write. The identity is the token: no users table, no tool or header to declare a name. Give each client its own token and map it to a space and an actor name:

1. `notelet-mcp token dev --space alpha` prints two lines. The `token` (`nlt_` and 64 hex digits) goes to the client (its `Authorization: Bearer`, see below); the `entry` line, `alpha/dev:<sha256 of the token>`, goes to the server. With a database store the entry is `<space>/<actor>:<sha256>`: the space must exist, and an entry without a space, or naming an unknown one, stops the start. With a remote store (below) it is `<actor>:<sha256>` and a space in it stops the start; `token` without `--space` prints that form.
2. The server reads entries from `NOTELET_TOKENS` or, if `NOTELET_TOKENS_FILE` is set, from that file (it wins). Entries are separated by any whitespace; a line starting with `#` is a comment, in the file and in the variable alike, and a leading BOM is ignored. Pasting a token (`nlt_...`) instead of its digest is refused at startup. The server stores digests, never tokens. An actor (also `NOTELET_ACTOR`) is `[A-Za-z0-9._-]{1,64}`; a digest listed twice stops the server at startup.
3. Rotate by adding a second entry for the same actor, moving the client to the new token, then removing the old entry. Revoke by removing the entry and restarting: the list is read once at startup.

The single `NOTELET_TOKEN` / `NOTELET_TOKEN_FILE` still works and joins the same table, written as `NOTELET_ACTOR` (default `mcp`), in the space `NOTELET_SPACE` names (database store; `serve` with `NOTELET_TOKENS` entries and no single token refuses `NOTELET_SPACE`, since nothing would use it); `NOTELET_ACTOR` is also the actor for `stdio`, `import` and a loopback `serve` without tokens. Clients that share one token are indistinguishable in `updated_by`. `note_delete` records no actor: the kept revision names the last writer.

Moving a running deployment from the single token to one token per client, without a moment where a client is refused:

1. Run a version that reads `NOTELET_TOKENS` (0.3.0 or later), still with the single token set.
2. Issue a token per client and add all the entries to `NOTELET_TOKENS` next to the single token (and `NOTELET_SPACE`, which the single token needs); restart. Both credentials now work.
3. Move each client to its own token. Until it moves, its writes keep the `NOTELET_ACTOR` name.
4. When every client has moved, remove the single token and restart. A client still holding it now gets `401`.

Migrations are embedded and applied on start.

### Using another notelet as the store

Instead of a database, `serve` and `stdio` (and `watch`, which has no other way) can forward every read and write to a hosted notelet over MCP, so a laptop keeps its own endpoint (`serve` also keeps `/ui`) without a database or the database URL. The remote decides the space by the token this process presents to it, so a space in a local entry, or `NOTELET_SPACE`, stops the start; the process asks the remote's `space_current` for its space, so the remote must be 0.9 or later (a 0.8 remote is refused: upgrade it first). Without the cache it asks again on every `space_current` call and every browser-view request (one extra round trip; the view answers `502` if the remote does not):

```sh
export NOTELET_REMOTE_URL=https://<host>/mcp      # instead of NOTELET_DATABASE_URL
export NOTELET_REMOTE_TOKEN_FILE=~/.notelet/token # or NOTELET_REMOTE_TOKEN; the file wins
notelet-mcp stdio
```

Setting both a remote URL and a database URL stops startup; a global `DATABASE_URL` counts, so set `NOTELET_DATABASE_URL=` to empty to mask it. `watch` uses the same two variables (see "Watching the file root" below). `migrate`, `space`, `import` and `export` need the database and fail if `NOTELET_REMOTE_URL` is set; no migrations run in remote mode. Writes are recorded under the actor of the remote token: the remote cannot be told another name, so give each client machine its own token there (the local `NOTELET_TOKENS` / `NOTELET_TOKEN` only decide who may call this process; `NOTELET_ACTOR` has no effect on the remote). The process holds one MCP session to the remote for all its local sessions (re-opened if the remote expires it), does not start if the remote is unreachable (except `stdio` with the local cache below on, and `watch`, which tries again at its next round unless it runs with `--once` or `--dry-run`), and gives up on a connect or a call after 30 seconds (not configurable; the cancel rmcp posts after a timed-out call is bounded by 2 seconds, so a stalled call costs about 32 seconds, and N concurrent stalled calls about 30 seconds plus 2 per call, since cancels go out one at a time). A transport error message names the remote URL (for your own log and client); the token never appears. `NOTELET_REMOTE_TOKEN` is the credential this process presents; `NOTELET_TOKEN` is one it accepts. `append` and `delete` take two calls to the remote (a read-back, and a read before the delete), so they are not atomic with other writers beyond what the remote's version check gives.

#### Local cache

A remote read takes one round trip (about 1-2 s), which is slow for a client that reads notes on the hot path. `NOTELET_LOCAL_CACHE=true` keeps a local copy of the remote's notes and answers `note_get`, `note_list`, `note_search` and `note_dump` from it. It works only under `stdio` with `NOTELET_REMOTE_URL`: that is the local client (such as Claude Code) talking to the hosted notelet. `serve` does not use it, and with a database backend the switch is unused. Only `stdio` with a remote reads the variable, as a boolean (`true` or `false`; unset or empty is `false`; under `stdio` with a remote anything else stops startup). Every other command ignores it. It is off by default because it writes note bodies to disk.

```sh
export NOTELET_REMOTE_URL=https://<host>/mcp
export NOTELET_REMOTE_TOKEN_FILE=~/.notelet/token
export NOTELET_LOCAL_CACHE=true                   # unset or false = off
notelet-mcp stdio
```

- **Writes** go to the remote, and when it accepts them the copy is updated, so a client reads its own writes at once. After a `note_put` the actor (`updated_by`) is blank in the cache until the next poll lists the note (up to 30 seconds): `note_get` shows it empty, and a `note_list` filtered on `updated_by` does not match the note yet. An unreachable remote fails the write; nothing is queued. A version conflict refreshes that note in the copy, so the retry reads the current version. `note_history` is not cached.
- **Other clients' writes** show up after at most one poll (every 30 s) plus a round trip. A delete by another client shows up after at most about 5 minutes (every 10th poll lists all paths), or at once when a read or write meets `NotFound`. Tool answers do not say how old the data is.
- **Start** does not wait for the remote: with a snapshot on disk, reads are answered from it at once and the copy refills in the background; without one, reads go to the remote until the first fill. A call that needs the remote while it is not connected (a read before the first fill, `note_history`, a write) connects first, sharing the attempt with the background task, so it waits for that connect (30 seconds at most) rather than failing at once. One lost call fails only that call, as without the cache. While the remote is unreachable the background task retries with a back-off (30 s doubling to 5 minutes) that never delays a call, reads of a filled copy keep working with the last synced state, and writes fail.
- **On disk**: `$XDG_CACHE_HOME/notelet/<key>/` (else `$HOME/.cache/notelet/<key>/`, on macOS `~/Library/Caches/notelet/<key>/`), where `<key>` is the first 16 hex digits of a sha256 over the remote URL and the digest of the remote token, so the host name is not in the path and the same URL with another token is another directory. The snapshot records the space. The cache checks it at every connect and at the start of every poll pass, and drops the copy and the snapshot and refills when the remote reports another. A token is not moved between spaces, issue a new one: after the remote restarts with the token in another space, until the first check, reads from the copy and `space_current` may still show the old space (`local_cache` crate doc, "The space"). Directories written by 0.8 are orphaned after the upgrade (the first start re-reads from the remote); they still hold note bodies, so delete them by hand. The directory is created `0700` and its files `0600` (an existing one is tightened). One process holds a lock on `<dir>/lock` and writes `notes.json` (at most every 30 s, after a change); the others read it once at start and keep their copy in memory. A final write happens when `stdio` ends at stdin EOF; on a signal up to 30 seconds of changes are not written, which loses nothing (the writes are on the remote) and the next start's relist repairs it. Delete the directory to start over.

#### Writing the file of a note

In local mode, `NOTELET_WRITE_FILES` names the note paths whose file under the file root is kept at the note: `note_put` and `note_append` on such a path also write it. The patterns are separated by spaces and have the form of `watch --include` (`*` stays inside one segment; no `**`, `?` or `[...]`).

- **Which comes first.** On these paths the note comes first and the file is a copy: it is written after the store accepted the body, and failing to write it does not fail the put. On a path that `watch` sends, the file comes first. There is no merge either way. Give the two settings different paths (`watch` those a program writes to disk): a path in both is written from two sides and gets conflicts easily.
- **A file is replaced only when nothing is lost by it.** One edited by hand stays as it is.
- **Only writes of this process reach the file.** Those of other clients, or over HTTP to the remote directly, do not.
- **`local_file` in the answer** says what happened: `state` is `written` or `unchanged` (with the `version` in the file), or `kept` or `failed` (with a `reason` and a `message` saying what to do next). Other paths answer as before.
- `stdio` without `NOTELET_FILE_ROOT` does not start with it set. A `serve` in local mode whose tokens reach more than one space does not start either, since a file does not record a space: run one process and one file root per space. A `serve` that is not in local mode logs that the setting has no effect.

The rules are in the module doc of `write_files`.

#### Watching the file root

A file written to disk is not a note until someone puts it. `watch` does that: it looks at chosen files under `NOTELET_FILE_ROOT` and puts those that changed to the note of the same relative path on the remote.

```sh
export NOTELET_REMOTE_URL=https://<host>/mcp
export NOTELET_REMOTE_TOKEN_FILE=~/.notelet/token
export NOTELET_FILE_ROOT=/path/to/work
notelet-mcp watch --include 'runs/*/logs/*' --ext log,txt --dry-run   # what one round would do
notelet-mcp watch --include 'runs/*/logs/*' --ext log,txt             # every 30 s; --once for one round
```

- `--include` (once per pattern) and `--ext` are required. `*` matches inside one path segment; there is no `**`, and nothing deeper than the deepest pattern is read. Hidden files, symlinks, files over `--max-bytes` (262144), non-UTF-8 files, files that hold a NUL character and names that are no note path are left out and counted.
- A file is sent once it has been unchanged for `--settle` seconds (60), by a round every `--interval` seconds (30), so at most about 90 seconds after its last change. Content overwritten before that is not kept.
- It is one way: no merge, and a deleted file does not delete its note. The put names the version `watch` sent last, so a change made on the note in between is not overwritten: the file is reported as a conflict, and you resolve it as usual (`note_put` with `from_file` and `on_conflict: "mark"`, then `note_restore`). A note that was deleted is not created again.
- A file holding a secret of a fixed shape (a private key, a notelet, GitHub, AWS, Slack or `sk-` token, a URL with a password) is held and not sent. A URL whose host is loopback (`localhost`, `127.0.0.0/8`, `[::1]`) does not hold a file. Other secrets are not recognised. A held file is checked again when it changes, and otherwise every ten minutes: once the check finds nothing in it (after an upgrade that corrects the check, say), it is sent.
- What was sent is recorded in `$XDG_STATE_HOME/notelet/<key>/watch.json` (else `$HOME/.local/state`), with the remote's space: if the token reaches another space, nothing is sent until you remove that file. The record holds versions, hashes and what the last round failed on (path and reason), no bodies.

The rules are in the module doc of `watch`.

#### Running `watch` as a service

**Linux (systemd) only**; elsewhere run `notelet-mcp watch` in the foreground. With the environment of the example above (the token in a file):

```sh
notelet-mcp service install --name notes -- --include 'runs/*/logs/*' --ext log,txt
notelet-mcp service status                          # every service; --name for one
notelet-mcp service uninstall --name notes          # notes and the record stay
```

- `install` writes `notelet-watch-<name>.service` to `$XDG_CONFIG_HOME/systemd/user/` (else `$HOME/.config/systemd/user/`), enables it and (re)starts it; run it again after a change. `--print` (also on `uninstall`) shows the file and the commands and does nothing. Logs are in the journal.
- The unit holds the path of the binary, the arguments after `--`, `NOTELET_REMOTE_URL`, `NOTELET_REMOTE_TOKEN_FILE`, `NOTELET_FILE_ROOT`, and `XDG_STATE_HOME` and `RUST_LOG` when set. Those of these that are not set, and always `DATABASE_URL`, `NOTELET_DATABASE_URL`, `NOTELET_REMOTE_TOKEN` and `NOTELET_SPACE`, are unset for the service. No secret is written: a token given only as `NOTELET_REMOTE_TOKEN` and a URL with a user name or password are refused.
- `install` also refuses what would not work: a missing `NOTELET_REMOTE_URL` or `NOTELET_FILE_ROOT`, a URL that is not `http(s)` or has no host, a relative root or token file, `--once` or `--dry-run`, `--include` or `--ext` that `watch` would refuse, a path of the binary with `$`, and a value that is not UTF-8 or has a control character.
- `status` says whether the service runs, whether the unit matches (or the binary differs, or it was edited by hand), and what the last round did, with the files that failed (path and reason, up to 100, then the number of the rest) and those that are stopped. It reads the values from the unit, not from your shell. The last round is the last one recorded: an unchanged round is recorded once in ten minutes, and one that cannot reach the remote is not (see `journalctl --user -u notelet-watch-<name>.service`).

Logs go to stderr (`stdout` is the protocol in `stdio` mode). `RUST_LOG` selects the level (default `info`). `rmcp` is held at `info` and `sqlx` at `warn` unless `RUST_LOG` names them, because rmcp's `debug` output includes whole requests and results.

### Clients

Claude Code (user scope; `headersHelper` runs a command at connect time and merges its JSON output into the request headers, so the token is never written into a config file; see the [MCP documentation](https://code.claude.com/docs/en/mcp)):

```json
{ "mcpServers": { "notelet": {
    "type": "http", "url": "https://<host>/mcp",
    "headersHelper": "sh -c 'printf \"{\\\"Authorization\\\":\\\"Bearer %s\\\"}\" \"$(tr -d \"\\n\" < $HOME/.notelet/token)\"'"
} } }
```

Codex (`~/.codex/config.toml`; `bearer_token_env_var` sends the named environment variable as `Authorization: Bearer`, see the [config reference](https://learn.chatgpt.com/docs/config-file/config-reference)):

```toml
[mcp_servers.notelet]
url = "https://<host>/mcp"
bearer_token_env_var = "NOTELET_TOKEN"
```

### Spaces

A **space** is a named, closed set of notes in one store: the way to keep sets of notes that must not mix (say, the notes of two clients) and to manage them by name. The same path in two spaces is two independent notes, and a note and its revisions belong to exactly one space. The model is in the `notelet_core` crate doc ("Spaces"); how an entry point uses it, and what it guarantees and leaves out, is in the `notelet-mcp` crate doc ("Spaces").

- **One space per call, decided by the entry point**: the token's entry, or, for `stdio` and a `serve` without tokens, `NOTELET_SPACE`. No tool takes a space, so an agent cannot name another one. A call whose space cannot be decided is refused; there is no default space. The tool `space_current` answers `{id, name}` so an agent knows where it is.
- **Operator commands** (database only): `notelet-mcp space list | create <name> | rename <old> <new> | delete <name> --yes`. Delete removes the space with every note and revision. There is no tool for any of it.
- **Adding a space takes four steps**: `space create alpha`; `token dev --space alpha`; add the entry to the token table; restart. The table is read once at start-up, so after a rename or a delete fix the entries and restart too. A write that reaches a space deleted under a running server answers `kind: "SpaceNotFound"`, not `NotFound`.
- **Two spaces at once** are two client registrations, each with its own token (and, for local mode, its own `NOTELET_FILE_ROOT`).
- **Moving notes** between spaces is by hand: `export ./move --space alpha --prefix x`, then `import ./move --space beta`. The revisions stay in the space the notes left, even after `note_delete`; only deleting that space removes them.

Left as they are, on purpose:

- **Not physical.** All spaces share two tables; separation rests on the repository bound to one space and a contract test, not on the database. A space that must be physically apart is a second store.
- **Files carry no space.** A file under `NOTELET_FILE_ROOT` does not record where it came from, so with a shared root a body written by `to_file` from one space can be put into another by `from_file`. Use one root per registration.
- **A reference** `notelet:<path>@v<version>` is relative to its space; in another space it names another note.

### Upgrading from 0.8

Migration `0002` puts every existing note into a space named `default`. **It cannot be undone, and a 0.8 binary does not run on the new schema.** In order:

1. Prepare the new entries, `default/<actor>:<sha256>`, and `NOTELET_SPACE=default` wherever the start has no per-token spaces: with a single `NOTELET_TOKEN`, for `stdio`, and for a `serve` without tokens over a database. Do not set them on the running 0.8 server: it rejects such entries, so any restart in between stops it (setting secrets on a hosting platform usually restarts it; on Fly, `fly secrets set --stage` sets them without deploying). A 0.9 start with the old entries is refused.
2. Deploy 0.9 together with the new entries. The migration runs when `serve` starts.
3. `notelet-mcp space rename default <name>`, update the entries to the new name, restart.

A client of a 0.8 server keeps working against a 0.9 one (the tools keep their shape, one is added). A 0.9 process that uses a remote as its store asks it for `space_current`, so upgrade the remote first.

## Browser view

`serve` also answers a read-only HTML view of one space at a time under `/ui/s/<space>/`, for a person who wants to read notes without an MCP client. Every URL and page heading carries the space, and navigation stays inside it:

| route (GET) | shows |
|---|---|
| `/ui/s/<space>/` | top-level prefixes (`projects/`, `tasks/`, `lists/` and any other that exists) and a search form |
| `/ui/s/<space>/tree/<prefix>` | one page of `note_list` under the prefix (path, size in bytes, updated_at), the prefixes below it, a `next` link |
| `/ui/s/<space>/note/<path>` | the note, with version, updated_at and size: rendered from Markdown when the last path segment has no `.` or ends in `.md` / `.markdown` / `.mdx`, otherwise shown as code with numbered lines (`id="L<n>"`) |
| `/ui/s/<space>/search?q=&prefix=` | `note_search` hits with snippets |

When tokens are configured, the browser asks for HTTP Basic credentials: any user name, any listed token as the password (looked up by its sha256 digest). The token decides the space: a token of another space, an unknown space and a wrong token all get the same `401` with `WWW-Authenticate: Basic realm="notelet/<space>", charset="UTF-8"`, so nothing about a space is revealed before authentication, and a browser asks again when the space changes. The URLs of 0.8, without `/s/<space>`, still work: after authentication they answer `303` to the same page in the token's space. Without tokens (loopback binds only) there is no credential and one fixed space (`NOTELET_SPACE`), so both `/mcp` and `/ui` accept only a loopback `Host` value (`localhost`, `127.0.0.1` or `[::1]`, any port) and answer `403` otherwise; a URL naming another space is `404`. `/mcp` keeps its bearer check and `/healthz` stays open.

A phone can be signed in without typing a token: set `NOTELET_UI_SECRET_FILE` (or `NOTELET_UI_SECRET`) to a key made with `openssl rand -hex 32`, open `/ui/s/<space>/phone` on a screen signed in with Basic, and scan the QR code. It holds `https://<host>/ui/login?code=...`, valid for 300 seconds, which sets a `Secure`, `HttpOnly` session cookie for that space (7 days from the last extension, at most 30 from the login; `NOTELET_UI_SESSION_DAYS` and `NOTELET_UI_SESSION_MAX_DAYS` change them). Removing a token ends its cookies; changing the secret ends all of them. `/mcp` does not accept the cookie, and without a secret `/ui/s/<space>/phone` and `/ui/login` are `404`.

On a Markdown note page every heading has an `id`, a `¶` link to it, and right after it a reference of its section, `notelet:<path>@v<version>#L<first>-L<last> "<heading line>"`; the whole note's `notelet:<path>@v<version>` is at the top. Each is a `<code>` element that one click selects, for pasting to an agent. Lines are 1-based lines of the body as `note_get` returns it; `notelet://guides/onboarding` says how an agent resolves one (`note_get { path, first_line, last_line }` returns exactly the lines of the reference, the first being the quoted heading; including a version that `note_history` does not hold because only `note_append` moved the note on: appends add lines at the end, so the range holds as given). A code note has only the whole-note reference; each line carries `id="L<n>"`, numbered as in `note_get`. It is plain text: no script, same Content-Security-Policy.

The view is a projection, not part of the model: it calls the same `get` / `list` / `search` the tools do, has no route that writes, and adds no tool. Raw HTML in a note is shown as text, links keep only `http`, `https`, `mailto` or relative URLs, images are shown as links rather than loaded, pages carry no script and no external asset, and every page is sent with `Cache-Control: no-store`. With a remote store, each request asks the remote for its space first (one extra round trip; `502` if it does not answer), so a token moved to another space is refused at once.

## Claude Code plugin

`notelet-links` shows a link above the prompt to each note the session wrote, and `/notes` lists them. It runs on the client only. It takes a browser-view base (and space) per MCP server name, since one base cannot be right for two spaces.

```
/plugin marketplace add ynishi/notelet
/plugin install notelet-links@notelet
```

See [plugins/notelet-links/README.md](plugins/notelet-links/README.md).

## Layout

```
crates/notelet        umbrella: re-exports notelet-core under the project name (depend on this from library code)
crates/notelet-core   domain, ports (NoteRepo: the notes of one space; Spaces), services, Postgres adapter, in-memory adapter, migrations
crates/notelet-mcp    the binary: config from env, bearer middleware, rmcp tools + resources, HTTP / stdio
plugins/notelet-links Claude Code plugin: links to the notes a session wrote (client side only)
```

Design notes are in the crate docs (`cargo doc --open`), starting at `notelet_core`. The code documentation is the design document; there is no separate one to drift.

## Develop

```sh
just check           # fmt + clippy
just test            # unit tests (no database needed)
just test-pg-local   # Postgres integration test on a throwaway Docker Postgres
just pg-up / pg-down # start / remove that container by hand (test-pg uses it unless NOTELET_TEST_DATABASE_URL is set)
just dev             # run `serve` against the dev database in the environment
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [PUBLIC_DEVELOPMENT.md](PUBLIC_DEVELOPMENT.md).

## License

Dual-licensed under MIT or Apache-2.0, at your option.
