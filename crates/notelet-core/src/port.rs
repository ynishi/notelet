//! The storage ports. [`NoteRepo`] is the whole contract between the service
//! and an adapter for notes; [`Spaces`] is the contract for the spaces that
//! hold them.
//!
//! **A `NoteRepo` is the notes of one space.** Its ten methods (the count is
//! unchanged by line ranges and listing hints: only the arguments and answers
//! of `get_view` and `list` grew) take no space
//! argument: the space is fixed when the repository is made, and every
//! method works inside it and nowhere else. There are four implementations:
//! the Postgres adapter ([`crate::pg`]) and the in-memory adapter
//! ([`crate::memory`]) in this crate, and, in `notelet-mcp`, the remote
//! adapter, which forwards each method to the MCP tool of another notelet
//! and so lets a process serve with no database, and the local cache, which
//! answers from a snapshot of such a remote. The last two cannot honour a
//! space argument at all: the other notelet decides the space by the token
//! it is given, which is why the space is not an argument. The MCP binary
//! holds the chosen one as `Arc<dyn NoteRepo>`. An adapter that is not the
//! store itself may also not be able to honour every other argument: the
//! remote one cannot send `by` (the remote records the actor of the token
//! it presents), which is why `by` is the caller's request, not a
//! guarantee.
//!
//! **[`Spaces`] makes the bound repositories.** The Postgres repository is
//! made only by [`Spaces::open`] (its constructor is crate-private), so a
//! Postgres repository without a space does not exist; the in-memory spaces
//! hand theirs out the same way. The one other way to get an in-memory
//! repository is [`crate::memory::MemoryNoteRepo::default`], a separate
//! store with a single hidden space, for tests. `notelet-mcp` does not call
//! the port directly either: [`crate::service::SpaceService`] stands in front
//! of it, so a transport touches services only.
//!
//! The port carries the locking semantics ([`NoteRepo::put`],
//! [`NoteRepo::delete`]) because the check-and-write must be atomic inside
//! the adapter (a transaction in Postgres, a mutex in memory); the service
//! cannot compose it from a `get` and a `set` without a race.

use std::sync::Arc;

use async_trait::async_trait;

use crate::domain::{
    DumpEntry, Excerpt, Filter, Listing, Note, NotePath, NoteView, Page, PageOut, PrefixProbe,
    Revision, RevisionMeta, SearchHit, Space, SpaceName,
};
use crate::error::CoreError;

/// A space that was opened: the value that names it and the repository bound
/// to it. Both come from the one lookup in [`Spaces::open`], so the repository
/// and the id and name shown for it cannot disagree.
#[derive(Clone)]
pub struct OpenSpace {
    pub space: Space,
    pub repo: Arc<dyn NoteRepo>,
}

/// The spaces of one store: named, closed sets of notes. A space owns its
/// notes and their revisions; removing the space removes them. Which space a
/// call reaches is never an argument of a note operation, it is decided by
/// which repository the caller holds (see [`Spaces::open`]).
///
/// Names are validated before they get here ([`SpaceName`]); the adapter
/// decides whether a name is taken or missing and answers
/// [`CoreError::SpaceExists`] or [`CoreError::SpaceNotFound`]. No operation
/// creates a space as a side effect: a mistyped name in `open` creates
/// nothing.
#[async_trait]
pub trait Spaces: Send + Sync {
    /// The space called `name`, with the repository of its notes.
    /// [`CoreError::SpaceNotFound`] if there is none. The repository stays
    /// bound to this space's id for as long as it lives: if the space is
    /// deleted or renamed afterwards, the repository still means the same
    /// space (renamed) or no space at all (deleted; every write then, `put`,
    /// `append` and `delete` alike, answers [`CoreError::SpaceNotFound`] and
    /// changes nothing, also a replace or a delete of a note that went with
    /// the space; reads come back empty).
    async fn open(&self, name: &SpaceName) -> Result<OpenSpace, CoreError>;

    /// Every space, ordered by name.
    async fn list(&self) -> Result<Vec<Space>, CoreError>;

    /// Make an empty space. [`CoreError::SpaceExists`] if the name is taken.
    async fn create(&self, name: &SpaceName) -> Result<Space, CoreError>;

    /// Change the name of the space `from` to `to`; the id, and so every
    /// note and revision, stays. [`CoreError::SpaceNotFound`] if `from` does
    /// not exist, [`CoreError::SpaceExists`] if `to` is taken by another
    /// space. Renaming a space to its own name changes nothing and succeeds.
    async fn rename(&self, from: &SpaceName, to: &SpaceName) -> Result<Space, CoreError>;

    /// Remove the space with all its notes and revisions.
    /// [`CoreError::SpaceNotFound`] if there is none. It cannot be undone.
    async fn delete(&self, name: &SpaceName) -> Result<(), CoreError>;
}

/// What `put` reports: the note as stored, and whether anything changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutResult {
    pub note: Note,
    /// `false` when the body was identical to the current one: no version
    /// bump, no revision. Makes re-runs and retries idempotent.
    pub changed: bool,
}

/// The notes of one space, keyed by path. The same path in another space is
/// another note: nothing here reads, writes, lists, searches, dumps or
/// recalls the history of a note outside the space the repository is bound
/// to. An implementation that is not given its space by a [`Spaces`] (the
/// remote and cache adapters of `notelet-mcp`) is bound by whoever decides
/// the space on its far side.
#[async_trait]
pub trait NoteRepo: Send + Sync {
    /// The note at `path`, if any.
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError>;

    /// The note at `path` as a read returns it: [`NoteView`], whose body is
    /// the part selected by `excerpt` (a tail or a range of lines, see
    /// [`Excerpt`]; [`Excerpt::whole`] for all of it). The same fetch as
    /// [`NoteRepo::get`]; the cut happens in [`NoteView::of`] (through
    /// [`crate::domain::excerpt_span`]), so adapters cannot disagree about it,
    /// and a line range outside the note is [`CoreError::InvalidLines`]. An
    /// adapter that asks another notelet may pass a [`Tail`](crate::domain::Tail)
    /// on ([`Excerpt::as_tail`]) but cuts a line range itself.
    async fn get_view(
        &self,
        path: &NotePath,
        excerpt: &Excerpt,
    ) -> Result<Option<NoteView>, CoreError>;

    /// Create or replace the body with optimistic locking.
    ///
    /// * `expected = None`: create. Fails with [`CoreError::VersionConflict`]
    ///   (carrying the current version) if the note already exists.
    /// * `expected = Some(v)`: replace only if the current version is `v`;
    ///   otherwise [`CoreError::VersionConflict`]. [`CoreError::NotFound`] if
    ///   there is no note.
    ///
    /// On replace, if the new body equals the current one nothing is written
    /// (`changed = false`). Otherwise the previous body is recorded as a
    /// [`Revision`] under the old version and the version becomes `old + 1`.
    /// A create starts at 1, or one past the highest revision still kept
    /// for the path (a note re-created after [`NoteRepo::delete`]), so
    /// versions never repeat within a path.
    async fn put(
        &self,
        path: &NotePath,
        body: &str,
        expected: Option<i64>,
        by: &str,
    ) -> Result<PutResult, CoreError>;

    /// Append `text` (already newline-normalised by the service) to the end
    /// of the body, creating the note if needed. No version check, no
    /// revision: an append cannot lose anyone's content. Successive appends
    /// are also the way to upload a large body in chunks.
    async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError>;

    /// Remove the note, keeping its current body as the last revision so
    /// `history` can still read it. `expected` must match the
    /// current version (else [`CoreError::VersionConflict`]): a delete
    /// names the version it read, like a replacing `put`, so it can never
    /// remove a change the caller did not see.
    /// [`CoreError::NotFound`] if there is no note. Returns the note as it
    /// was. `by` is not recorded: the kept revision carries the last
    /// writer's `updated_by`, and nothing names who deleted it.
    async fn delete(&self, path: &NotePath, expected: i64, by: &str) -> Result<Note, CoreError>;

    /// Notes whose path starts with `prefix` (empty = all) and satisfy every
    /// filter, ordered by path, paged.
    ///
    /// The hint is part of the contract. When the page returned is empty and
    /// `probe` is `Some`, the adapter collects a [`crate::domain::PrefixScan`] of this space's
    /// notes (whether any note starts with `prefix`, filters ignored; the
    /// paths that start with [`PrefixProbe::scan_prefix`], in path order, at
    /// most [`PrefixProbe::MAX_SCAN`]) and answers
    /// `Listing::empty(probe.hint(scan))`. In every other case the answer is
    /// `Listing::of_page(page)` (hint `NotLooked`). The adapter collects the
    /// facts and decides nothing about them. An adapter that asks another
    /// notelet does not send the probe; it reads the hint that notelet
    /// returns.
    async fn list(
        &self,
        prefix: &str,
        filters: &[Filter],
        page: &Page,
        probe: Option<&PrefixProbe>,
    ) -> Result<Listing, CoreError>;

    /// Notes whose path or body contains `text` (case-insensitive substring),
    /// under `prefix`, ordered by path, paged. The snippet is a window around
    /// the first occurrence in the body, or the start of the body when only
    /// the path matches.
    async fn search(
        &self,
        text: &str,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<SearchHit>, CoreError>;

    /// Replaced (or deleted) bodies of `path`, newest first, at most `limit`.
    async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError>;

    /// The same revisions as [`NoteRepo::history`] without their bodies
    /// (size in bytes instead), so the bodies are never read.
    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError>;

    /// Paths and full bodies under `prefix`, ordered by path, paged. For
    /// backups and for leaving: a dump is a file tree.
    async fn dump(&self, prefix: &str, page: &Page) -> Result<PageOut<DumpEntry>, CoreError>;
}

#[async_trait]
impl<T: NoteRepo + ?Sized> NoteRepo for Arc<T> {
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
        (**self).get(path).await
    }
    async fn get_view(
        &self,
        path: &NotePath,
        excerpt: &Excerpt,
    ) -> Result<Option<NoteView>, CoreError> {
        (**self).get_view(path, excerpt).await
    }
    async fn put(
        &self,
        path: &NotePath,
        body: &str,
        expected: Option<i64>,
        by: &str,
    ) -> Result<PutResult, CoreError> {
        (**self).put(path, body, expected, by).await
    }
    async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError> {
        (**self).append(path, text, by).await
    }
    async fn delete(&self, path: &NotePath, expected: i64, by: &str) -> Result<Note, CoreError> {
        (**self).delete(path, expected, by).await
    }
    async fn list(
        &self,
        prefix: &str,
        filters: &[Filter],
        page: &Page,
        probe: Option<&PrefixProbe>,
    ) -> Result<Listing, CoreError> {
        (**self).list(prefix, filters, page, probe).await
    }
    async fn search(
        &self,
        text: &str,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<SearchHit>, CoreError> {
        (**self).search(text, prefix, page).await
    }
    async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError> {
        (**self).history(path, limit).await
    }
    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError> {
        (**self).history_meta(path, limit).await
    }
    async fn dump(&self, prefix: &str, page: &Page) -> Result<PageOut<DumpEntry>, CoreError> {
        (**self).dump(prefix, page).await
    }
}
