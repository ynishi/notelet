//! Writing the local file of a note that was just put or appended to, for the
//! paths the operator chose (`NOTELET_WRITE_FILES`). Local mode only (see
//! [`crate::server`]); the disk is reached through [`crate::files::FileRoot`].
//!
//! ```text
//! note_put / note_append ─▶ note ─ ok ─ path matches? ─ no ─▶ the answer of before
//!                                              │ yes
//!                       read the file ─▶ judge ─┬ write (read again first) ─▶ file
//!                                               ├ same
//!                                               └ kept / failed, with a reason
//! ```
//!
//! # The rule
//!
//! **The note comes first, and a file is replaced only when nothing is lost by
//! it**: it is missing, or every byte of it is the start of a body that the
//! note still has or had in its history. "The start" and not only "the whole"
//! because `note_append` keeps no revision: the body before an append is a
//! prefix of the body after it. The result of the file never changes the
//! result of the put or the append.
//!
//! # Two judgments
//!
//! [`judge_without_history`] looks at the file, the new body and the body the
//! note had before this call. Only when it cannot tell does
//! [`judge_with_history`] look at the note and its history, which costs reads.
//! Their results are two types, so the second cannot answer "cannot tell".
//!
//! This is not `watch`'s [`crate::watch::decide::reconcile`]: that decides
//! whether a file may be sent over a note, this whether a note may be written
//! over a file.
//!
//! # Reads
//!
//! Before a put, the note is read when the path matches, the file exists and
//! the put names a version: its body, if it has that version, is the "body
//! before". Nothing is read before an append. Calls of one process on one path
//! take turns. All the reads that this module adds to one call, and its wait
//! for its turn, share [`READ_BUDGET`]; past it the file is `failed`
//! (`timed_out`), so that neither a remote that does not answer nor the calls
//! queued before this one hold back the answer of a write that already landed
//! (a client that sent an append again would add the same line twice).
//!
//! # Known limitations
//!
//! - With no local cache, or one that is not filled yet, a put on a matching
//!   path takes one more round trip, and two or three more when the file is
//!   old or was edited by hand.
//! - An edit made by hand between the last read of the file and the rename is
//!   lost.
//! - Two writes of one path at about the same time (by two processes, or two
//!   puts in parallel in one process) can leave an older body in the file, or
//!   call a file that moved on `changed_by_hand`. Both bodies are in the note,
//!   and the next write repairs it.
//! - A file whose end was only cut off by hand is the start of the note, so it
//!   is overwritten. What is lost is that it was cut, no text.
//! - A file older than the last [`Page::MAX_HISTORY_LIMIT`] revisions is
//!   `changed_by_hand`.
//! - Writes of other clients or machines do not reach the file.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use notelet_core::service::History;
use notelet_core::{CoreError, NoteService, Page};
use serde::Serialize;
use tokio::time::Instant;

use crate::config::Mode;
use crate::files::{has_notelet_header, FileRoot};
use crate::pattern::Pattern;

/// How long the reads added to one put or append, and its wait for its turn,
/// may take, together.
pub const READ_BUDGET: Duration = Duration::from_secs(5);

/// How many revisions the store keeps for a path.
const HISTORY: u32 = Page::MAX_HISTORY_LIMIT;

// ---------------------------------------------------------------------------
// the setting
// ---------------------------------------------------------------------------

/// The environment variable that chooses the paths.
pub const SETTING: &str = "NOTELET_WRITE_FILES";

/// The patterns of [`SETTING`]: the note paths whose file is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patterns(Vec<Pattern>);

impl Patterns {
    /// The whitespace-separated patterns of `raw`; `None` when there is none.
    pub fn parse(raw: &str) -> anyhow::Result<Option<Self>> {
        let patterns = raw
            .split_whitespace()
            .map(|p| Pattern::parse(p, SETTING))
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok((!patterns.is_empty()).then_some(Self(patterns)))
    }

    /// Whether the note `path` is one of them.
    pub fn matches(&self, path: &str) -> bool {
        let segments: Vec<&str> = path.split('/').collect();
        self.0.iter().any(|p| p.matches(&segments))
    }
}

/// What the start of a process knows that decides about the setting.
#[derive(Debug, Clone, Copy)]
pub struct Entrance {
    /// `stdio` or `serve`.
    pub mode: Mode,
    /// Whether the process is in local mode, or why not.
    pub local: Result<(), &'static str>,
    /// How many spaces the credentials of the process reach.
    pub spaces: usize,
}

/// Whether the files are written.
#[derive(Debug, PartialEq, Eq)]
pub enum Startup {
    /// Nothing was set.
    Off,
    /// They are, for these paths.
    On(Patterns),
    /// Set, but without effect in this process, for this reason.
    Ineffective(&'static str),
    /// The process must not start.
    Refused(String),
}

/// See [`Startup`]. `setting` is the value of [`SETTING`], as it is.
///
/// A file does not record a space ([`crate::files`]), so where two spaces
/// are served from one root, a body written for one of them would become the
/// target of a put of the other, and could get into it through `from_file` or
/// `watch`: refused.
pub fn startup(setting: Option<&OsStr>, at: Entrance) -> Startup {
    let Some(raw) = setting else {
        return Startup::Off;
    };
    let Some(raw) = raw.to_str() else {
        return Startup::Refused(format!("{SETTING} is not UTF-8"));
    };
    let patterns = match Patterns::parse(raw) {
        Ok(Some(patterns)) => patterns,
        Ok(None) => return Startup::Off,
        Err(e) => return Startup::Refused(e.to_string()),
    };
    match (at.mode, at.local) {
        (Mode::Stdio, Err(why)) => Startup::Refused(format!(
            "{SETTING} is set, but {why}: set NOTELET_FILE_ROOT or unset it"
        )),
        (Mode::Serve, Err(why)) => Startup::Ineffective(why),
        (_, Ok(())) if at.spaces > 1 => Startup::Refused(format!(
            "{SETTING} is set, but the tokens reach more than one space, and a file does \
             not record a space: run one process, with its own file root, for each space"
        )),
        (_, Ok(())) => Startup::On(patterns),
    }
}

// ---------------------------------------------------------------------------
// the answer
// ---------------------------------------------------------------------------

/// Why a file was left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptReason {
    /// It holds text that neither the note nor its history has.
    ChangedByHand,
    /// It changed between the judgment and the write.
    ChangedMeanwhile,
    /// It holds the header lines of a conflict file.
    UnresolvedConflict,
    /// It is not UTF-8.
    NotUtf8,
    /// A directory or another thing that is not a regular file is there.
    NotAFile,
    /// The note was deleted after the write.
    NoteDeleted,
}

impl KeptReason {
    /// What to do next.
    fn message(self) -> &'static str {
        match self {
            Self::ChangedByHand | Self::ChangedMeanwhile => {
                "the file was left as it is; to keep the file's side put it with note_put \
                 from_file, to take the note's side write it with note_get to_file"
            }
            Self::UnresolvedConflict => {
                "the file holds an unresolved conflict: resolve it with note_restore or by \
                 hand, then put it"
            }
            Self::NotUtf8 => {
                "the file is not UTF-8: note_get to_file takes the note's side (the file's \
                 content is lost)"
            }
            Self::NotAFile => "something that is not a regular file is there: a person has to look",
            Self::NoteDeleted => {
                "the note was deleted: if it is wanted, create it again with note_put from_file"
            }
        }
    }
}

/// Why a file could not be handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedReason {
    /// The file could not be read.
    Unreadable,
    /// The file could not be written.
    Unwritable,
    /// The note or its history could not be read.
    NoteUnreadable,
    /// The wait for the turn and the reads took longer than [`READ_BUDGET`].
    TimedOut,
}

impl FailedReason {
    /// What to do next.
    fn message(self) -> &'static str {
        match self {
            Self::Unreadable => "the file could not be read; the next write tries again",
            Self::Unwritable => "the file could not be written; the next write tries again",
            Self::NoteUnreadable => "the note could not be read; the next write tries again",
            Self::TimedOut => {
                "reading the note, or waiting for an earlier write of this path, took too \
                 long; the next write tries again"
            }
        }
    }
}

/// What happened to the file.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FileState {
    /// It now holds the body of `version`.
    Written { version: i64 },
    /// It already held the body of `version`.
    Unchanged { version: i64 },
    /// It was left as it is.
    Kept {
        reason: KeptReason,
        message: &'static str,
    },
    /// It could not be handled.
    Failed {
        reason: FailedReason,
        message: &'static str,
    },
}

impl FileState {
    fn kept(reason: KeptReason) -> Self {
        Self::Kept {
            reason,
            message: reason.message(),
        }
    }

    fn failed(reason: FailedReason) -> Self {
        Self::Failed {
            reason,
            message: reason.message(),
        }
    }
}

/// `local_file` of the answer of `note_put` and `note_append`.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct LocalFile {
    /// The name under the file root: the note's path.
    pub path: String,
    #[serde(flatten)]
    pub state: FileState,
}

// ---------------------------------------------------------------------------
// the judgments
// ---------------------------------------------------------------------------

/// What is at a name under the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Missing,
    Bytes(Vec<u8>),
    NotAFile,
    Unreadable,
}

/// A body of the note and its version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Text<'a> {
    pub body: &'a str,
    pub version: i64,
}

/// The result of [`judge_without_history`].
#[derive(Debug, PartialEq, Eq)]
pub enum Quick<'a> {
    Write(Text<'a>),
    Same {
        version: i64,
    },
    Keep(KeptReason),
    Fail(FailedReason),
    /// The note and its history have to be looked at. Holds the file.
    Undetermined(&'a [u8]),
}

/// Judge `found` against the new body and, when known, the body the note had
/// before this call. Reads nothing.
pub fn judge_without_history<'a>(
    found: &'a Found,
    new: Text<'a>,
    previous: Option<&str>,
) -> Quick<'a> {
    let bytes = match found {
        Found::Missing => return Quick::Write(new),
        Found::NotAFile => return Quick::Keep(KeptReason::NotAFile),
        Found::Unreadable => return Quick::Fail(FailedReason::Unreadable),
        Found::Bytes(bytes) => bytes.as_slice(),
    };
    if bytes == new.body.as_bytes() {
        Quick::Same {
            version: new.version,
        }
    } else if new.body.as_bytes().starts_with(bytes)
        || previous.is_some_and(|p| p.as_bytes().starts_with(bytes))
    {
        Quick::Write(new)
    } else if has_notelet_header(&String::from_utf8_lossy(bytes)) {
        Quick::Keep(KeptReason::UnresolvedConflict)
    } else if std::str::from_utf8(bytes).is_err() {
        Quick::Keep(KeptReason::NotUtf8)
    } else {
        Quick::Undetermined(bytes)
    }
}

/// The result of [`judge_with_history`].
#[derive(Debug, PartialEq, Eq)]
pub enum Settled<'a> {
    Write(Text<'a>),
    Same { version: i64 },
    Keep(KeptReason),
    Fail(FailedReason),
}

/// Whether [`judge_with_history`] needs the history: it does not when the
/// current note already covers the file.
pub fn needs_history(file: &[u8], current: Text<'_>) -> bool {
    !current.body.as_bytes().starts_with(file)
}

/// Judge a file that [`judge_without_history`] could not, against the note as
/// it is now (`None` when it is gone) and the bodies of its history (empty
/// when [`needs_history`] said no).
pub fn judge_with_history<'a>(
    file: &[u8],
    current: Result<Option<Text<'a>>, FailedReason>,
    older: Result<&[String], FailedReason>,
) -> Settled<'a> {
    let current = match current {
        Ok(Some(current)) => current,
        Ok(None) => return Settled::Keep(KeptReason::NoteDeleted),
        Err(why) => return Settled::Fail(why),
    };
    if file == current.body.as_bytes() {
        return Settled::Same {
            version: current.version,
        };
    }
    if !needs_history(file, current) {
        return Settled::Write(current);
    }
    match older {
        Ok(older) if older.iter().any(|b| b.as_bytes().starts_with(file)) => {
            Settled::Write(current)
        }
        Ok(_) => Settled::Keep(KeptReason::ChangedByHand),
        Err(why) => Settled::Fail(why),
    }
}

// ---------------------------------------------------------------------------
// the disk
// ---------------------------------------------------------------------------

/// What is at `name` now.
fn look(root: &FileRoot, name: &str) -> Found {
    let path = match root.resolve(name) {
        Ok(path) => path,
        Err(e) => {
            tracing::warn!(error = %e, "the file of a note could not be resolved");
            return Found::Unreadable;
        }
    };
    let unreadable = |e: std::io::Error| {
        tracing::warn!(error = %e.kind(), "the file of a note could not be read");
        Found::Unreadable
    };
    match std::fs::metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Missing,
        Err(e) => unreadable(e),
        Ok(meta) if !meta.is_file() => Found::NotAFile,
        Ok(_) => std::fs::read(&path).map_or_else(unreadable, Found::Bytes),
    }
}

/// Write `body` to `name` if it still holds what was judged.
fn write_if_unchanged(root: &FileRoot, name: &str, judged: &Found, text: Text<'_>) -> FileState {
    if look(root, name) != *judged {
        return FileState::kept(KeptReason::ChangedMeanwhile);
    }
    match root.write_text(name, text.body) {
        Ok(()) => FileState::Written {
            version: text.version,
        },
        Err(e) => {
            tracing::warn!(error = %e, "the file of a note was not written");
            FileState::failed(FailedReason::Unwritable)
        }
    }
}

// ---------------------------------------------------------------------------
// the procedure
// ---------------------------------------------------------------------------

/// The time the reads of one call, and its wait for its turn, have left.
#[derive(Debug)]
struct Reads {
    left: Duration,
}

impl Reads {
    fn new(budget: Duration) -> Self {
        Self { left: budget }
    }

    async fn run<F: Future>(&mut self, read: F) -> Result<F::Output, FailedReason> {
        let start = Instant::now();
        let got = tokio::time::timeout(self.left, read).await;
        self.left = self.left.saturating_sub(start.elapsed());
        got.map_err(|_| FailedReason::TimedOut)
    }
}

/// What [`WriteFiles::before_put`] learned.
#[derive(Debug)]
pub struct Before {
    previous: Option<String>,
    reads: Reads,
}

type Locks = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

fn locked(locks: &Locks) -> MutexGuard<'_, HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
    // the map holds no invariant that a panic could break
    locks.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The turn of one call on one path, or its wait for it; the entry of the path
/// goes with the last.
struct Turn<'a> {
    locks: &'a Locks,
    path: &'a str,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl<'a> Turn<'a> {
    /// Wait for the turn. A wait that is given up (the future dropped) leaves
    /// no entry behind.
    async fn take(locks: &'a Locks, path: &'a str) -> Self {
        // made before the wait, so that dropping the future drops it too
        let mut turn = Self {
            locks,
            path,
            guard: None,
        };
        let lock = Arc::clone(locked(locks).entry(path.to_string()).or_default());
        turn.guard = Some(lock.lock_owned().await);
        turn
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        let mut map = locked(self.locks);
        if map
            .get(self.path)
            .is_some_and(|l| Arc::strong_count(l) == 1)
        {
            map.remove(self.path);
        }
    }
}

/// The files of the chosen notes under one root. One per process: its locks
/// order the calls of all sessions.
#[derive(Debug)]
pub struct WriteFiles {
    root: FileRoot,
    patterns: Patterns,
    locks: Locks,
    /// [`READ_BUDGET`]; shorter in tests.
    budget: Duration,
}

impl WriteFiles {
    pub fn new(root: FileRoot, patterns: Patterns) -> Self {
        Self {
            root,
            patterns,
            locks: Locks::default(),
            budget: READ_BUDGET,
        }
    }

    /// With `budget` in place of [`READ_BUDGET`].
    #[cfg(test)]
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// Whether a write to `path` is to write its file.
    pub fn covers(&self, path: &str) -> bool {
        self.patterns.matches(path)
    }

    /// Before a put of a covered `path`: remember the body it is about to
    /// replace. A failure here does not stop the put.
    pub async fn before_put(&self, svc: &NoteService, path: &str, expected: Option<i64>) -> Before {
        let mut reads = Reads::new(self.budget);
        let mut previous = None;
        let (root, name) = (self.root.clone(), path.to_string());
        let stat = tokio::task::spawn_blocking(move || {
            root.resolve(&name)
                .is_ok_and(|p| std::fs::symlink_metadata(p).is_ok())
        });
        let exists = match stat.await {
            Ok(exists) => exists,
            Err(e) => {
                tracing::error!(error = %e, "looking for the file of a note did not finish");
                false
            }
        };
        if let (Some(expected), true) = (expected, exists) {
            match reads.run(svc.get(path)).await {
                Ok(Ok(note)) if note.version == expected => previous = Some(note.body),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::debug!(error = %e, "no body before the put"),
                Err(why) => tracing::debug!(?why, "no body before the put"),
            }
        }
        Before { previous, reads }
    }

    /// After a put of `body` that answered `version`.
    pub async fn after_put(
        &self,
        svc: &NoteService,
        before: Before,
        path: &str,
        body: &str,
        version: i64,
    ) -> LocalFile {
        let Before {
            previous,
            mut reads,
        } = before;
        let state = match reads.run(Turn::take(&self.locks, path)).await {
            Ok(_turn) => {
                let new = Text { body, version };
                self.bring(svc, &mut reads, path, new, previous.as_deref())
                    .await
            }
            Err(why) => FileState::failed(why),
        };
        LocalFile {
            path: path.to_string(),
            state,
        }
    }

    /// After an append: the new body is read from the note.
    pub async fn after_append(&self, svc: &NoteService, path: &str) -> LocalFile {
        let mut reads = Reads::new(self.budget);
        let state = match reads.run(Turn::take(&self.locks, path)).await {
            Ok(_turn) => match reads.run(svc.get(path)).await {
                Ok(Ok(note)) => {
                    let new = Text {
                        body: &note.body,
                        version: note.version,
                    };
                    self.bring(svc, &mut reads, path, new, None).await
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e.chain(), "the appended note could not be read");
                    FileState::failed(FailedReason::NoteUnreadable)
                }
                Err(why) => FileState::failed(why),
            },
            Err(why) => FileState::failed(why),
        };
        LocalFile {
            path: path.to_string(),
            state,
        }
    }

    /// Bring the file of `path` to the note, when nothing is lost by it.
    async fn bring(
        &self,
        svc: &NoteService,
        reads: &mut Reads,
        path: &str,
        new: Text<'_>,
        previous: Option<&str>,
    ) -> FileState {
        let (root, name) = (self.root.clone(), path.to_string());
        let found = match tokio::task::spawn_blocking(move || look(&root, &name)).await {
            Ok(found) => found,
            Err(e) => {
                tracing::error!(error = %e, "reading the file of a note did not finish");
                Found::Unreadable
            }
        };
        match judge_without_history(&found, new, previous) {
            Quick::Write(text) => self.write(path, &found, text).await,
            Quick::Same { version } => FileState::Unchanged { version },
            Quick::Keep(why) => FileState::kept(why),
            Quick::Fail(why) => FileState::failed(why),
            Quick::Undetermined(file) => {
                let note = match reads.run(svc.get(path)).await {
                    Ok(Ok(note)) => Ok(Some(note)),
                    Ok(Err(CoreError::NotFound(_))) => Ok(None),
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e.chain(), "the note could not be read");
                        Err(FailedReason::NoteUnreadable)
                    }
                    Err(why) => Err(why),
                };
                let current = note.as_ref().map_err(|why| *why).map(|note| {
                    note.as_ref().map(|n| Text {
                        body: &n.body,
                        version: n.version,
                    })
                });
                let older = match current {
                    Ok(Some(current)) if needs_history(file, current) => {
                        Self::older(svc, reads, path, file.len()).await
                    }
                    _ => Ok(Vec::new()),
                };
                let older = older.as_ref().map(Vec::as_slice).map_err(|why| *why);
                match judge_with_history(file, current, older) {
                    Settled::Write(text) => self.write(path, &found, text).await,
                    Settled::Same { version } => FileState::Unchanged { version },
                    Settled::Keep(why) => FileState::kept(why),
                    Settled::Fail(why) => FileState::failed(why),
                }
            }
        }
    }

    /// The bodies of the history of `path` that are long enough to start with
    /// a file of `len` bytes. The metadata is read first, and no body when
    /// every revision is shorter.
    async fn older(
        svc: &NoteService,
        reads: &mut Reads,
        path: &str,
        len: usize,
    ) -> Result<Vec<String>, FailedReason> {
        let unreadable = |e: CoreError| {
            tracing::warn!(error = %e.chain(), "the history could not be read");
            FailedReason::NoteUnreadable
        };
        let long_enough = |size: usize| size >= len;
        let History::Meta(metas) = reads
            .run(svc.history(path, Some(HISTORY), false))
            .await?
            .map_err(unreadable)?
        else {
            return Err(FailedReason::NoteUnreadable);
        };
        let Some(last) = metas
            .iter()
            .rposition(|m| usize::try_from(m.size).is_ok_and(long_enough))
        else {
            return Ok(Vec::new());
        };
        let limit = u32::try_from(last + 1).map_or(HISTORY, |n| n.min(HISTORY));
        let History::Full(revisions) = reads
            .run(svc.history(path, Some(limit), true))
            .await?
            .map_err(unreadable)?
        else {
            return Err(FailedReason::NoteUnreadable);
        };
        Ok(revisions
            .into_iter()
            .map(|r| r.body)
            .filter(|b| long_enough(b.len()))
            .collect())
    }

    async fn write(&self, path: &str, judged: &Found, text: Text<'_>) -> FileState {
        let root = self.root.clone();
        let (name, judged) = (path.to_string(), judged.clone());
        let (body, version) = (text.body.to_string(), text.version);
        let done = tokio::task::spawn_blocking(move || {
            let text = Text {
                body: &body,
                version,
            };
            write_if_unchanged(&root, &name, &judged, text)
        })
        .await;
        done.unwrap_or_else(|e| {
            tracing::error!(error = %e, "writing the file of a note did not finish");
            FileState::failed(FailedReason::Unwritable)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::files::{scratch, Marked};

    const NEW: Text<'static> = Text {
        body: "one\ntwo\n",
        version: 7,
    };

    fn bytes(s: &str) -> Found {
        Found::Bytes(s.as_bytes().to_vec())
    }

    #[test]
    fn a_missing_file_is_written() {
        assert_eq!(
            judge_without_history(&Found::Missing, NEW, None),
            Quick::Write(NEW)
        );
    }

    #[test]
    fn a_file_with_the_new_body_is_the_same() {
        assert_eq!(
            judge_without_history(&bytes(NEW.body), NEW, None),
            Quick::Same { version: 7 }
        );
    }

    #[test]
    fn a_start_of_the_new_body_is_written_over() {
        for file in ["", "one\n", "one\ntw"] {
            assert_eq!(
                judge_without_history(&bytes(file), NEW, None),
                Quick::Write(NEW),
                "{file:?}"
            );
        }
    }

    #[test]
    fn the_body_before_and_its_start_are_written_over() {
        for file in ["old\nolder\n", "old\n"] {
            assert_eq!(
                judge_without_history(&bytes(file), NEW, Some("old\nolder\n")),
                Quick::Write(NEW),
                "{file:?}"
            );
        }
    }

    #[test]
    fn a_conflict_file_is_kept() {
        let conflict = Marked {
            ours: "a\n".into(),
            base: None,
            theirs: (2, "b\n".into()),
        }
        .render();
        assert_eq!(
            judge_without_history(&bytes(&conflict), NEW, None),
            Quick::Keep(KeptReason::UnresolvedConflict)
        );
    }

    #[test]
    fn a_file_that_is_not_utf8_is_kept() {
        assert_eq!(
            judge_without_history(&Found::Bytes(vec![0xff, 0xfe]), NEW, None),
            Quick::Keep(KeptReason::NotUtf8)
        );
    }

    #[test]
    fn what_is_not_a_regular_file_is_kept() {
        assert_eq!(
            judge_without_history(&Found::NotAFile, NEW, None),
            Quick::Keep(KeptReason::NotAFile)
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_fails() {
        assert_eq!(
            judge_without_history(&Found::Unreadable, NEW, None),
            Quick::Fail(FailedReason::Unreadable)
        );
    }

    #[test]
    fn anything_else_is_not_decided_without_the_history() {
        let found = bytes("by hand\n");
        assert_eq!(
            judge_without_history(&found, NEW, Some("old\n")),
            Quick::Undetermined(b"by hand\n")
        );
    }

    fn older(bodies: &[&str]) -> Vec<String> {
        bodies.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn with_history_the_current_body_is_the_same() {
        assert_eq!(
            judge_with_history(NEW.body.as_bytes(), Ok(Some(NEW)), Ok(&[])),
            Settled::Same { version: 7 }
        );
    }

    #[test]
    fn with_history_a_start_of_any_body_takes_the_current_one() {
        let history = older(&["zero\nmore\n"]);
        for file in ["one\n", "zero\nmore\n", "zero\n"] {
            assert_eq!(
                judge_with_history(file.as_bytes(), Ok(Some(NEW)), Ok(&history)),
                Settled::Write(NEW),
                "{file:?}"
            );
        }
    }

    #[test]
    fn with_history_other_text_was_written_by_hand() {
        let history = older(&["zero\n"]);
        assert_eq!(
            judge_with_history(b"by hand\n", Ok(Some(NEW)), Ok(&history)),
            Settled::Keep(KeptReason::ChangedByHand)
        );
    }

    #[test]
    fn with_history_a_deleted_note_keeps_the_file() {
        assert_eq!(
            judge_with_history(b"x", Ok(None), Ok(&[])),
            Settled::Keep(KeptReason::NoteDeleted)
        );
    }

    #[test]
    fn with_history_a_note_or_history_that_cannot_be_read_fails() {
        for why in [FailedReason::NoteUnreadable, FailedReason::TimedOut] {
            assert_eq!(
                judge_with_history(b"x", Err(why), Ok(&[])),
                Settled::Fail(why)
            );
            assert_eq!(
                judge_with_history(b"x", Ok(Some(NEW)), Err(why)),
                Settled::Fail(why)
            );
        }
    }

    #[test]
    fn a_file_that_changed_after_the_judgment_is_not_written() {
        let dir = scratch("write-meanwhile");
        let root = FileRoot::new(dir.clone());
        std::fs::write(dir.join("a.md"), "edited\n").unwrap();
        for judged in [bytes("old\n"), Found::Missing] {
            assert_eq!(
                write_if_unchanged(&root, "a.md", &judged, NEW),
                FileState::kept(KeptReason::ChangedMeanwhile)
            );
        }
        assert_eq!(
            std::fs::read_to_string(dir.join("a.md")).unwrap(),
            "edited\n"
        );
        assert_eq!(
            write_if_unchanged(&root, "a.md", &bytes("edited\n"), NEW),
            FileState::Written { version: 7 }
        );
    }

    #[test]
    fn a_failed_write_is_unwritable() {
        let dir = scratch("write-unwritable");
        let root = FileRoot::new(dir.clone());
        crate::files::FAIL_RENAME.with(|f| f.set(true));
        let state = write_if_unchanged(&root, "a.md", &Found::Missing, NEW);
        crate::files::FAIL_RENAME.with(|f| f.set(false));
        assert_eq!(state, FileState::failed(FailedReason::Unwritable));
    }

    #[test]
    fn the_answer_has_the_path_the_state_and_its_fields() {
        let written = LocalFile {
            path: "a/b.md".into(),
            state: FileState::Written { version: 7 },
        };
        assert_eq!(
            serde_json::to_value(written).unwrap(),
            serde_json::json!({ "path": "a/b.md", "state": "written", "version": 7 })
        );
        let kept = serde_json::to_value(FileState::kept(KeptReason::ChangedByHand)).unwrap();
        assert_eq!(kept["state"], "kept");
        assert_eq!(kept["reason"], "changed_by_hand");
        assert!(kept["message"].is_string());
    }

    #[test]
    fn the_start_is_decided_by_the_setting_the_mode_and_the_spaces() {
        let set = OsString::from("notes/*/drafts/* lists/*");
        let at = |mode, local, spaces| Entrance {
            mode,
            local,
            spaces,
        };
        let on = startup(Some(&set), at(Mode::Stdio, Ok(()), 1));
        assert!(matches!(on, Startup::On(_)), "{on:?}");
        assert!(matches!(
            startup(Some(&set), at(Mode::Serve, Ok(()), 1)),
            Startup::On(_)
        ));
        for mode in [Mode::Stdio, Mode::Serve] {
            assert_eq!(startup(None, at(mode, Ok(()), 2)), Startup::Off);
            assert_eq!(
                startup(Some(OsStr::new("  ")), at(mode, Ok(()), 1)),
                Startup::Off
            );
        }
        assert!(matches!(
            startup(Some(&set), at(Mode::Stdio, Err("no root"), 1)),
            Startup::Refused(_)
        ));
        assert_eq!(
            startup(Some(&set), at(Mode::Serve, Err("no root"), 2)),
            Startup::Ineffective("no root")
        );
        let two = startup(Some(&set), at(Mode::Serve, Ok(()), 2));
        assert!(
            matches!(&two, Startup::Refused(m) if m.contains("each space")),
            "{two:?}"
        );
        for bad in ["a/**", "/a", "a//b", "a/?", "../a"] {
            let setting = OsString::from(bad);
            assert!(
                matches!(
                    startup(Some(&setting), at(Mode::Serve, Err("no root"), 1)),
                    Startup::Refused(_)
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_pattern_matches_segment_by_segment() {
        let p = Patterns::parse("notes/*/drafts/* lists/*.md")
            .unwrap()
            .unwrap();
        assert!(p.matches("notes/x/drafts/a.md"));
        assert!(p.matches("lists/a.md"));
        for no in ["notes/x/a.md", "notes/x/drafts/d/a.md", "lists/a.txt"] {
            assert!(!p.matches(no), "{no}");
        }
    }

    #[tokio::test]
    async fn turns_on_a_path_leave_no_lock_behind() {
        let locks = Locks::default();
        {
            let _a = Turn::take(&locks, "a").await;
            let _b = Turn::take(&locks, "b").await;
            assert_eq!(locked(&locks).len(), 2);
        }
        assert!(locked(&locks).is_empty());
    }

    #[tokio::test]
    async fn a_wait_that_is_given_up_leaves_no_lock_behind() {
        let locks = Locks::default();
        let held = Turn::take(&locks, "a").await;
        let mut waiting = Box::pin(Turn::take(&locks, "a"));
        let short = Duration::from_millis(10);
        assert!(tokio::time::timeout(short, &mut waiting).await.is_err());
        // the turn ends while the other still waits: its entry has to stay
        drop(held);
        assert_eq!(locked(&locks).len(), 1);
        drop(waiting);
        assert!(locked(&locks).is_empty());
    }
}
