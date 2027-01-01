# Onboarding

notelet is a store of Markdown notes addressed by path. There are no
directories, only a naming convention the prefix listing makes useful:

```
projects/<repo>/journal.md      append-only working log, one per repository
projects/<repo>/drafts/<x>.md   design drafts
tasks/<task>/<file>.md          analysis and task notes
lists/<name>.md                 private lists the agent consults
```

A path is slash-separated segments of `[A-Za-z0-9._-]`. Nothing else is
accepted: no spaces, no `..`, no leading slash.

Nested projects keep their `/` as is and may go deep:
`projects/x/sub-a/journal.md` is a fine path. Narrow with a prefix
(`note_list { prefix: "projects/x/sub-a/" }`) rather than flattening the
name.

Sizes (`size` in listings, history and write results) are bytes of UTF-8,
not characters. Cursors are exclusive: a page starts strictly after the
path you pass.

## One pass through the tools

1. **Write a journal line.** `note_append { path: "projects/x/journal.md", text: "2026-10-12 started the migration" }`. The note is created if missing; the text lands on its own line. No version is needed. At session start, read the journal's end with `note_get { path: "projects/x/journal.md", tail_lines: 20, max_bytes: 8000 }` (or similar); `size` and `truncated` tell you it is partial.
2. **Read a document.** `note_get { path: "tasks/t/plan.md" }` returns the body and its `version`. Keep the version. For the end of a long note use `note_get { path, tail_lines: 20, max_bytes: 8000 }`: `tail_lines` selects the last lines, `max_bytes` caps what comes back (cut on a line start where possible), and the answer's `size` (the whole body in bytes) and `truncated` say it is partial. To read only some lines (a section a person pointed you to, or a long note in pieces) use `note_get { path, first_line: 40, last_line: 80 }`: lines are 1-based and both ends are included, either may be left out (`first_line` alone reads to the end, `last_line` alone from line 1), and `truncated: true` then means "a part of the note", not necessarily the end. A range outside the note, a 0, `first_line` after `last_line`, or a range together with `tail_lines` / `max_bytes` is refused (`kind: "Validation"`, `reason: "lines"`) and the message says how many lines the note has; a range is never rounded, so a successful answer is exactly the lines you asked for. Never `note_put` a body read with `truncated: true`.
3. **Replace a document.** `note_put { path, body, expected_version: <the version you read> }`. If someone wrote in between you get `kind: "Conflict"` with `current_version`; read again, merge, retry. To create a document that must not exist yet, omit `expected_version`. Every write answers `{ path, version, updated_at, size, sha256, changed }`; compare `size` / `sha256` with what you sent instead of reading the body back.
4. **Find things.** `note_list { prefix: "projects/x/" }` for metadata (no bodies); add `filters` to narrow (see `notelet://guides/filters`). `note_search { text: "release-plz" }` for a case-insensitive substring over paths and bodies, with a snippet. An empty first page is not proof that nothing is there: when no filter hid notes under the prefix, the answer also carries `nearby`, up to 5 existing paths or directories close to the prefix (`note_list { prefix: "projects/foo/" }` may answer `nearby: ["projects/foo-proto/"]`). `nearby: []` means none is close; an empty list with no `nearby` makes no such statement (a filter removed every note, or the page was a later one). It only catches a name that begins the same way (its first three characters), so a mistyped start is a case for `note_search`.
5. **Recover.** `note_history { path }` lists the bodies that `note_put` replaced or `note_delete` removed, newest first; `include_body: false` lists only their metadata.
6. **Leave or back up.** `note_dump { prefix }` returns paths and full bodies, paged (default 20, max 100 per page); written to disk it is a file tree.

A failed call answers `{ kind, message }`. `kind: "Validation"` also has `reason` (which input was refused: <!-- reasons:begin -->`path`, `filter`, `tail`, `lines`, `limit` or `space_name`<!-- reasons:end -->) and `detail` (the message without its `invalid ...: ` prefix), so you can fix the argument without parsing prose. `Conflict` carries `current_version` (see `notelet://guides/locking`).

## Files instead of context (local mode)

When the operator sets `NOTELET_FILE_ROOT` (an existing directory, outside any repository checkout, since note bodies are private), a body can go through a file instead of through your context. The root is given as an absolute path: notelet does not expand `~` or `$HOME`, and a relative path is taken against the working directory of the process. This works over `stdio`, and on a `serve` that is bound to a loopback address and has a token; with no root, or on a hosted server, these parameters and `note_restore` are not listed. File names are relative to the root; absolute names, `..`, a trailing `/` and links that lead out of the root are refused.

- `note_get { path, to_file: "work/doc.md" }` writes the body to the file (overwriting it, unless it holds an unresolved conflict; restore or delete that first) and answers `version`, `size` and `sha256` without `body`. It cannot be combined with `tail_lines`, `max_bytes`, `first_line` or `last_line`: a partial body in a file would later replace the whole note.
- `note_put { path, from_file: "work/doc.md", expected_version }` reads the new body from the file (give exactly one of `body` and `from_file`). Locking is unchanged; compare the answer's `sha256` with the file's.
- When the put loses the lock, `on_conflict: "mark"` rewrites the file in git's marker form with line counts: `ours` is your file, `base` the version you read (when `note_history` still has it), `theirs` the current body. `note_restore { file, source: "ours" | "theirs" | "base" }` turns it back into one side, byte for byte, and answers `expected_version` (the theirs version, for the next put) and `section_version`. A file with notelet's own header lines is never put. See `notelet://guides/locking`.

The operator may name paths, such as `notes/*/drafts/*`, whose file is written by the put itself (`NOTELET_WRITE_FILES`). There `note_put` and `note_append` bring the file of the same name under the root to the note, so do not write that file yourself after a put, and the answer has `local_file`:

- `state: "written"` or `"unchanged"`: the file has the body of `version`.
- `state: "kept"`: the file was left as it is, for the `reason` named (for example `changed_by_hand`); `message` says what to do. `"failed"`: it could not be read or written, or the note could not be read, or the time for that ran out (waiting for an earlier write of the same path counts). Either way the put or append itself stands.

On those paths **the note comes first** and the file is a copy of it; a file is replaced only when nothing is lost by it, and there is no merge. A write that does not pass through this process (another client, or HTTP directly to the hosted notelet) does not reach the file.

The operator may also run `notelet-mcp watch`, which puts chosen files under the file root to the note of the same relative path by itself (for example those matching `runs/*/logs/*`, which a program writes), about 90 seconds after their last change. It is best to keep these paths apart from those of `NOTELET_WRITE_FILES`: a path in both is written from two sides and gets conflicts easily. Do not `note_put` such a file by hand as well: when the bodies differ, whichever comes second gets a conflict. On a path that `watch` sends, **the file comes first**. `watch` never overwrites a note that changed since it last sent the file, and never deletes one. A file it reports as a conflict is resolved as in `notelet://guides/locking`.

On Linux (systemd) only, the operator may keep `watch` running as a user service (`notelet-mcp service install --name <name> -- <watch arguments>`); `notelet-mcp service status` says whether it runs and lists the files that failed in the last recorded round and those that are stopped.

## Which space you are in

Notes live in a **space**: a named, closed set of notes. Everything you read
(`note_get`, `note_list`, `note_search`, `note_dump`, `note_history`) and write
is in the one space your connection reaches, and the same path in another space
is another, independent note. No tool takes a space: the operator decides it
(by your token, or by how the server was started), and you cannot name another.
`space_current` (no arguments) answers `{ "id": <n>, "name": "<name>" }`, so you
can tell where you are. A write that answers `kind: "SpaceNotFound"` means the
space itself is gone (it is not a missing note: do not create the note again);
tell the operator.

## Bulk import and export

Moving a whole file tree in or out is not done through MCP tools (it would
pass every body through an agent's context). The operator runs the binary
against the database instead, naming the space:

```
notelet-mcp import <dir> --space <name> [--prefix projects/x] [--dry-run]
notelet-mcp export <dir> --space <name> [--prefix projects/x]
```

`import` maps each file to `<prefix>/<path relative to dir>`, replaces
existing notes at their current version (identical bodies are left
alone), skips hidden files, symlinks, non-UTF-8 files and invalid paths,
and prints `created / updated / unchanged / skipped / failed` counts.
`export` writes every note to `<dir>/<path>`. The space must exist; moving
notes from one space to another is `export` then `import`, by hand (the
originals' history stays in the space they left).

## References a human gives you

A person reading a note in the browser view can copy a reference and paste it to you:

```
notelet:<path>@v<version>                              the whole note
notelet:<path>@v<version>#L<first>-L<last> "<heading>"  one section
```

A reference carries no space: it names the note at that path in the space you are in (`space_current`), so one pasted from another space may name another note or none.

Lines are 1-based lines of the Markdown body exactly as `note_get` returns it (not of the rendered page). A section runs from its heading line to the line before the next heading of the same or a higher level, or to the last line. The quoted text is that heading line as written.

To resolve one: `note_get { path, first_line: <first>, last_line: <last> }` reads exactly those lines (the answer's `version` tells you whether the note is the version the reference names; the line numbers are the ones above, so the first line you get is the quoted heading). If `version` equals `<version>`, the range is exact. A `note_get { path }` of the whole note works too. If the note has moved on:

- Moved on by `note_append` only: the old version is not in `note_history` (it holds only bodies that `note_put` replaced or `note_delete` removed), but appends only add lines at the end, so lines 1..N of the old version are unchanged and the range can be used as given. The last section may now run longer.
- Moved on by `note_put`: the range may be stale. Read the version the person saw with `note_history { path }`, find the quoted heading line in the current body, and take the section from there. If that line occurs more than once, take the occurrence with the same index (n-th) as in the version the reference names. If the heading no longer exists, say so instead of guessing.

## What notelet does not do

Its tools do not render, link, or structure notes. It does not know about users.
It does not search with a query language or an index. If you need any of
those, build them next to notelet on top of `note_dump`, not inside it.

A human can read a space in a browser at `/ui/s/<space>/` on `serve` (read-only, HTTP Basic with a token of that space as the password; a token of another space is refused); it is a projection for people, not a tool, so agents keep using the tools above.

`note_put` and `note_append` record `updated_by`: the actor of the token the client authenticated with (one token per client, chosen by the operator), or the server's fallback name when the server runs without tokens or over stdio. You cannot set it yourself, and two clients sharing one token look the same. `note_delete` keeps the last writer's revision and does not name who deleted.
