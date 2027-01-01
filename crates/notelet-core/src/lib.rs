//! # notelet-core
//!
//! The domain, ports and storage adapters of **notelet**: a deliberately thin,
//! hosted store for Markdown notes that coding agents read and write over MCP.
//!
//! ## Why it exists
//!
//! Agents accumulate working state: journals, design drafts, private lists.
//! Keeping that state as files inside a repository checkout leaks (an agent
//! quotes a path or a paragraph into a public file) and scatters (every host,
//! worktree and archive ends up with a different copy). Keeping it in a
//! feature-rich knowledge tool costs more to maintain than the notes are
//! worth. notelet is the minimum in between: a key-value store of Markdown
//! bodies addressed by a path, with one lock, one history table, and a filter
//! that is a thin wrapper over SQL.
//!
//! ## The model
//!
//! ```text
//! Space       a named, closed set of notes: a surrogate id that never changes, and a name
//!             ([a-z0-9][a-z0-9-]{0,31}) that is unique and can be changed
//! Note        (space, path) -> body (Markdown), version, updated_at, updated_by
//! Excerpt     a read may return only a part of a body: the Tail (tail_lines >= 1 selects the
//!             last lines, max_bytes >= 1 caps the bytes) or Lines (first_line / last_line,
//!             1-based, inclusive, either may be left out); the view carries the whole
//!             body's size and truncated, and a truncated body must never be written back
//!             with `put`
//! Revision    the body a `put` replaced or a `delete` removed, keyed by (space, path, version)
//! Filter      field (path | updated_at | updated_by) × op (eq ne like ilike gt lt gte lte) × value
//! Page        limit (1..=1000; dump 1..=100; history 1..=50; out of range is refused, not clamped)
//!             + exclusive keyset cursor (the last path of the previous page)
//! Listing     a Page of note metadata, and when it is empty and a prefix was given, a
//!             PrefixHint: what is known about that prefix (see below)
//! ```
//!
//! **A line** is defined once, by [`domain::Lines`]: the body is split on
//! `\n`, one trailing `\n` does not start a line (the count of
//! [`str::lines`]), a `\r` stays in its line, an empty body has no lines.
//! [`domain::tail_start`], [`domain::excerpt_span`] and the browser view of
//! `notelet-mcp` (`#L<a>-L<b>` references, the code view's line numbers) all
//! ask it, so a reference a person was given selects the same lines when it is
//! read with `first_line` / `last_line`.
//!
//! **An excerpt** ([`domain::Excerpt`], built from a [`domain::ReadRequest`]
//! by [`domain::Excerpt::parse`], which alone judges the combination of
//! arguments) is applied by [`domain::NoteView::of`], the only place that cuts
//! a body, through the pure function [`domain::excerpt_span`]. A tail read
//! ([`domain::Tail`]) returns the end of the body, cut on a line boundary where
//! it can (a single line longer than `max_bytes` is cut on a char boundary
//! instead; if `max_bytes` is smaller than the UTF-8 width of the last
//! character the result is empty and `truncated`); [`domain::tail_start`] is
//! its cut. A line range ([`domain::LineRange`]) returns the lines `first..=last`
//! (a missing `first` is 1, a missing `last` is the last line), with the `\n`
//! that ends the last of them. A range is refused, not rounded: line 0,
//! `first_line` after `last_line`, a `first_line` or `last_line` past the
//! last line (the message says how many lines the note has; a note with no
//! lines has no range), and the line arguments combined with `tail_lines` or
//! `max_bytes`, are all [`CoreError::InvalidLines`]. So a successful answer is
//! always exactly the lines that were asked for. `size` is always the whole
//! body in bytes, the number `note_list` reports, and `truncated` says the
//! body returned is not the whole body (for a range, `[1, line count]` is the
//! whole body and not truncated).
//!
//! **A listing that comes back empty** says what it knows about its prefix,
//! so that an agent does not read "nothing" as "there is nothing like that".
//! The whole judgment is [`domain::PrefixProbe`]: whether to look at all
//! ([`domain::PrefixProbe::for_listing`]: not on a later page, not for an empty
//! prefix), how a prefix reads (`projects/foo/` is a directory `foo` under
//! `projects/`; there is still no directory object, only a reading of the
//! string), which paths are candidates (those starting with the parent and
//! the first three characters of the name, which a path index answers), what
//! counts as near (the first segment under the parent, ranked by the leading
//! characters it shares with the name, then by text, at most
//! [`domain::PrefixProbe::MAX_NEARBY`]), and whether the prefix has notes
//! after all that the filters removed. An adapter only collects the facts, a
//! [`domain::PrefixScan`] (at most [`domain::PrefixProbe::MAX_SCAN`] paths),
//! and the answer is a [`domain::PrefixHint`]: `NotLooked`, `PrefixHasNotes`
//! or `Nearby(paths)` (possibly empty: looked, nothing is near). A typo within
//! the first three characters is not found; a directory a little longer or
//! shorter than asked for (`foo-proto` for `foo`) is. The hint is
//! part of the [`port::NoteRepo::list`] contract, so [`service::NoteService`]
//! still makes one repository call; a caller that does not want it passes
//! [`domain::ListHint::Skip`], which makes a local adapter run no lookup (over
//! a remote store the remote may still look, and the answer is ignored).
//!
//! Paths are slash-separated segments of `[A-Za-z0-9._-]`; the tree is only
//! a naming convention (`projects/<repo>/journal.md`, `tasks/<task>/...`,
//! `lists/<name>.md`), there is no directory object.
//!
//! ## Spaces
//!
//! A space is a named, closed set of notes: the way to keep sets of notes
//! that must not mix, and to manage them by name (list, create, rename,
//! delete). The rules, each with one owner:
//!
//! 1. A note and its revisions belong to exactly one space.
//! 2. Every note operation runs inside one space; none spans two. The ten
//!    methods of [`port::NoteRepo`] take no space argument: a repository is
//!    the notes of one space, bound when it is made.
//! 3. Nothing can be written to a space that does not exist. A space is made
//!    only by [`port::Spaces::create`]; [`port::Spaces::open`] of an unknown
//!    name is [`CoreError::SpaceNotFound`] and creates nothing, so a mistyped
//!    name does not make a space. A write that reaches a space deleted after
//!    its repository was bound is also `SpaceNotFound`.
//! 4. Deleting a space deletes its notes and revisions.
//! 5. A name is checked in one place, [`domain::SpaceName::parse`]; nothing
//!    that holds a `SpaceName` checks it again.
//! 6. Which space a call reaches is not decided here. The core answers for the
//!    space whose repository it is given; choosing one per call, from a
//!    credential or the start-up configuration, belongs to the entry point
//!    (`notelet-mcp`), never to a tool argument, and a call whose space
//!    cannot be decided is refused there. The core has no default space.
//!
//! The same path in two spaces is two independent notes with their own
//! versions and history. [`service::SpaceService`] is how a transport gets a
//! [`service::NoteService`] for one space (with the space's id and name) and
//! manages spaces; [`port::Spaces`] is the port behind it.
//!
//! What is *not* promised: the separation is **not physical**. All spaces
//! share the same two tables, and in the SQL text the `space_id` condition on
//! each statement is discipline, not structure; what keeps spaces apart is
//! the id the bound repository holds, and the guard is the contract test run
//! against both adapters (`cargo test -p notelet-core`, and
//! `just test-pg-local` for Postgres). A space that must be physically apart
//! is a second store, or later another implementation of [`port::Spaces`] (a
//! database per space), which is why the mechanism sits behind that port.
//! References between notes (`notelet:<path>@v<version>`) are relative to
//! their space, and files that a transport writes outside the store carry no
//! space; both are the transport's to document. Moving notes between spaces
//! is an export and an import by hand: no operation does it, and the revisions
//! stay in the space the notes left (only deleting that space removes them).
//!
//! ## Locking
//!
//! `put` is optimistic: the caller passes the version it last read; the store
//! replaces the body only if that is still the current version, otherwise it
//! answers [`CoreError::VersionConflict`] with the current version. There is
//! no lease and no explicit lock. A `put` without a version means "create": if
//! the note exists, or another create wins the race for a new path, it
//! answers `VersionConflict` with the current version. A `put` of a body
//! identical to the current one changes nothing (`changed: false`), so
//! retries are idempotent. `append` needs no version at all: it adds a line
//! to the end and cannot clobber anyone. `delete` always names the version it
//! read and removes the note only if that is still the current version
//! (otherwise `VersionConflict`), so no write removes a change its caller
//! never saw. It keeps the removed body as the last revision. Every write
//! stamps `updated_at` with the time of the write itself (not of the
//! transaction start), so for one note `updated_at` never runs backwards
//! against `version`. That is per note only: across notes `updated_at` is not
//! a change feed, since a long transaction on one note can commit after a
//! reader has seen a later stamp on another. Every write answers a
//! [`domain::WriteOutcome`] (version, byte size, SHA-256, changed); for
//! `delete` these describe the note it removed.
//!
//! ## Errors and logging
//!
//! The one error type is [`CoreError`]. A variant with a cause (`Storage`)
//! keeps it as `source()` and never repeats it in `Display`; `chain()`
//! renders the error and its causes on one line, for a message or a log
//! field. `Contended` is a create that lost its race twice; `VersionConflict` is the
//! optimistic lock; `InvalidPath` / `InvalidFilter` / `InvalidTail` /
//! `InvalidLines` / `InvalidLimit` are validation; `NotFound` is a missing
//! note; `Storage` is everything the adapter could not do. The space errors
//! are `SpaceNotFound` (no such space, a kind of its own so that nobody takes
//! it for a missing note and creates the note again), `SpaceExists` (a
//! conflict on the name) and `InvalidSpaceName` (validation). Which errors are
//! validation, and of which [`ValidationKind`], is answered by
//! [`CoreError::validation_kind`] alone (built, with its inverse
//! [`CoreError::validation`], from one list in `error`); how a transport
//! spells a kind on its wire is the transport's.
//!
//! The core never logs. It returns errors; the transport decides what to
//! record and at which level. A chain may name a path (a constraint message
//! does), never a body. A validation error quotes the rejected input (a
//! path, an unknown filter field or op, an unparsable `updated_at` value);
//! the MCP tools log these at `debug`, and `import` logs a rejected file
//! path at `warn`. The enum is `#[non_exhaustive]`.
//!
//! ## Layout (lightweight DDD / Clean)
//!
//! | module | role |
//! |---|---|
//! | [`domain`] | value types and their validation; no I/O |
//! | [`port`] | the [`port::NoteRepo`] trait (the notes of one space) and the [`port::Spaces`] trait |
//! | [`service`] | [`service::NoteService`]: validation, then one repo call; [`service::SpaceService`]: the spaces, and a `NoteService` per space |
//! | [`pg`] | the Postgres adapter (sqlx); the only module that knows SQL |
//! | [`memory`] | an in-memory adapter for tests and dry runs, the same shape as the Postgres one |
//!
//! Everything a transport (the MCP binary) needs is [`service::SpaceService`]
//! and the [`service::NoteService`] it hands out; it never touches a
//! repository directly. (The remote and cache adapters of `notelet-mcp` are
//! the exception that implements [`port::NoteRepo`]; they are stores, not
//! callers.)
//!
//! ## What is deliberately absent
//!
//! Tree structure, node types, properties, projections, snapshots, diffs,
//! tags, a query language, full-text indexing, users. If a need for one of
//! these appears, the answer is usually a path convention or a second small
//! tool, not a feature here.
//!
//! Tables: three. `spaces`, and the notes and revisions that belong to a
//! space. Spaces are in the model (see above); more tables are not.
//!
//! **A decided exception: the note keeps a natural key.** The usual rule is
//! a surrogate id for anything with a lifecycle and a stored identity, and a
//! natural key alone as primary key is avoided. A note is keyed by
//! `(space, path)`, with no surrogate, because the path is the identity of a
//! note, not an attribute that changes (a rename is another note), and
//! because revisions are found by path: after a delete the history of that
//! path still answers, and a re-created note continues the version. A
//! surrogate id would make a deleted and a re-created note two things and
//! break both. A space does get a surrogate id (`SpaceId`), because its name
//! can change.
//!
//! There is no tool that crosses spaces and no reference between them: two
//! sets of notes that must not mix are two spaces, and moving a note from one
//! to another is done by hand outside notelet, on top of `note_dump`.
//!
//! The local file projection in `notelet-mcp` (`to_file`, `from_file` and the
//! conflict file) is an I/O variant of get/put, not a model object, in the
//! same way as `/ui`: the core knows nothing of it. The same holds for the
//! file that `notelet-mcp` writes after a put or an append on a path its
//! operator chose (`NOTELET_WRITE_FILES`), and for
//! `notelet-mcp watch`, which puts files to their notes as they change: the
//! record of what it last sent is its own, on the machine that runs it, and
//! the model here does not change for it.

#[cfg(test)]
mod contract_tests;
pub mod domain;
pub mod error;
pub mod memory;
pub mod pg;
pub mod port;
pub mod service;

pub use domain::{
    DumpEntry, Excerpt, Field, Filter, LineRange, Lines, ListHint, Listing, Note, NoteMeta,
    NotePath, NoteView, Op, Page, PageOut, PrefixHint, PrefixProbe, PrefixScan, ReadRequest,
    Revision, RevisionMeta, SearchHit, Space, SpaceId, SpaceName, Tail, WriteOutcome,
};
pub use error::{CoreError, ValidationKind};
pub use memory::{MemoryNoteRepo, MemorySpaces};
pub use pg::{PgNoteRepo, PgSpaces};
pub use port::{NoteRepo, OpenSpace, PutResult, Spaces};
pub use service::{History, NoteService, SpaceNotes, SpaceService};
