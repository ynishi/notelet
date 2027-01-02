//! [`LocalCache`]: a read cache in front of [`RemoteNoteRepo`](crate::remote::RemoteNoteRepo), for a
//! client that reads notes on the hot path. Every read of the remote costs one
//! round trip (about 1-2 s). The cache is a [`NoteRepo`] adapter like the
//! others: the model, the service and the tools do not change. It exists only
//! inside `notelet-mcp stdio` connected to a remote (`NOTELET_REMOTE_URL`), the
//! local client that talks to the hosted notelet over HTTP; `serve` never uses
//! it. It is opt-in (`NOTELET_LOCAL_CACHE=true`, see [`crate::config`]) because
//! it writes note bodies to disk.
//!
//! ```text
//! client (MCP over stdio)
//!   └ NoteService
//!       └ LocalCache
//!           read  (get / get_view / list / search / dump) -> the cache's own notes (mirror)
//!           write (put / append / delete) -> remote -> on success, update mirror
//!           history -> remote (not cached)
//!           poller  -> list(updated_at >= hw - 60s) every 30 s; full path relist every 10th poll
//!           snapshot <-> <cache dir>/notes.json  (written only by the lock holder)
//! ```
//!
//! # Reads
//!
//! The mirror is a map of notes owned by the cache (`store`), which places
//! and removes notes exactly as the remote has them. The in-memory adapter of
//! `notelet-core` cannot be used for that, because its `put` assigns the
//! version and the time itself and the port has no way to place a note as
//! given; so the map answers `list`, `search` and `dump` with the same
//! ordering, filters, paging and snippets as that adapter (a test runs both on
//! the same notes). Once the
//! mirror is **filled** (loaded from the snapshot at start, or after the first
//! complete pass over the remote) `get`, `get_view`, `list`, `search` and
//! `dump` are answered from it. While it is empty they pass through to the
//! remote. `history` and `history_meta` always pass through: a copy has no
//! revisions.
//!
//! # Writes
//!
//! A write goes to the remote. Only when the remote accepts it is the mirror
//! updated from the answer, so a client reads its own writes at once:
//!
//! * `put` places the note [`RemoteNoteRepo`](crate::remote::RemoteNoteRepo) returns: the sent body with the
//!   remote's version and `updated_at`, and an empty `updated_by` (the remote
//!   does not report it; the next poll that lists the note fills it in, so for
//!   up to one poll interval, 30 s, `get` shows the actor blank and a `list`
//!   filtered on `updated_by` misses the note). A `put` that changed nothing
//!   (`changed: false`) while the mirror is behind it does not place that
//!   synthesised note: the path is read from the remote instead.
//! * `append` places the note `RemoteNoteRepo` reads back after the append.
//! * `delete` removes the path from the mirror.
//!
//! A write never overwrites a mirror entry with a lower or equal version, so a
//! poll that raced ahead of the write's answer wins. An unreachable remote
//! fails the write with [`CoreError::Storage`], exactly as without the cache.
//! Writes are never queued: an unsynced local write would be state, not cache.
//! A `NotFound` from the remote on `get`, `put`, `append` or `delete` drops
//! the path from the mirror at once. A `VersionConflict` from `put` or
//! `delete` means the mirror was behind, so the path is read from the remote
//! and the mirror brought up to it (a client that read the old version and
//! writes again would otherwise conflict until the next poll). That refresh
//! places what it read only if the mirror still holds what it held before the
//! read, so a delete or write made here in the meantime is not undone.
//!
//! # Polling
//!
//! A background task ([`LocalCache::spawn`]) syncs every 30 s
//! ([`LocalCache::sync_once`]). It lists `updated_at >= hw - 60 s`,
//! where `hw` is the highest `updated_at` a listing of the remote has
//! returned; the local clock is never used, so clock skew between this machine
//! and the remote does not matter. The pages are walked to the end. A note is
//! taken only when its version is above the mirror's (versions never repeat
//! within a path, so applying one twice is harmless), and its body is fetched
//! with `get`, a few at a time.
//!
//! The 60 s overlap exists because `pg.rs` stamps `clock_timestamp()` at
//! statement time and the transaction commits later: a note can become visible
//! with an `updated_at` older than one a poll has already seen, so `hw` alone
//! would skip it. `hw` moves only when a whole pass succeeded, so a pass that
//! fails halfway is repeated from the same point.
//!
//! One extra rule rides on the listing: a note whose version equals the
//! mirror's but whose `updated_by` the mirror lacks (it came from a `put`) gets
//! the listing's `updated_by` and `updated_at`, with no fetch.
//!
//! # Deletes
//!
//! The delta listing cannot show an absent note. So at start and on every 10th
//! poll (about 5 min) the pass lists all paths instead of a window, takes
//! whatever is newer as above, and then drops the mirror entries the listing
//! lacks. An entry put into the mirror after that pass began (by a write of
//! this process, or by a fetch) is kept: the listing may predate it. A delete
//! this process made while a fetch of the same path was in flight is also
//! remembered for the rest of the pass, so the fetch cannot bring the note
//! back. A `NotFound` met by a read or write drops the path at once.
//!
//! # Connecting
//!
//! With the cache on, the process starts without waiting for the remote: the
//! background task ([`LocalCache::spawn`], which takes the function that
//! connects) fills the remote slot. While the slot is empty, reads from a
//! filled mirror succeed. A call that needs the remote (a pass-through read,
//! `history`, a write, a poll) does not fail at once: it connects itself,
//! sharing the attempt with the task and with other callers (one attempt at a
//! time; a caller that waited for a failed attempt gets its failure as
//! [`CoreError::Storage`]), and only that attempt, bounded by the connect
//! timeout, can make it fail. So a cold start without a snapshot answers its
//! first read once the connect is done, and "reads go to the remote until the
//! first fill" holds. With no connect function at all the error is "the remote
//! notelet is not connected".
//!
//! A failing call does not empty the slot: [`RemoteNoteRepo`](crate::remote::RemoteNoteRepo)
//! re-opens an expired session by itself, and one timeout or reset fails only
//! the call that met it, as it does without the cache. The slot is replaced
//! only when the client is shown to be dead (the [`Connected`] probe, which for
//! `RemoteNoteRepo` is a closed transport). The back-off is the task's own: when its connect
//! or poll fails it waits 30 s, doubling to 5 min ([`Timing`]), before the
//! next try, and a success resets it. It never delays a caller. Each state
//! change is logged at `warn` or `info`.
//!
//! # The space
//!
//! The remote's notes are the notes of **one space**, the one its token
//! reaches, and a copy of them is only a copy of that. So the cache keeps
//! three things apart that used to be one:
//!
//! - **The directory is keyed by the URL and the token's digest**
//!   ([`crate::config::cache_dir`]), not the URL alone. Another token (which
//!   is how a client moves to another space, see [`crate::auth`]: issue a new
//!   token, do not move one) is another directory and starts empty.
//! - **The snapshot records the space** (id and name, see [`disk`]), and the
//!   cache holds it as the space it mirrors. Before the first connection it is
//!   what `space_current` answers ([`LocalCache::space`]), so a client that
//!   starts from a snapshot knows where it is without waiting for the remote;
//!   with no snapshot the call waits for the connect, like a read of an empty
//!   mirror does.
//! - **The remote's answer is compared with it at every connect and at the
//!   start of every poll pass.** [`Connected`] carries the space the remote
//!   reported at connect and a probe that asks it again. The poll matters
//!   because the remote's table is edited by restarting it, and a restart
//!   does not end this client: rmcp re-opens the expired session by itself,
//!   with no new connect, so a token listed for another space would otherwise
//!   go unnoticed while every call reaches the new space. The same id keeps
//!   the mirror (the name is updated: a rename does not change the notes).
//!   Another id means the operator re-listed this very token for another
//!   space: the mirror and the snapshot file are dropped, the cache is empty
//!   again ("not filled": reads pass through to the remote) and fills from the
//!   new space by a full pass. The drop bumps an epoch, and every placement
//!   into the mirror (a poll's, a write's answer, a refresh) is refused when
//!   the epoch it started in is gone: a pass or a call that was in flight
//!   across the drop cannot put the old space's notes back (a pass fails and
//!   the next one starts over; a write still returns the remote's answer to
//!   its caller, it is only not placed).
//!
//!   **The window that remains**: from the remote's restart to the first
//!   *successful* probe after it, a read answered from the mirror and
//!   `space_current` still show the old space. The probe runs when the task's
//!   sleep ends: one poll interval ([`Timing::poll`], 30 s by default) after a
//!   successful pass, but after the remote was unreachable (a restart makes
//!   polls fail) the task is backing off ([`Timing::backoff_min`], doubling up
//!   to [`Timing::backoff_max`], 5 min by default), and the check waits for
//!   the current sleep to end even though the remote is already back. The
//!   back-off is not shortened for this. Before the first connection after a
//!   start, the snapshot answers. Writes and pass-through reads are never in
//!   that window (the remote decides the space of each call by the token), but
//!   **the answer of a write made in that window is placed in the mirror, next
//!   to the old space's notes, until the check drops them**. This window is
//!   why the rule is *a token is not moved between spaces, issue a new one*.
//!
//!   **A limit no epoch covers**: if the remote switches the token's space
//!   without ever failing a call (a rolling or zero-downtime restart in which
//!   an old and a new instance both answer), the probe can say "same space"
//!   from the old instance while a later listing of the same pass is answered
//!   by the new one, or the reverse. Then a pass can place the new space's
//!   notes in a mirror that is still held, and written to the snapshot, under
//!   the old space's id. Nothing detects it inside that pass. The next pass
//!   asks again, sees the other id, and drops and refills, so it corrects
//!   itself once the remote answers consistently; but a process that dies
//!   before that leaves that snapshot (one space's id over another's notes) on
//!   disk, and the next start serves it until its first connect. There is no
//!   mechanism for this; it is one more reason not to move a token.
//!
//! A snapshot **written by 0.8 has no space** and is not used: 0.8 kept it in a
//! directory keyed by the URL alone, which 0.9 never opens, and one that is
//! found in the new directory anyway (copied by hand, say) cannot say whose
//! notes it holds. It is ignored (logged at `info`), the cache starts empty, and
//! the next persist overwrites the file. The old directory is left where it is;
//! delete it by hand when 0.9 is running (it holds note bodies).
//!
//! # Disk
//!
//! See [`disk`]. The directory is `$XDG_CACHE_HOME/notelet/<key>/` (else
//! `$HOME/.cache`, on macOS `~/Library/Caches`), `<key>` being the first 16 hex
//! digits of the sha256 of the remote URL and the token's digest, so neither
//! the host name nor the token appears in a path; [`crate::config::cache_dir`]
//! resolves it. Only the process holding
//! the exclusive lock on `<dir>/lock` writes `notes.json` (the `hw` and the
//! notes), at most every 30 s (the task persists once per poll) and only after
//! a change, and only once the mirror is filled, so a half-filled mirror never
//! becomes a snapshot that the next start would trust. Every process reads the
//! snapshot once at start; a process that does not hold the lock then keeps its
//! mirror in memory, current through its own poll. Writes of the snapshot do
//! not overlap (see [`LocalCache::persist`]). [`LocalCache::close`]
//! writes a pending change, but the binary reaches it only when `stdio` ends
//! at stdin EOF: a signal ends the process without it. Then up to one persist
//! interval (30 s) of changes is not on disk; nothing is lost, since writes are already on the remote and the next
//! start's relist repairs the snapshot.
//!
//! # Known limitations
//!
//! * While connected, another client's write shows up after at most one poll
//!   (30 s) plus a round trip. While the remote is unreachable, reads show the
//!   last synced state, and the cache logs that it is disconnected.
//! * A delete by another client shows up after at most about 5 min, or at once
//!   when a read or write meets `NotFound`.
//! * Tool answers do not say how old the data is, so tool shapes stay
//!   unchanged.
//! * After a `put`, `updated_by` is blank in the cache until the next poll
//!   lists the note (up to 30 s): `get` shows it empty and a `list` filtered
//!   on `updated_by` does not match the note yet. `append` is not affected (it
//!   reads the note back).
//!
//! # Shared state
//!
//! Request handlers and the one poll task share the mirror, the remote slot
//! and a little bookkeeping (`hw`, the pass sets), each behind its own lock
//! that is never held across a remote call. `apply` serialises the
//! check-then-place of a mirror update, `sync` serialises passes; the
//! file system is touched only on `spawn_blocking`, and timers live only in the
//! spawned task, so the rest can be driven step by step from a test.

mod disk;
mod store;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use notelet_core::domain::{DumpEntry, Field, Filter, FilterValue, Op};
use notelet_core::{
    CoreError, Excerpt, Listing, Note, NoteMeta, NotePath, NoteRepo, NoteView, Page, PageOut,
    PrefixProbe, PutResult, Revision, RevisionMeta, SearchHit, Space, SpaceId, SpaceName,
};
use tokio::task::{JoinHandle, JoinSet};

pub use disk::DiskCache;
use disk::{Snapshot, SnapshotSpace};
// also how `crate::watch` keeps its record private
pub(crate) use disk::{create_private_dir, private_file};
use store::Store;

/// Seconds a delta listing reaches back from `hw`. See the module doc,
/// "Polling".
const OVERLAP_SECS: i64 = 60;

/// Every this many polls the pass lists all paths. See "Deletes".
const POLLS_PER_RELIST: u64 = 10;

/// Bodies fetched at the same time within a pass.
const FETCH_PARALLEL: usize = 8;

/// How often the task polls, and how it backs off when the remote is
/// unreachable. The default is the documented one; tests shorten it.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Pause between two successful polls (30 s).
    pub poll: Duration,
    /// First pause after a failed connect or a failed poll (30 s); it doubles
    /// with each failure in a row.
    pub backoff_min: Duration,
    /// Ceiling of the doubling back-off (5 min).
    pub backoff_max: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(30),
            backoff_min: Duration::from_secs(30),
            backoff_max: Duration::from_secs(300),
        }
    }
}

impl Timing {
    /// The pause after `current`: doubled, up to the ceiling.
    fn next_backoff(&self, current: Duration) -> Duration {
        (current * 2).min(self.backoff_max)
    }
}

/// The cause of a [`CoreError::Storage`] raised while no remote is connected.
#[derive(Debug)]
struct NotConnected;

impl std::fmt::Display for NotConnected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the remote notelet is not connected")
    }
}

impl std::error::Error for NotConnected {}

/// The cause of a [`CoreError::Storage`] raised by a pass during which the
/// remote was found in another space: nothing it read is kept.
#[derive(Debug)]
struct SpaceChanged;

impl std::fmt::Display for SpaceChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the remote notelet is in another space than when the pass began; starting over",
        )
    }
}

impl std::error::Error for SpaceChanged {}

/// The cause of a [`CoreError::Storage`] returned to a caller that waited
/// for a connect attempt that failed (the attempt's own caller got the
/// original error).
#[derive(Debug)]
struct ConnectFailed(String);

impl std::fmt::Display for ConnectFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "connecting to the remote notelet failed: {}", self.0)
    }
}

impl std::error::Error for ConnectFailed {}

fn not_connected() -> CoreError {
    CoreError::Storage(Box::new(NotConnected))
}

fn storage(e: impl std::error::Error + Send + Sync + 'static) -> CoreError {
    CoreError::Storage(Box::new(e))
}

/// Lock a std mutex; a poisoned one is still consistent here (the guarded
/// values are only ever replaced whole), so its content is used.
fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The space a snapshot records, if it is a usable one: the name goes
/// through the core's one parser again, because the file is not trusted
/// more than a path is.
fn snapshot_space(recorded: &SnapshotSpace) -> Option<Space> {
    Some(Space {
        id: SpaceId::new(recorded.id),
        name: SpaceName::parse(&recorded.name).ok()?,
    })
}

/// See [`Core::attempts`].
#[derive(Default)]
struct Attempts {
    finished: u64,
    /// The text of the last attempt's error; `None` when it succeeded.
    failure: Option<String>,
}

/// Tells whether a connected remote can no longer be used at all.
type ClosedProbe = Arc<dyn Fn() -> bool + Send + Sync>;

/// What a connect function returns: the remote, the space it reported for
/// this connection (the cache compares it with the space it mirrors, see the
/// module doc), and optionally a way to see that its client is dead (for
/// [`RemoteNoteRepo`](crate::remote::RemoteNoteRepo), its transport is
/// closed). A client that is merely failing calls is not dead: it is kept,
/// since it re-opens an expired session by itself.
pub struct Connected {
    repo: Arc<dyn NoteRepo>,
    space: Space,
    closed: Option<ClosedProbe>,
    asks_space: Option<SpaceProbe>,
}

/// Asks the connected remote which space it is in now.
type SpaceProbe =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Space, CoreError>> + Send>> + Send + Sync>;

impl Connected {
    /// A remote in `space`, with no liveness probe (it is kept until
    /// replaced) and no way to ask its space again (so a space that changes
    /// under the connection is not noticed until the next connect).
    pub fn new(repo: Arc<dyn NoteRepo>, space: Space) -> Self {
        Self {
            repo,
            space,
            closed: None,
            asks_space: None,
        }
    }

    /// How to ask the remote which space it is in now. The cache calls it at
    /// the start of every poll pass, before it applies anything the remote
    /// lists.
    pub fn probing_space<F, Fut>(mut self, ask: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Space, CoreError>> + Send + 'static,
    {
        self.asks_space = Some(Arc::new(move || Box::pin(ask())));
        self
    }

    /// Replace the remote by a new connection once `closed()` is `true`.
    pub fn closed_when(mut self, closed: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.closed = Some(Arc::new(closed));
        self
    }
}

/// The function that opens the remote, as the cache holds it.
type Connector = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Connected, CoreError>> + Send>> + Send + Sync,
>;

/// Puts the "changed since the last snapshot" mark back when dropped armed.
struct Pending<'a> {
    dirty: &'a AtomicBool,
    armed: bool,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.dirty.store(true, Ordering::Release);
        }
    }
}

/// Who is placing a note: a write of this process, a poll, or a refresh of
/// one path.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    /// The answer of a write of this process. `epoch` is [`Core::epoch`] as it
    /// was when the call to the remote was made: if the mirror was dropped
    /// since (the remote is in another space), the answer is not placed.
    Write {
        epoch: u64,
    },
    Poll,
    /// A refresh that read the path while the mirror held version `held`
    /// (`None`: nothing), in `epoch` (as for [`Source::Write`]). It places only
    /// if the mirror still holds exactly that, so a change made here in the
    /// meantime (a delete, a write) wins.
    Refresh {
        held: Option<i64>,
        epoch: u64,
    },
}

/// Bookkeeping of the pass in progress.
#[derive(Default)]
struct Pass {
    /// The epoch the pass began in ([`Core::epoch`]). Once it is not the
    /// current one, the mirror was dropped under the pass and nothing the pass
    /// read belongs in it.
    epoch: u64,
    /// Paths placed in the mirror since the pass began.
    touched: HashSet<String>,
    /// Paths this process deleted since the pass began, with the version
    /// deleted: a fetch of that version or older must not bring them back.
    forgotten: HashMap<String, i64>,
}

#[derive(Default)]
struct State {
    /// Highest `updated_at` a listing has returned.
    hw: Option<Timestamp>,
    /// Successful passes so far.
    polls: u64,
    pass: Option<Pass>,
}

struct Core {
    /// The notes, as the remote has them. Never held across an await.
    mirror: Mutex<Store>,
    remote: Mutex<Option<Connected>>,
    /// Opens the remote when the slot is empty; set by [`LocalCache::spawn`].
    connector: Mutex<Option<Connector>>,
    /// Single-flight: held across a connect attempt.
    connecting: tokio::sync::Mutex<()>,
    /// The last connect attempt: how many have finished, and whether the last
    /// one failed (with its text), so that callers that waited for it share
    /// its outcome. Written under `connecting`.
    attempts: Mutex<Attempts>,
    /// Held across a snapshot write, by the blocking thread that does it.
    persist_lock: Arc<tokio::sync::Mutex<()>>,
    /// Reads are answered from the mirror.
    filled: AtomicBool,
    /// The mirror changed since the snapshot was written.
    dirty: AtomicBool,
    state: Mutex<State>,
    /// Held across a check-then-place on the mirror.
    apply: tokio::sync::Mutex<()>,
    /// Held across a pass.
    sync: tokio::sync::Mutex<()>,
    disk: Option<Arc<DiskCache>>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// The space the mirror is of: from the snapshot at start, then from the
    /// remote at every connect and every poll. `None` until one of them says.
    space: Mutex<Option<Space>>,
    /// Counts the times the mirror was dropped because the remote was found in
    /// another space. A pass remembers the one it began in.
    epoch: AtomicU64,
}

/// A [`NoteRepo`] that answers reads from a local mirror of a remote notelet
/// and forwards writes to it. See the module doc. Cloning shares the cache.
#[derive(Clone)]
pub struct LocalCache {
    core: Arc<Core>,
}

impl LocalCache {
    /// A cache with no remote yet. With `disk`, the snapshot there (if any)
    /// is loaded into the mirror, which then counts as filled; an unreadable
    /// snapshot is logged and ignored.
    pub async fn new(disk: Option<DiskCache>) -> Self {
        let disk = disk.map(Arc::new);
        let core = Core {
            mirror: Mutex::new(Store::default()),
            remote: Mutex::new(None),
            connector: Mutex::new(None),
            connecting: tokio::sync::Mutex::new(()),
            attempts: Mutex::new(Attempts::default()),
            persist_lock: Arc::new(tokio::sync::Mutex::new(())),
            filled: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            state: Mutex::new(State::default()),
            apply: tokio::sync::Mutex::new(()),
            sync: tokio::sync::Mutex::new(()),
            disk,
            task: Mutex::new(None),
            space: Mutex::new(None),
            epoch: AtomicU64::new(0),
        };
        let this = Self {
            core: Arc::new(core),
        };
        this.load_snapshot().await;
        this
    }

    /// The space this cache mirrors. Known from the snapshot at once; else it
    /// is learned when the remote is connected, so this waits for that (one
    /// attempt, bounded by the connect timeout) and fails with the connect's
    /// error if it fails. Once known it never waits again; a later connect that
    /// reports another space changes the answer (and empties the mirror, see
    /// the module doc).
    pub async fn space(&self) -> Result<Space, CoreError> {
        if let Some(space) = locked(&self.core.space).clone() {
            return Ok(space);
        }
        self.remote().await?;
        locked(&self.core.space).clone().ok_or_else(not_connected)
    }

    /// Take the space a connected remote reported. The same id keeps the
    /// mirror; another id drops it (and the snapshot file), since those notes
    /// are of a space this token no longer reaches. Done before the remote
    /// is put in the slot, so nothing is read from it under the old mirror.
    async fn adopt_space(&self, seen: &Space) {
        let _g = self.core.apply.lock().await;
        if !self.adopt_locked(seen) {
            return;
        }
        // the snapshot file is of the old space too
        if let Some(disk) = self.core.disk.clone() {
            if disk.is_writer() {
                match tokio::task::spawn_blocking(move || disk.remove()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "local cache: removing the old snapshot failed")
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "local cache: removing the old snapshot failed")
                    }
                }
            }
        }
    }

    /// [`Self::adopt_space`] without the lock on updates and without touching
    /// the disk; whether the mirror was dropped.
    fn adopt_locked(&self, seen: &Space) -> bool {
        let mut known = locked(&self.core.space);
        match known.as_ref() {
            Some(held) if held.id == seen.id => {
                if held.name != seen.name {
                    // a rename: the same notes, a new name for the snapshot
                    *known = Some(seen.clone());
                    self.core.dirty.store(true, Ordering::Release);
                }
                false
            }
            Some(held) => {
                tracing::warn!(
                    held = %held.id,
                    reported = %seen.id,
                    "local cache: the remote is in another space than the snapshot; dropping the snapshot"
                );
                *known = Some(seen.clone());
                self.core.epoch.fetch_add(1, Ordering::AcqRel);
                *locked(&self.core.mirror) = Store::default();
                {
                    // polling starts over; a pass in flight keeps its own books
                    let mut state = locked(&self.core.state);
                    state.hw = None;
                    state.polls = 0;
                }
                self.core.filled.store(false, Ordering::Release);
                self.core.dirty.store(false, Ordering::Release);
                true
            }
            None => {
                *known = Some(seen.clone());
                self.core.dirty.store(true, Ordering::Release);
                false
            }
        }
    }

    async fn load_snapshot(&self) {
        let Some(disk) = self.core.disk.clone() else {
            return;
        };
        let writer = disk.is_writer();
        let read = tokio::task::spawn_blocking(move || disk.read()).await;
        match read {
            Ok(Ok(Some(snapshot))) => {
                // whose notes are these? A snapshot that does not say (0.8 wrote
                // none) or says something that is not a space is not trusted
                let Some(space) = snapshot.space.as_ref().and_then(snapshot_space) else {
                    tracing::info!(
                        writer,
                        "local cache: ignoring a snapshot that records no space (written before spaces existed)"
                    );
                    return;
                };
                let mut n = 0usize;
                for note in snapshot.notes {
                    // the file is ours, but a path is checked before it is trusted
                    if NotePath::parse(note.path.as_str()).is_ok() {
                        locked(&self.core.mirror).insert(note);
                        n += 1;
                    }
                }
                locked(&self.core.state).hw = snapshot.hw;
                *locked(&self.core.space) = Some(space);
                self.core.filled.store(true, Ordering::Release);
                tracing::info!(notes = n, writer, "local cache: loaded the snapshot");
            }
            Ok(Ok(None)) => tracing::info!(writer, "local cache: no snapshot yet"),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "local cache: ignoring an unreadable snapshot")
            }
            Err(e) => tracing::warn!(error = %e, "local cache: reading the snapshot failed"),
        }
    }

    /// Put a connected remote in the slot (the task and the on-demand connect
    /// do it with [`Connected`]).
    /// The remote is said to be in space 1, `alpha`, as the connect function
    /// of the binary would report it.
    #[cfg(test)]
    fn set_remote(&self, remote: Arc<dyn NoteRepo>) {
        self.set_remote_in(remote, tests::space(1, "alpha"));
    }

    /// [`Self::set_remote`] for a remote in `space`.
    #[cfg(test)]
    fn set_remote_in(&self, remote: Arc<dyn NoteRepo>, space: Space) {
        self.adopt_locked(&space);
        *locked(&self.core.remote) = Some(Connected::new(remote, space));
    }

    /// Empty the slot.
    #[cfg(test)]
    fn clear_remote(&self) {
        *locked(&self.core.remote) = None;
    }

    /// Whether a live remote is in the slot.
    #[cfg(test)]
    fn is_connected(&self) -> bool {
        self.slot().is_some()
    }

    /// Whether reads are answered from the mirror.
    #[cfg(test)]
    fn is_filled(&self) -> bool {
        self.core.filled.load(Ordering::Acquire)
    }

    /// The remote in the slot, unless its client is dead.
    fn slot(&self) -> Option<Arc<dyn NoteRepo>> {
        let slot = locked(&self.core.remote);
        let held = slot.as_ref()?;
        match &held.closed {
            Some(closed) if closed() => None,
            _ => Some(held.repo.clone()),
        }
    }

    /// The remote to call. A failing call never empties the slot; only a
    /// client that is dead does. With no usable remote and a connect function,
    /// connects now ([`Self::connect_now`]) instead of failing: a caller
    /// never waits for the back-off of the background task, only for its own
    /// attempt, which the connect timeout bounds.
    async fn remote(&self) -> Result<Arc<dyn NoteRepo>, CoreError> {
        match self.slot() {
            Some(repo) => Ok(repo),
            None => self.connect_now().await,
        }
    }

    /// Open the remote, one attempt at a time. A caller that waited for an
    /// attempt that failed gets that failure (as [`CoreError::Storage`])
    /// rather than starting another; one that waited for a success uses it.
    async fn connect_now(&self) -> Result<Arc<dyn NoteRepo>, CoreError> {
        let connector = locked(&self.core.connector)
            .clone()
            .ok_or_else(not_connected)?;
        let seen = locked(&self.core.attempts).finished;
        let _attempt = self.core.connecting.lock().await;
        if let Some(repo) = self.slot() {
            return Ok(repo);
        }
        {
            // an attempt finished while this caller waited: if it failed,
            // share its failure; if it succeeded but the client is gone
            // again, this caller makes a fresh attempt
            let last = locked(&self.core.attempts);
            if last.finished != seen {
                if let Some(failure) = &last.failure {
                    return Err(storage(ConnectFailed(failure.clone())));
                }
            }
        }
        let result = connector().await;
        if let Ok(connected) = &result {
            // before the remote is usable: the mirror must be of its space
            self.adopt_space(&connected.space).await;
        }
        let mut last = locked(&self.core.attempts);
        last.finished += 1;
        match result {
            Ok(connected) => {
                last.failure = None;
                let repo = connected.repo.clone();
                *locked(&self.core.remote) = Some(connected);
                tracing::info!("local cache: connected to the remote");
                Ok(repo)
            }
            Err(e) => {
                last.failure = Some(e.chain().to_string());
                Err(e)
            }
        }
    }

    fn serves_from_mirror(&self) -> bool {
        self.core.filled.load(Ordering::Acquire)
    }

    // ---- mirror updates -------------------------------------------------

    /// Place `note` unless the mirror already holds this version or a newer
    /// one (or, for a poll, this process deleted it during the pass).
    async fn place(&self, note: Note, source: Source) -> bool {
        let _g = self.core.apply.lock().await;
        let path = note.path.as_str().to_string();
        let held = self.held(&note.path);
        // Whatever is placed was read after the last drop of the mirror (the
        // epoch counts the drops); the drop and this check are both under
        // `apply`, so no answer from before a drop is placed after it.
        let current = self.core.epoch.load(Ordering::Acquire);
        match source {
            Source::Write { epoch } if epoch != current => return false,
            Source::Refresh {
                held: expected,
                epoch,
            } => {
                if epoch != current || held.as_ref().map(|n| n.version) != expected {
                    return false;
                }
            }
            Source::Poll => {
                let st = locked(&self.core.state);
                if st.pass.as_ref().map(|p| p.epoch) != Some(current) {
                    return false;
                }
            }
            Source::Write { .. } => {}
        }
        let is_write = matches!(source, Source::Write { .. });
        if !is_write {
            let st = locked(&self.core.state);
            let deleted = st.pass.as_ref().and_then(|p| p.forgotten.get(&path));
            if deleted.is_some_and(|v| *v >= note.version) {
                return false;
            }
        }
        if held.is_some_and(|cur| cur.version >= note.version) {
            return false;
        }
        locked(&self.core.mirror).insert(note);
        let mut st = locked(&self.core.state);
        if let Some(pass) = st.pass.as_mut() {
            pass.touched.insert(path.clone());
            if is_write {
                pass.forgotten.remove(&path);
            }
        }
        self.core.dirty.store(true, Ordering::Release);
        true
    }

    /// Drop `path`. `deleted` is the version a delete removed, remembered for
    /// the rest of the pass; `None` (a `NotFound`) remembers the version the
    /// mirror held.
    async fn forget(&self, path: &NotePath, deleted: Option<i64>) {
        let _g = self.core.apply.lock().await;
        self.forget_locked(path, deleted).await;
    }

    /// [`Self::forget`] with `apply` already held.
    async fn forget_locked(&self, path: &NotePath, deleted: Option<i64>) {
        let cur = self.held(path);
        let version = deleted.or(cur.as_ref().map(|n| n.version));
        if cur.is_some() {
            locked(&self.core.mirror).remove(path);
            self.core.dirty.store(true, Ordering::Release);
        }
        let mut st = locked(&self.core.state);
        if let Some(pass) = st.pass.as_mut() {
            pass.touched.remove(path.as_str());
            if let Some(v) = version {
                let slot = pass.forgotten.entry(path.as_str().to_string()).or_insert(v);
                *slot = (*slot).max(v);
            }
        }
    }

    /// What a poll does with a listed note: `true` when its body has to be
    /// fetched; otherwise it may only fill in a missing `updated_by`.
    async fn consider(&self, meta: &NoteMeta) -> bool {
        let _g = self.core.apply.lock().await;
        let cur = self.held(&meta.path);
        let Some(cur) = cur else {
            return true;
        };
        if cur.version < meta.version {
            return true;
        }
        if cur.version == meta.version && cur.updated_by.is_empty() && !meta.updated_by.is_empty() {
            let patched = Note {
                updated_at: meta.updated_at,
                updated_by: meta.updated_by.clone(),
                ..cur
            };
            locked(&self.core.mirror).insert(patched);
            if let Some(pass) = locked(&self.core.state).pass.as_mut() {
                pass.touched.insert(meta.path.as_str().to_string());
            }
            self.core.dirty.store(true, Ordering::Release);
        }
        false
    }

    // ---- sync -----------------------------------------------------------

    /// One poll: the delta listing, or the full one when it is every 10th
    /// (and the first). Fails with [`CoreError::Storage`] when no remote is
    /// connected or the remote cannot be reached; the mirror keeps what it
    /// has.
    pub async fn sync_once(&self) -> Result<(), CoreError> {
        let _s = self.core.sync.lock().await;
        // before deciding what kind of pass it is: a mirror dropped here makes
        // it a full one (the poll count starts over)
        self.remote().await?;
        self.check_space().await?;
        let full = locked(&self.core.state)
            .polls
            .is_multiple_of(POLLS_PER_RELIST);
        self.pass(full).await
    }

    /// A full pass now, whatever the poll count.
    #[cfg(test)]
    async fn relist(&self) -> Result<(), CoreError> {
        let _s = self.core.sync.lock().await;
        self.remote().await?;
        self.check_space().await?;
        self.pass(true).await
    }

    /// Ask the connected remote which space it is in now and adopt the
    /// answer ([`Self::adopt_space`]): a token moved to another space on the
    /// remote empties the mirror here, before a pass applies anything it
    /// lists. A remote that cannot be asked (no probe) is not checked; one
    /// that fails to answer fails the pass, which is retried with the back-off.
    async fn check_space(&self) -> Result<(), CoreError> {
        let ask = locked(&self.core.remote)
            .as_ref()
            .and_then(|c| c.asks_space.clone());
        if let Some(ask) = ask {
            let seen = ask().await?;
            self.adopt_space(&seen).await;
        }
        Ok(())
    }

    async fn pass(&self, full: bool) -> Result<(), CoreError> {
        let remote = self.remote().await?;
        let (hw, epoch) = {
            let mut st = locked(&self.core.state);
            let epoch = self.core.epoch.load(Ordering::Acquire);
            st.pass = Some(Pass {
                epoch,
                ..Pass::default()
            });
            (st.hw, epoch)
        };
        let scanned = self.scan(&remote, full, hw).await;
        let mut st = locked(&self.core.state);
        st.pass = None;
        let top = scanned?;
        if self.core.epoch.load(Ordering::Acquire) != epoch {
            // the mirror was dropped under this pass (the remote is in another
            // space): what it read is not progress for the new one
            return Err(storage(SpaceChanged));
        }
        if top != st.hw {
            st.hw = top;
            self.core.dirty.store(true, Ordering::Release);
        }
        st.polls += 1;
        if full {
            self.core.filled.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// List (all, or the window after `hw`), fetch what is newer, and for a
    /// full pass drop what is gone. Returns the new high-water mark.
    async fn scan(
        &self,
        remote: &Arc<dyn NoteRepo>,
        full: bool,
        hw: Option<Timestamp>,
    ) -> Result<Option<Timestamp>, CoreError> {
        let filters = match (full, hw) {
            (false, Some(hw)) => vec![Filter {
                field: Field::UpdatedAt,
                op: Op::Gte,
                // it can only fail below the first `Timestamp`: stop there
                value: FilterValue::Time(
                    hw.checked_sub(SignedDuration::from_secs(OVERLAP_SECS))
                        .unwrap_or(Timestamp::MIN),
                ),
            }],
            _ => Vec::new(),
        };
        let mut top = hw;
        let mut seen = HashSet::new();
        let mut cursor = None;
        loop {
            let page = Page::new(Some(Page::MAX_LIMIT), cursor)?;
            // The sync wants no hint: no probe.
            let (out, _) = remote.list("", &filters, &page, None).await?.into_parts();
            let mut wanted = Vec::new();
            for meta in &out.items {
                top = top.max(Some(meta.updated_at));
                if full {
                    seen.insert(meta.path.as_str().to_string());
                }
                if self.consider(meta).await {
                    wanted.push(meta.path.clone());
                }
            }
            self.fetch(remote, wanted).await?;
            match out.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        if full {
            self.prune(&seen).await;
        }
        Ok(top)
    }

    /// Fetch the bodies of `paths`, [`FETCH_PARALLEL`] at a time, and place
    /// them. A note that is gone by now is dropped.
    async fn fetch(
        &self,
        remote: &Arc<dyn NoteRepo>,
        paths: Vec<NotePath>,
    ) -> Result<(), CoreError> {
        for chunk in paths.chunks(FETCH_PARALLEL) {
            let mut set = JoinSet::new();
            for path in chunk {
                let remote = remote.clone();
                let path = path.clone();
                set.spawn(async move {
                    let got = remote.get(&path).await;
                    (path, got)
                });
            }
            while let Some(joined) = set.join_next().await {
                let (path, got) = joined.map_err(storage)?;
                match got? {
                    Some(note) => {
                        self.place(note, Source::Poll).await;
                    }
                    None => self.forget(&path, None).await,
                }
            }
        }
        Ok(())
    }

    /// Drop the mirror entries a full listing lacks, except those placed
    /// after the pass began.
    async fn prune(&self, seen: &HashSet<String>) {
        let _g = self.core.apply.lock().await;
        let touched = locked(&self.core.state)
            .pass
            .as_ref()
            .map(|p| p.touched.clone())
            .unwrap_or_default();
        let mut mirror = locked(&self.core.mirror);
        let gone: Vec<NotePath> = mirror
            .paths()
            .into_iter()
            .filter(|p| !seen.contains(p.as_str()) && !touched.contains(p.as_str()))
            .collect();
        for path in &gone {
            mirror.remove(path);
        }
        drop(mirror);
        if !gone.is_empty() {
            tracing::info!(
                dropped = gone.len(),
                "local cache: dropped notes deleted elsewhere"
            );
            self.core.dirty.store(true, Ordering::Release);
        }
    }

    // ---- disk -----------------------------------------------------------

    /// Write the snapshot if this process holds the lock, the mirror is
    /// filled and something changed since the last write. Returns whether a
    /// file was written. A failed write keeps the change pending. Writes do
    /// not overlap: the blocking thread that writes holds `persist_lock` until
    /// it is done, even if the caller was cancelled meanwhile, so a later
    /// call (the one of [`LocalCache::close`]) always lands last.
    pub async fn persist(&self) -> Result<bool, CoreError> {
        let Some(disk) = self.core.disk.clone() else {
            return Ok(false);
        };
        if !disk.is_writer() || !self.serves_from_mirror() {
            return Ok(false);
        }
        // a snapshot says whose notes it holds; with no space known there is
        // nothing to say, and it is not written
        let Some(space) = locked(&self.core.space).clone() else {
            return Ok(false);
        };
        let write = self.core.persist_lock.clone().lock_owned().await;
        if !self.core.dirty.swap(false, Ordering::AcqRel) {
            return Ok(false);
        }
        // until the write is handed to its thread, a failure or a cancel
        // puts the change back
        let mut pending = Pending {
            dirty: &self.core.dirty,
            armed: true,
        };
        let snapshot = self.snapshot(&space).await;
        pending.armed = false;
        let core = self.core.clone();
        tokio::task::spawn_blocking(move || {
            let _write = write;
            let written = disk.write(&snapshot);
            if written.is_err() {
                core.dirty.store(true, Ordering::Release);
            }
            written
        })
        .await
        .map_err(storage)?
        .map_err(storage)?;
        Ok(true)
    }

    /// The mirror, `hw` and the space it is of, as one value, taken while no
    /// update can interleave.
    async fn snapshot(&self, space: &Space) -> Snapshot {
        let _g = self.core.apply.lock().await;
        let hw = locked(&self.core.state).hw;
        let notes = locked(&self.core.mirror).all();
        Snapshot {
            hw,
            space: Some(SnapshotSpace {
                id: space.id.get(),
                name: space.name.to_string(),
            }),
            notes,
        }
    }

    // ---- the task -------------------------------------------------------

    /// Start the background task with the documented timing. `connect` opens
    /// the remote and must be bounded in time (`RemoteNoteRepo::connect` is,
    /// by its connect timeout). It is called by the task, and by any call that
    /// finds no usable remote, one attempt at a time. Replaces a task started
    /// before.
    pub fn spawn<C, F>(&self, connect: C)
    where
        C: Fn() -> F + Send + Sync + 'static,
        F: Future<Output = Result<Connected, CoreError>> + Send + 'static,
    {
        self.spawn_with(Timing::default(), connect);
    }

    /// [`LocalCache::spawn`] with explicit [`Timing`].
    pub fn spawn_with<C, F>(&self, timing: Timing, connect: C)
    where
        C: Fn() -> F + Send + Sync + 'static,
        F: Future<Output = Result<Connected, CoreError>> + Send + 'static,
    {
        let connector: Connector = Arc::new(move || Box::pin(connect()));
        *locked(&self.core.connector) = Some(connector);
        let this = self.clone();
        let handle = tokio::spawn(async move { this.run(timing).await });
        if let Some(old) = locked(&self.core.task).replace(handle) {
            old.abort();
        }
    }

    /// The task: connect (if no call has), poll, persist, wait. Its own
    /// failures are retried with the back-off; a caller never waits for it.
    async fn run(self, timing: Timing) {
        let mut backoff = timing.backoff_min;
        loop {
            let failure = match self.remote().await {
                Err(e) => Some(e),
                Ok(_) => self.sync_once().await.err(),
            };
            if let Some(e) = failure {
                tracing::warn!(
                    error = %e.chain(),
                    retry_in_secs = backoff.as_secs(),
                    "local cache: the remote is unreachable (disconnected); serving the last synced state"
                );
                tokio::time::sleep(backoff).await;
                backoff = timing.next_backoff(backoff);
                continue;
            }
            backoff = timing.backoff_min;
            if let Err(e) = self.persist().await {
                tracing::warn!(error = %e.chain(), "local cache: writing the snapshot failed");
            }
            tokio::time::sleep(timing.poll).await;
        }
    }

    /// Stop the task, wait for it, and write a pending change. The explicit
    /// end of the cache: dropping it does neither. A snapshot write the task
    /// had in flight finishes first (see [`LocalCache::persist`]), so
    /// the one written here is the last.
    pub async fn close(&self) {
        let task = locked(&self.core.task).take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        if let Err(e) = self.persist().await {
            tracing::warn!(error = %e.chain(), "local cache: writing the snapshot failed");
        }
    }
}

#[async_trait]
impl NoteRepo for LocalCache {
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
        if self.serves_from_mirror() {
            return Ok(self.held(path));
        }
        let got = self.remote().await?.get(path).await?;
        if got.is_none() {
            self.forget(path, None).await;
        }
        Ok(got)
    }

    async fn get_view(
        &self,
        path: &NotePath,
        excerpt: &Excerpt,
    ) -> Result<Option<NoteView>, CoreError> {
        if self.serves_from_mirror() {
            return self
                .held(path)
                .map(|n| NoteView::of(n, excerpt))
                .transpose();
        }
        let got = self.remote().await?.get_view(path, excerpt).await?;
        if got.is_none() {
            self.forget(path, None).await;
        }
        Ok(got)
    }

    async fn put(
        &self,
        path: &NotePath,
        body: &str,
        expected: Option<i64>,
        by: &str,
    ) -> Result<PutResult, CoreError> {
        let remote = self.remote().await?;
        let epoch = self.epoch();
        match remote.put(path, body, expected, by).await {
            Ok(done) => {
                let behind = !done.changed && self.mirror_version(path) < Some(done.note.version);
                if behind {
                    // nothing was written, and the answer's note has no
                    // `updated_by`: take the remote's own copy
                    self.refresh(path).await;
                } else {
                    self.place(done.note.clone(), Source::Write { epoch }).await;
                }
                Ok(done)
            }
            Err(e) => Err(self.after_failure(path, e).await),
        }
    }

    async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError> {
        let remote = self.remote().await?;
        let epoch = self.epoch();
        match remote.append(path, text, by).await {
            Ok(note) => {
                self.place(note.clone(), Source::Write { epoch }).await;
                Ok(note)
            }
            Err(e) => Err(self.after_failure(path, e).await),
        }
    }

    async fn delete(&self, path: &NotePath, expected: i64, by: &str) -> Result<Note, CoreError> {
        match self.remote().await?.delete(path, expected, by).await {
            Ok(note) => {
                self.forget(path, Some(note.version)).await;
                Ok(note)
            }
            Err(e) => Err(self.after_failure(path, e).await),
        }
    }

    async fn list(
        &self,
        prefix: &str,
        filters: &[Filter],
        page: &Page,
        probe: Option<&PrefixProbe>,
    ) -> Result<Listing, CoreError> {
        if self.serves_from_mirror() {
            return Ok(locked(&self.core.mirror).list(prefix, filters, page, probe));
        }
        self.remote()
            .await?
            .list(prefix, filters, page, probe)
            .await
    }

    async fn search(
        &self,
        text: &str,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<SearchHit>, CoreError> {
        if self.serves_from_mirror() {
            return Ok(locked(&self.core.mirror).search(text, prefix, page));
        }
        self.remote().await?.search(text, prefix, page).await
    }

    async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError> {
        self.remote().await?.history(path, limit).await
    }

    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError> {
        self.remote().await?.history_meta(path, limit).await
    }

    async fn dump(&self, prefix: &str, page: &Page) -> Result<PageOut<DumpEntry>, CoreError> {
        if self.serves_from_mirror() {
            return Ok(locked(&self.core.mirror).dump(prefix, page));
        }
        self.remote().await?.dump(prefix, page).await
    }
}

impl LocalCache {
    /// How many times the mirror was dropped because the remote was found in
    /// another space ([`Core::epoch`]). Read before a call to the remote that
    /// will place its answer, to be compared when it is placed.
    fn epoch(&self) -> u64 {
        self.core.epoch.load(Ordering::Acquire)
    }

    /// The version the mirror holds for `path`.
    fn mirror_version(&self, path: &NotePath) -> Option<i64> {
        self.held(path).map(|n| n.version)
    }

    /// The note the mirror holds at `path`.
    fn held(&self, path: &NotePath) -> Option<Note> {
        locked(&self.core.mirror).get(path)
    }

    /// Read `path` from the remote and bring the mirror to it (newer
    /// versions only; a note that is gone is dropped), but only if the mirror
    /// still holds what it held before the read: a delete or write made here
    /// while the read was in flight wins, and the next poll repairs the rest.
    /// Best effort: a failure leaves the mirror as it is.
    async fn refresh(&self, path: &NotePath) {
        let held = self.mirror_version(path);
        let Ok(remote) = self.remote().await else {
            return;
        };
        let epoch = self.epoch();
        match remote.get(path).await {
            Ok(Some(note)) => {
                self.place(note, Source::Refresh { held, epoch }).await;
            }
            Ok(None) => {
                let _g = self.core.apply.lock().await;
                if self.epoch() == epoch && self.mirror_version(path) == held {
                    self.forget_locked(path, None).await;
                }
            }
            Err(_) => {}
        }
    }

    /// A failed write. `NotFound` drops the path; `VersionConflict` means the
    /// mirror was behind, so the path is refreshed (a client that reads and
    /// then writes again would otherwise conflict until the next poll). The
    /// error is returned unchanged.
    async fn after_failure(&self, path: &NotePath, e: CoreError) -> CoreError {
        match e {
            CoreError::NotFound(_) => self.forget(path, None).await,
            CoreError::VersionConflict { .. } => self.refresh(path).await,
            _ => {}
        }
        e
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use notelet_core::MemoryNoteRepo;
    use tokio::sync::Notify;

    use super::disk::testing::TempDir;
    use super::*;

    /// Lets a test stop a call of the fake remote half way: the call has its
    /// answer, announces it reached the gate, and waits to be released.
    #[derive(Default)]
    struct Gate {
        reached: Notify,
        release: Notify,
    }

    /// A remote backed by a memory store, that can be taken down, that counts
    /// and records what it is asked, and that can hold a call at a gate.
    #[derive(Default)]
    struct Spy {
        /// "Another client" writes here directly.
        inner: MemoryNoteRepo,
        down: AtomicBool,
        /// The next this many calls fail, then calls succeed again.
        fail_next: AtomicUsize,
        /// Answer a `put` without `updated_by`, as `RemoteNoteRepo` does.
        blank_actor: AtomicBool,
        gets: AtomicUsize,
        lists: Mutex<Vec<Vec<Filter>>>,
        list_gate: Mutex<Option<Arc<Gate>>>,
        get_gate: Mutex<Option<Arc<Gate>>>,
        /// Holds the next `put` or `append` after the remote has done it.
        write_gate: Mutex<Option<Arc<Gate>>>,
    }

    async fn gated<T>(slot: &Mutex<Option<Arc<Gate>>>, value: T) -> T {
        let gate = locked(slot).take();
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.release.notified().await;
        }
        value
    }

    impl Spy {
        fn up(&self) -> Result<(), CoreError> {
            if self.down.load(Ordering::Relaxed) {
                return Err(storage(std::io::Error::other("remote down")));
            }
            let failing = self.fail_next.load(Ordering::Relaxed);
            if failing > 0 {
                self.fail_next.store(failing - 1, Ordering::Relaxed);
                return Err(storage(std::io::Error::other("one call lost")));
            }
            Ok(())
        }

        fn gets(&self) -> usize {
            self.gets.load(Ordering::Relaxed)
        }

        fn gate_list(&self) -> Arc<Gate> {
            let gate = Arc::new(Gate::default());
            *locked(&self.list_gate) = Some(gate.clone());
            gate
        }

        fn gate_get(&self) -> Arc<Gate> {
            let gate = Arc::new(Gate::default());
            *locked(&self.get_gate) = Some(gate.clone());
            gate
        }

        fn gate_write(&self) -> Arc<Gate> {
            let gate = Arc::new(Gate::default());
            *locked(&self.write_gate) = Some(gate.clone());
            gate
        }

        /// What a listing of everything says now.
        async fn metas(&self) -> Vec<NoteMeta> {
            let page = Page::new(None, None).unwrap();
            self.inner
                .list("", &[], &page, None)
                .await
                .unwrap()
                .into_parts()
                .0
                .items
        }
    }

    #[async_trait]
    impl NoteRepo for Spy {
        async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
            self.up()?;
            self.gets.fetch_add(1, Ordering::Relaxed);
            let got = self.inner.get(path).await?;
            Ok(gated(&self.get_gate, got).await)
        }
        async fn get_view(
            &self,
            path: &NotePath,
            excerpt: &Excerpt,
        ) -> Result<Option<NoteView>, CoreError> {
            self.up()?;
            self.gets.fetch_add(1, Ordering::Relaxed);
            self.inner.get_view(path, excerpt).await
        }
        async fn put(
            &self,
            path: &NotePath,
            body: &str,
            expected: Option<i64>,
            by: &str,
        ) -> Result<PutResult, CoreError> {
            self.up()?;
            let mut done = self.inner.put(path, body, expected, by).await?;
            if self.blank_actor.load(Ordering::Relaxed) {
                done.note.updated_by.clear();
            }
            Ok(gated(&self.write_gate, done).await)
        }
        async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError> {
            self.up()?;
            let note = self.inner.append(path, text, by).await?;
            Ok(gated(&self.write_gate, note).await)
        }
        async fn delete(
            &self,
            path: &NotePath,
            expected: i64,
            by: &str,
        ) -> Result<Note, CoreError> {
            self.up()?;
            self.inner.delete(path, expected, by).await
        }
        async fn list(
            &self,
            prefix: &str,
            filters: &[Filter],
            page: &Page,
            probe: Option<&PrefixProbe>,
        ) -> Result<Listing, CoreError> {
            self.up()?;
            locked(&self.lists).push(filters.to_vec());
            let out = self.inner.list(prefix, filters, page, probe).await?;
            Ok(gated(&self.list_gate, out).await)
        }
        async fn search(
            &self,
            text: &str,
            prefix: &str,
            page: &Page,
        ) -> Result<PageOut<SearchHit>, CoreError> {
            self.up()?;
            self.inner.search(text, prefix, page).await
        }
        async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError> {
            self.up()?;
            self.inner.history(path, limit).await
        }
        async fn history_meta(
            &self,
            path: &NotePath,
            limit: u32,
        ) -> Result<Vec<RevisionMeta>, CoreError> {
            self.up()?;
            self.inner.history_meta(path, limit).await
        }
        async fn dump(&self, prefix: &str, page: &Page) -> Result<PageOut<DumpEntry>, CoreError> {
            self.up()?;
            self.inner.dump(prefix, page).await
        }
    }

    fn p(path: &str) -> NotePath {
        NotePath::parse(path).unwrap()
    }

    /// A space as a remote would report it.
    pub(super) fn space(id: i64, name: &str) -> Space {
        Space {
            id: SpaceId::new(id),
            name: SpaceName::parse(name).unwrap(),
        }
    }

    fn page() -> Page {
        Page::new(None, None).unwrap()
    }

    /// The notes a listing of everything shows (no hint asked for).
    async fn listed(repo: &dyn NoteRepo) -> Vec<NoteMeta> {
        repo.list("", &[], &page(), None)
            .await
            .unwrap()
            .into_parts()
            .0
            .items
    }

    /// A cache with a spy remote connected, mirror empty.
    async fn fixture() -> (Arc<Spy>, LocalCache) {
        let spy = Arc::new(Spy::default());
        let cache = LocalCache::new(None).await;
        cache.set_remote(spy.clone());
        (spy, cache)
    }

    /// "Another client" writes `path`.
    async fn other(spy: &Spy, path: &str, body: &str) -> Note {
        let path = p(path);
        let cur = spy.inner.get(&path).await.unwrap();
        spy.inner
            .put(&path, body, cur.map(|n| n.version), "other")
            .await
            .unwrap()
            .note
    }

    fn is_storage(e: &CoreError) -> bool {
        matches!(e, CoreError::Storage(_))
    }

    #[tokio::test]
    async fn reads_pass_through_until_filled_then_come_from_the_mirror() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        // empty mirror: the read goes to the remote
        let got = cache.get(&p("a/1.md")).await.unwrap().unwrap();
        assert_eq!((got.body.as_str(), spy.gets()), ("one", 1));
        assert!(!cache.is_filled());

        cache.sync_once().await.unwrap();
        assert!(cache.is_filled());
        assert_eq!(spy.gets(), 2, "the fill fetched the one body");

        // the remote moves on; the filled mirror does not ask
        other(&spy, "a/1.md", "two").await;
        let got = cache.get(&p("a/1.md")).await.unwrap().unwrap();
        assert_eq!((got.body.as_str(), got.version), ("one", 1));
        let view = cache
            .get_view(&p("a/1.md"), &Excerpt::whole())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(view.body, "one");
        assert_eq!(listed(&cache).await.len(), 1);
        assert_eq!(
            cache.search("one", "", &page()).await.unwrap().items.len(),
            1
        );
        assert_eq!(cache.dump("", &page()).await.unwrap().items[0].body, "one");
        assert_eq!(spy.gets(), 2);

        // the next poll brings the change
        cache.sync_once().await.unwrap();
        let got = cache.get(&p("a/1.md")).await.unwrap().unwrap();
        assert_eq!((got.body.as_str(), got.version), ("two", 2));
    }

    #[tokio::test]
    async fn the_mirror_answers_line_ranges_and_nearby_without_asking_the_remote() {
        let (spy, cache) = fixture().await;
        other(&spy, "projects/foo-proto/a.md", "l1\nl2\nl3\n").await;
        cache.sync_once().await.unwrap();
        assert!(cache.is_filled());
        let gets = spy.gets();
        let lists = locked(&spy.lists).len();

        // a line range is cut from the mirror by NoteView::of
        let range = |f, l| Excerpt::Lines(notelet_core::LineRange::new(f, l).unwrap());
        let v = cache
            .get_view(&p("projects/foo-proto/a.md"), &range(Some(2), Some(3)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (v.body.as_str(), v.truncated, v.size),
            ("l2\nl3\n", true, 9)
        );
        let outside = cache
            .get_view(&p("projects/foo-proto/a.md"), &range(Some(4), None))
            .await
            .unwrap_err();
        assert!(matches!(outside, CoreError::InvalidLines(_)), "{outside:?}");
        assert!(outside.to_string().contains("it has 3 lines"), "{outside}");
        assert!(cache
            .get_view(&p("projects/none.md"), &range(Some(1), None))
            .await
            .unwrap()
            .is_none());

        // an empty listing is judged by PrefixProbe::hint over the mirror's paths
        let probe = PrefixProbe::for_listing("projects/foo/", None).unwrap();
        let l = cache
            .list("projects/foo/", &[], &page(), Some(&probe))
            .await
            .unwrap();
        assert!(l.page().items.is_empty());
        assert_eq!(
            l.hint(),
            &notelet_core::PrefixHint::Nearby(vec!["projects/foo-proto/".to_string()])
        );
        let none = PrefixProbe::for_listing("lists/x", None).unwrap();
        let l = cache
            .list("lists/x", &[], &page(), Some(&none))
            .await
            .unwrap();
        assert_eq!(l.hint(), &notelet_core::PrefixHint::Nearby(vec![]));
        // no probe, no hint
        let l = cache
            .list("projects/foo/", &[], &page(), None)
            .await
            .unwrap();
        assert_eq!(l.hint(), &notelet_core::PrefixHint::NotLooked);

        assert_eq!(spy.gets(), gets, "answered from the mirror");
        assert_eq!(locked(&spy.lists).len(), lists, "answered from the mirror");
    }

    #[tokio::test]
    async fn a_delta_poll_lists_from_hw_minus_the_overlap_and_fetches_only_newer_versions() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        other(&spy, "a/2.md", "two").await;
        let hw = spy
            .metas()
            .await
            .iter()
            .map(|m| m.updated_at)
            .max()
            .unwrap();
        cache.sync_once().await.unwrap();
        assert_eq!(spy.gets(), 2);

        other(&spy, "a/3.md", "three").await;
        cache.sync_once().await.unwrap();
        // 1 and 2 are inside the window but not newer: only 3 was fetched
        assert_eq!(spy.gets(), 3);
        let lists = locked(&spy.lists).clone();
        assert!(lists[0].is_empty(), "the first pass lists everything");
        assert_eq!(
            lists[1],
            vec![Filter {
                field: Field::UpdatedAt,
                op: Op::Gte,
                value: FilterValue::Time(hw - SignedDuration::from_secs(60)),
            }],
            "hw is the remote's, minus 60 s"
        );
        assert!(cache.get(&p("a/3.md")).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn every_tenth_poll_lists_all_paths_and_drops_what_is_gone() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        let gone = other(&spy, "a/2.md", "two").await;
        cache.sync_once().await.unwrap();
        spy.inner
            .delete(&gone.path, gone.version, "other")
            .await
            .unwrap();
        // polls 1..=9 are deltas: they cannot see a delete
        for _ in 1..10 {
            cache.sync_once().await.unwrap();
            assert!(cache.get(&gone.path).await.unwrap().is_some());
        }
        // the 10th is a full listing
        cache.sync_once().await.unwrap();
        assert!(cache.get(&gone.path).await.unwrap().is_none());
        assert!(cache.get(&p("a/1.md")).await.unwrap().is_some());
        let lists = locked(&spy.lists).clone();
        assert_eq!(lists.len(), 11);
        assert!(lists[10].is_empty() && lists[1..10].iter().all(|f| f.len() == 1));
    }

    #[tokio::test]
    async fn a_relist_keeps_a_note_put_after_it_began() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        let gone = other(&spy, "a/2.md", "two").await;
        cache.sync_once().await.unwrap();
        spy.inner
            .delete(&gone.path, gone.version, "other")
            .await
            .unwrap();

        let gate = spy.gate_list();
        let relist = tokio::spawn({
            let cache = cache.clone();
            async move { cache.relist().await }
        });
        // the listing is taken; now this process writes a new note
        gate.reached.notified().await;
        cache
            .put(&p("a/new.md"), "fresh", None, "me")
            .await
            .unwrap();
        gate.release.notify_one();
        relist.await.unwrap().unwrap();

        assert!(cache.get(&p("a/new.md")).await.unwrap().is_some(), "kept");
        assert!(cache.get(&p("a/1.md")).await.unwrap().is_some());
        assert!(cache.get(&gone.path).await.unwrap().is_none(), "dropped");
    }

    #[tokio::test]
    async fn a_fetch_in_flight_cannot_bring_back_a_note_this_process_deleted() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        cache.sync_once().await.unwrap();
        other(&spy, "a/1.md", "two").await;

        let gate = spy.gate_get();
        let poll = tokio::spawn({
            let cache = cache.clone();
            async move { cache.sync_once().await }
        });
        gate.reached.notified().await;
        // the fetch holds version 2; this process deletes version 2
        cache.delete(&p("a/1.md"), 2, "me").await.unwrap();
        gate.release.notify_one();
        poll.await.unwrap().unwrap();
        assert!(cache.get(&p("a/1.md")).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn writes_go_to_the_remote_and_then_to_the_mirror() {
        let (spy, cache) = fixture().await;
        cache.sync_once().await.unwrap();
        assert!(cache.is_filled());

        let done = cache.put(&p("w/n.md"), "hello", None, "me").await.unwrap();
        assert!(done.changed);
        // read own write at once, with the remote's version
        let got = cache.get(&p("w/n.md")).await.unwrap().unwrap();
        assert_eq!((got.body.as_str(), got.version), ("hello", 1));
        assert_eq!(got, spy.inner.get(&p("w/n.md")).await.unwrap().unwrap());

        let appended = cache.append(&p("w/n.md"), "more", "me").await.unwrap();
        assert_eq!(appended.version, 2);
        let got = cache.get(&p("w/n.md")).await.unwrap().unwrap();
        assert_eq!(got.body, "hello\nmore");

        // history is not cached
        assert_eq!(cache.history(&p("w/n.md"), 10).await.unwrap().len(), 0);
        cache
            .put(&p("w/n.md"), "again", Some(2), "me")
            .await
            .unwrap();
        assert_eq!(cache.history(&p("w/n.md"), 10).await.unwrap().len(), 1);
        assert_eq!(cache.history_meta(&p("w/n.md"), 10).await.unwrap().len(), 1);

        let removed = cache.delete(&p("w/n.md"), 3, "me").await.unwrap();
        assert_eq!(removed.body, "again");
        assert!(cache.get(&p("w/n.md")).await.unwrap().is_none());
        assert_eq!(spy.inner.get(&p("w/n.md")).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_refused_write_leaves_the_mirror_and_a_not_found_drops_the_path() {
        let (spy, cache) = fixture().await;
        let n = other(&spy, "w/n.md", "one").await;
        cache.sync_once().await.unwrap();

        // a conflict changes nothing
        let err = cache.put(&n.path, "x", Some(9), "me").await.unwrap_err();
        assert!(matches!(err, CoreError::VersionConflict { .. }), "{err}");
        assert_eq!(cache.get(&n.path).await.unwrap().unwrap().body, "one");

        // the note is deleted elsewhere: the write meets NotFound
        spy.inner.delete(&n.path, 1, "other").await.unwrap();
        let err = cache.put(&n.path, "x", Some(1), "me").await.unwrap_err();
        assert!(matches!(err, CoreError::NotFound(_)), "{err}");
        assert!(
            cache.get(&n.path).await.unwrap().is_none(),
            "dropped at once"
        );

        // the same for a delete
        let m = other(&spy, "w/m.md", "one").await;
        cache.sync_once().await.unwrap();
        spy.inner.delete(&m.path, 1, "other").await.unwrap();
        let err = cache.delete(&m.path, 1, "me").await.unwrap_err();
        assert!(matches!(err, CoreError::NotFound(_)), "{err}");
        assert!(cache.get(&m.path).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_pass_through_read_that_finds_nothing_drops_the_path() {
        let (spy, cache) = fixture().await;
        let n = other(&spy, "w/n.md", "one").await;
        // a partial mirror (a failed first fill) is not served, but is kept tidy
        cache.place(n.clone(), Source::Poll).await;
        assert!(!cache.is_filled());
        spy.inner.delete(&n.path, 1, "other").await.unwrap();
        assert!(cache.get(&n.path).await.unwrap().is_none());
        assert!(cache.held(&n.path).is_none());
    }

    #[tokio::test]
    async fn a_put_gets_its_actor_from_the_next_listing_without_a_fetch() {
        let (spy, cache) = fixture().await;
        cache.sync_once().await.unwrap();
        spy.blank_actor.store(true, Ordering::Relaxed);
        cache.put(&p("w/n.md"), "hello", None, "me").await.unwrap();
        let got = cache.get(&p("w/n.md")).await.unwrap().unwrap();
        assert_eq!(got.updated_by, "", "the remote did not say");

        let gets = spy.gets();
        cache.sync_once().await.unwrap();
        let got = cache.get(&p("w/n.md")).await.unwrap().unwrap();
        assert_eq!((got.updated_by.as_str(), got.version), ("me", 1));
        assert_eq!(spy.gets(), gets, "patched from the listing, no get");
    }

    #[tokio::test]
    async fn without_a_remote_a_filled_mirror_reads_and_everything_else_fails() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        cache.sync_once().await.unwrap();

        cache.clear_remote();
        assert!(!cache.is_connected());
        assert_eq!(cache.get(&p("a/1.md")).await.unwrap().unwrap().body, "one");
        assert_eq!(listed(&cache).await.len(), 1);
        for err in [
            cache
                .put(&p("a/1.md"), "x", Some(1), "me")
                .await
                .unwrap_err(),
            cache.append(&p("a/1.md"), "x", "me").await.unwrap_err(),
            cache.delete(&p("a/1.md"), 1, "me").await.unwrap_err(),
            cache.history(&p("a/1.md"), 5).await.unwrap_err(),
            cache.sync_once().await.unwrap_err(),
        ] {
            assert!(is_storage(&err), "{err}");
            assert!(err.chain().to_string().contains("not connected"), "{err}");
        }

        // an unfilled cache has nothing to answer from either
        let empty = LocalCache::new(None).await;
        let err = empty.get(&p("a/1.md")).await.unwrap_err();
        assert!(is_storage(&err), "{err}");
        assert!(empty.list("", &[], &page(), None).await.is_err());
    }

    #[tokio::test]
    async fn a_remote_that_goes_down_fails_writes_and_polls_but_not_cached_reads() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        cache.sync_once().await.unwrap();
        spy.down.store(true, Ordering::Relaxed);
        assert!(cache.get(&p("a/1.md")).await.unwrap().is_some());
        assert!(is_storage(&cache.sync_once().await.unwrap_err()));
        assert!(is_storage(
            &cache.put(&p("a/2.md"), "x", None, "me").await.unwrap_err()
        ));
        assert!(cache.get(&p("a/2.md")).await.unwrap().is_none());
        // back up: the failed poll did not move hw or the poll count
        spy.down.store(false, Ordering::Relaxed);
        other(&spy, "a/1.md", "two").await;
        cache.sync_once().await.unwrap();
        assert_eq!(cache.get(&p("a/1.md")).await.unwrap().unwrap().body, "two");
    }

    #[tokio::test]
    async fn the_snapshot_is_written_by_the_lock_holder_and_loaded_by_everyone() {
        let tmp = TempDir::new("snap");
        let (spy, _) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        other(&spy, "a/2.md", "two").await;

        let writer = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        assert!(!writer.is_filled(), "no snapshot yet");
        writer.set_remote(spy.clone());
        // an unfilled mirror is never written
        writer.put(&p("a/3.md"), "three", None, "me").await.unwrap();
        assert!(!writer.persist().await.unwrap());
        assert!(!tmp.0.join("notes.json").exists());

        writer.sync_once().await.unwrap();
        assert!(writer.persist().await.unwrap());
        assert!(!writer.persist().await.unwrap(), "only after a change");
        writer.put(&p("a/4.md"), "four", None, "me").await.unwrap();
        assert!(writer.persist().await.unwrap());

        // a second process: reader, but it starts from the snapshot
        let reader = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        assert!(reader.is_filled());
        assert!(!reader.is_connected());
        let notes = listed(&reader).await;
        assert_eq!(notes.len(), 4);
        let got = reader.get(&p("a/4.md")).await.unwrap().unwrap();
        assert_eq!((got.body.as_str(), got.version), ("four", 1));
        reader.set_remote(spy.clone());
        reader.sync_once().await.unwrap();
        reader.put(&p("a/5.md"), "five", None, "me").await.unwrap();
        assert!(!reader.persist().await.unwrap(), "a reader never writes");

        // the writer's file is intact and has the hw, the reader's change is not in it
        drop((writer, reader));
        let next = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        assert_eq!(listed(&next).await.len(), 4);
        assert!(locked(&next.core.state).hw.is_some());
    }

    #[tokio::test]
    async fn a_snapshot_start_still_relists_and_catches_up() {
        let tmp = TempDir::new("catchup");
        let (spy, _) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        let gone = other(&spy, "a/2.md", "two").await;
        {
            let first = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
            first.set_remote(spy.clone());
            first.sync_once().await.unwrap();
            first.close().await;
        }
        spy.inner.delete(&gone.path, 1, "other").await.unwrap();
        other(&spy, "a/1.md", "newer").await;

        let again = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        assert!(again.is_filled());
        assert_eq!(again.get(&gone.path).await.unwrap().unwrap().body, "two");
        again.set_remote(spy.clone());
        again.sync_once().await.unwrap();
        assert!(again.get(&gone.path).await.unwrap().is_none());
        assert_eq!(
            again.get(&p("a/1.md")).await.unwrap().unwrap().body,
            "newer"
        );
    }

    /// A cache that mirrored `a/1.md` of space 7 (`alpha`) and was closed, its
    /// snapshot in `tmp`.
    async fn closed_in_space_7(tmp: &TempDir) -> Arc<Spy> {
        let (spy, _) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        let first = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        first.set_remote_in(spy.clone(), space(7, "alpha"));
        first.sync_once().await.unwrap();
        first.close().await;
        spy
    }

    #[tokio::test]
    async fn the_snapshot_records_the_space_and_answers_for_it_before_any_connection() {
        let tmp = TempDir::new("space-rec");
        closed_in_space_7(&tmp).await;
        let on_disk = DiskCache::open(tmp.0.clone())
            .unwrap()
            .read()
            .unwrap()
            .unwrap();
        assert_eq!(
            on_disk.space,
            Some(SnapshotSpace {
                id: 7,
                name: "alpha".into()
            })
        );

        // a new process: no remote at all, and it still knows where it is
        let again = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        assert!(again.is_filled() && !again.is_connected());
        assert_eq!(again.space().await.unwrap(), space(7, "alpha"));
    }

    #[tokio::test]
    async fn a_remote_in_another_space_drops_the_snapshot_and_the_mirror() {
        let tmp = TempDir::new("space-drop");
        closed_in_space_7(&tmp).await;
        let again = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        // until the first connection, the old snapshot answers
        assert_eq!(again.get(&p("a/1.md")).await.unwrap().unwrap().body, "one");

        // the same id under another name: a rename, the notes are the same
        again.adopt_space(&space(7, "renamed")).await;
        assert!(again.is_filled());
        assert_eq!(again.space().await.unwrap(), space(7, "renamed"));
        assert!(tmp.0.join("notes.json").exists());

        // another id: those notes are of a space this token no longer reaches
        again.adopt_space(&space(9, "beta")).await;
        assert!(!again.is_filled(), "the mirror is empty again");
        assert!(locked(&again.core.mirror).paths().is_empty());
        assert!(
            !tmp.0.join("notes.json").exists(),
            "the snapshot file of the other space is gone"
        );
        assert_eq!(again.space().await.unwrap(), space(9, "beta"));
    }

    /// The same, through the connect: a remote that reports another space
    /// makes the cache forget the old notes and fill from the new space.
    #[tokio::test]
    async fn a_connect_to_another_space_refills_from_that_space() {
        let tmp = TempDir::new("space-flow");
        closed_in_space_7(&tmp).await;
        let beta = Arc::new(Spy::default());
        other(&beta, "b/1.md", "beta one").await;

        let again = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        assert!(again.get(&p("a/1.md")).await.unwrap().is_some());
        let timing = Timing {
            poll: Duration::from_millis(10),
            backoff_min: Duration::from_millis(5),
            backoff_max: Duration::from_millis(20),
        };
        again.spawn_with(timing, {
            let beta = beta.clone();
            move || {
                let beta = beta.clone();
                async move { Ok(Connected::new(beta, space(9, "beta"))) }
            }
        });
        let c = again.clone();
        eventually("the refill from the other space", || {
            let c = c.clone();
            async move { c.is_filled() && c.get(&p("b/1.md")).await.unwrap().is_some() }
        })
        .await;
        assert!(again.get(&p("a/1.md")).await.unwrap().is_none());
        assert_eq!(again.space().await.unwrap(), space(9, "beta"));
        again.close().await;
        let on_disk = DiskCache::open(tmp.0.clone())
            .unwrap()
            .read()
            .unwrap()
            .unwrap();
        assert_eq!(on_disk.space.map(|s| s.id), Some(9));
        assert_eq!(on_disk.notes.len(), 1);
    }

    /// A pass that was running when the mirror was dropped (the remote was
    /// found in another space) places nothing afterwards, fails, and leaves
    /// the cache empty and unfilled: the old space's answers do not refill it.
    #[tokio::test]
    async fn a_pass_across_a_drop_cannot_refill_the_mirror_from_the_old_space() {
        let (spy, cache) = fixture().await;
        for i in 0..3 {
            other(&spy, &format!("a/{i}.md"), "old space").await;
        }
        // the pass is held inside the fetch of its first body
        let gate = spy.gate_get();
        let pass = tokio::spawn({
            let cache = cache.clone();
            async move { cache.sync_once().await }
        });
        gate.reached.notified().await;

        // the remote is found in another space now: the mirror is dropped
        cache.adopt_space(&space(2, "beta")).await;
        gate.release.notify_one();
        let err = pass.await.unwrap().expect_err("the pass must fail");
        assert!(err.chain().to_string().contains("another space"), "{err}");
        assert!(
            locked(&cache.core.mirror).paths().is_empty(),
            "nothing was placed"
        );
        assert!(!cache.is_filled());
        assert!(
            locked(&cache.core.state).hw.is_none(),
            "no progress was recorded"
        );
        assert_eq!(cache.space().await.unwrap(), space(2, "beta"));
    }

    /// The check on a place itself: a poll that began before the drop places
    /// nothing after it, a write of this process does.
    #[tokio::test]
    async fn a_poll_that_began_before_a_drop_places_nothing() {
        let (spy, cache) = fixture().await;
        let note = other(&spy, "a/1.md", "old").await;
        locked(&cache.core.state).pass = Some(Pass {
            epoch: cache.core.epoch.load(Ordering::Acquire),
            ..Pass::default()
        });
        cache.adopt_space(&space(2, "beta")).await;
        assert!(!cache.place(note.clone(), Source::Poll).await);
        assert!(
            cache
                .place(
                    note,
                    Source::Write {
                        epoch: cache.epoch()
                    }
                )
                .await
        );
    }

    /// The answer of a write that was obtained before the mirror was dropped
    /// is returned to the caller but not placed after the drop: it is a note
    /// of the old space, and a same-path note with a higher old version would
    /// not heal by itself.
    #[tokio::test]
    async fn a_write_answered_before_a_drop_is_not_placed_after_it() {
        for append in [false, true] {
            let (spy, cache) = fixture().await;
            // the remote has done the write; the answer is held on its way back
            let gate = spy.gate_write();
            let write = tokio::spawn({
                let cache = cache.clone();
                async move {
                    if append {
                        cache
                            .append(&p("a/1.md"), "old space", "me")
                            .await
                            .map(|_| ())
                    } else {
                        cache
                            .put(&p("a/1.md"), "old space", None, "me")
                            .await
                            .map(|_| ())
                    }
                }
            });
            gate.reached.notified().await;
            cache.adopt_space(&space(2, "beta")).await;
            gate.release.notify_one();
            write
                .await
                .unwrap()
                .expect("the caller still gets the answer");
            assert!(
                locked(&cache.core.mirror).paths().is_empty(),
                "append: {append}: the old space's answer was placed in the new space's mirror"
            );
        }
    }

    /// The same for a refresh after a conflict: what it read before the drop
    /// is not placed after it (the mirror held nothing for the path before, and
    /// holds nothing after, so only the epoch tells them apart).
    #[tokio::test]
    async fn a_refresh_read_before_a_drop_is_not_placed_after_it() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "v1").await;
        other(&spy, "a/1.md", "v2").await;
        // the remote is at version 2. A put against a stale version conflicts,
        // and the cache refreshes the path; the refresh's read is held after
        // the remote has answered it
        let gate = spy.gate_get();
        let write = tokio::spawn({
            let cache = cache.clone();
            async move { cache.put(&p("a/1.md"), "mine", Some(1), "me").await }
        });
        gate.reached.notified().await;
        cache.adopt_space(&space(2, "beta")).await;
        gate.release.notify_one();
        let err = write.await.unwrap().expect_err("a conflict");
        assert!(matches!(err, CoreError::VersionConflict { .. }), "{err:?}");
        assert!(
            locked(&cache.core.mirror).paths().is_empty(),
            "the old space's note was placed in the new space's mirror"
        );
    }

    /// The remote is restarted with the same token listed for another space,
    /// on the same address, which expires the session without ending this
    /// client (rmcp opens a new one, there is no new connect). The cache must
    /// notice at its next poll: empty its mirror, serve no note of the old
    /// space afterwards, report the new space, and fill from it.
    #[tokio::test]
    async fn a_token_moved_to_another_space_on_the_remote_empties_the_mirror() {
        use crate::auth::{digest, Access, Actor, Grant, Resolver, TokenTable};
        use crate::remote::testing::Restartable;
        use crate::remote::RemoteNoteRepo;
        use notelet_core::{MemorySpaces, SpaceService};

        const TOKEN: &str = "throwaway-cache-token";
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        let mut made = Vec::new();
        for (name, only, same) in [
            ("alpha", "a/only-alpha.md", "same in alpha"),
            ("beta", "b/only-beta.md", "same in beta"),
        ] {
            let name = SpaceName::parse(name).unwrap();
            made.push(spaces.create(&name).await.unwrap());
            let notes = spaces.open(&name).await.unwrap().notes;
            notes.put(only, "only here", None, "t").await.unwrap();
            notes.put("n/same.md", same, None, "t").await.unwrap();
        }
        let router_in = |space: &Space| {
            let mut table = TokenTable::default();
            table.insert(
                digest(TOKEN),
                Grant::for_test(space.name.clone(), Actor::new("t")),
            );
            let spaces = spaces.clone();
            async move {
                let resolver = Resolver::open(table, &spaces).await.unwrap();
                let cfg = crate::config::Config {
                    bind: "127.0.0.1:0".parse().unwrap(),
                    actor: "fallback".into(),
                    file_root: None,
                    write_files: None,
                };
                crate::server::build_router(
                    &Access::Tokens {
                        resolver: Arc::new(resolver),
                        login: None,
                    },
                    &cfg,
                )
            }
        };
        let server = Restartable::start(router_in(&made[0]).await).await;

        let cache = LocalCache::new(None).await;
        let timing = Timing {
            poll: Duration::from_millis(10),
            backoff_min: Duration::from_millis(5),
            backoff_max: Duration::from_millis(20),
        };
        cache.spawn_with(timing, {
            let url = server.url.clone();
            move || {
                let url = url.clone();
                async move {
                    let remote = Arc::new(RemoteNoteRepo::connect(&url, Some(TOKEN)).await?);
                    Ok(remote.into_connected())
                }
            }
        });
        let c = cache.clone();
        eventually("the fill from alpha", || {
            let c = c.clone();
            async move { c.is_filled() }
        })
        .await;
        assert_eq!(cache.space().await.unwrap(), made[0]);
        assert_eq!(
            cache.get(&p("n/same.md")).await.unwrap().unwrap().body,
            "same in alpha"
        );
        assert!(cache.get(&p("a/only-alpha.md")).await.unwrap().is_some());

        // the restart: the same URL, the token now in beta
        server.restart(router_in(&made[1]).await);
        let c = cache.clone();
        let beta = made[1].clone();
        eventually("the new space to be noticed and filled", || {
            let (c, beta) = (c.clone(), beta.clone());
            async move { c.is_filled() && c.space().await.is_ok_and(|s| s == beta) }
        })
        .await;

        // no note of the old space is served, not even through a same-path
        // note (which a delta poll alone would have left mixed)
        assert!(cache.get(&p("a/only-alpha.md")).await.unwrap().is_none());
        assert_eq!(
            cache.get(&p("n/same.md")).await.unwrap().unwrap().body,
            "same in beta"
        );
        let held: Vec<String> = locked(&cache.core.mirror)
            .paths()
            .iter()
            .map(|p| p.as_str().to_string())
            .collect();
        assert_eq!(held, ["b/only-beta.md", "n/same.md"]);
        assert_eq!(
            cache.space().await.unwrap(),
            made[1],
            "space_current reports the new id"
        );
        cache.close().await;
    }

    /// 0.8 wrote no space: that snapshot cannot say whose notes it holds, so
    /// it is not used (and the next persist overwrites it).
    #[tokio::test]
    async fn a_snapshot_without_a_space_is_ignored() {
        let tmp = TempDir::new("space-old");
        std::fs::create_dir_all(&tmp.0).unwrap();
        std::fs::write(
            tmp.0.join("notes.json"),
            br#"{"hw":null,"notes":[{"path":"a/1.md","body":"old","version":1,"updated_at":"2026-01-01T00:00:00Z","updated_by":"t"}]}"#,
        )
        .unwrap();
        let cache = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;
        assert!(!cache.is_filled(), "nothing of it is trusted");
        assert!(locked(&cache.core.mirror).paths().is_empty());
        assert!(locked(&cache.core.space).is_none());

        // the first connect fills it from the remote, and the file is replaced
        let (spy, _) = fixture().await;
        other(&spy, "b/1.md", "new").await;
        cache.set_remote(spy.clone());
        cache.sync_once().await.unwrap();
        assert!(cache.persist().await.unwrap());
        let on_disk = DiskCache::open(tmp.0.clone())
            .unwrap()
            .read()
            .unwrap()
            .unwrap();
        assert_eq!(on_disk.space.map(|s| s.name), Some("alpha".to_string()));
        assert_eq!(on_disk.notes.len(), 1);
    }

    /// With no snapshot there is no space to answer with: `space_current`
    /// waits for the connect, as a read of an empty mirror does.
    #[tokio::test]
    async fn a_cold_start_learns_its_space_from_the_connect() {
        let (spy, _) = fixture().await;
        let cache = LocalCache::new(None).await;
        cache.spawn_with(slow_task(), {
            let spy = spy.clone();
            move || {
                let spy = spy.clone();
                async move { Ok(Connected::new(spy, space(3, "gamma"))) }
            }
        });
        assert_eq!(cache.space().await.unwrap(), space(3, "gamma"));
        cache.close().await;

        // and with no way to connect it is an error, not a guess
        let lonely = LocalCache::new(None).await;
        assert!(lonely.space().await.is_err());
    }

    /// Poll `cond` until it holds, for at most 10 s.
    async fn eventually<F, Fut>(what: &str, mut cond: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        for _ in 0..1000 {
            if cond().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test]
    async fn the_task_connects_with_back_off_fills_polls_and_persists() {
        let tmp = TempDir::new("task");
        let (spy, _) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        let cache = LocalCache::new(Some(DiskCache::open(tmp.0.clone()).unwrap())).await;

        let attempts = Arc::new(AtomicUsize::new(0));
        let timing = Timing {
            poll: Duration::from_millis(10),
            backoff_min: Duration::from_millis(5),
            backoff_max: Duration::from_millis(20),
        };
        cache.spawn_with(timing, {
            let (spy, attempts) = (spy.clone(), attempts.clone());
            move || {
                let (spy, attempts) = (spy.clone(), attempts.clone());
                async move {
                    if attempts.fetch_add(1, Ordering::Relaxed) < 2 {
                        return Err(storage(std::io::Error::other("refused")));
                    }
                    Ok(Connected::new(spy, space(1, "alpha")))
                }
            }
        });

        let c = cache.clone();
        eventually("the first fill", || {
            let c = c.clone();
            async move { c.is_filled() }
        })
        .await;
        assert!(attempts.load(Ordering::Relaxed) >= 3, "two refusals first");

        // another client's change arrives by polling
        other(&spy, "a/2.md", "two").await;
        let c = cache.clone();
        eventually("the poll", || {
            let c = c.clone();
            async move { c.get(&p("a/2.md")).await.unwrap().is_some() }
        })
        .await;

        // the remote is down for a while: polls fail and are retried with the
        // back-off, the connection is kept, and the change arrives afterwards
        spy.down.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(cache.is_connected(), "failed polls do not drop the client");
        spy.down.store(false, Ordering::Relaxed);
        other(&spy, "a/3.md", "three").await;
        let c = cache.clone();
        eventually("the recovery", || {
            let c = c.clone();
            async move { c.get(&p("a/3.md")).await.unwrap().is_some() }
        })
        .await;

        cache.close().await;
        assert!(tmp.0.join("notes.json").exists());
    }

    /// Timing that never gets to poll or back off within a test: only what a
    /// caller does itself can make progress.
    fn slow_task() -> Timing {
        Timing {
            poll: Duration::from_secs(3600),
            backoff_min: Duration::from_secs(3600),
            backoff_max: Duration::from_secs(3600),
        }
    }

    #[tokio::test]
    async fn a_cold_start_call_waits_for_the_connect_instead_of_failing() {
        let spy = Arc::new(Spy::default());
        other(&spy, "a/1.md", "one").await;
        let cache = LocalCache::new(None).await;
        let attempts = Arc::new(AtomicUsize::new(0));
        cache.spawn_with(slow_task(), {
            let (spy, attempts) = (spy.clone(), attempts.clone());
            move || {
                let (spy, attempts) = (spy.clone(), attempts.clone());
                async move {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    // the remote becomes ready only after a delay
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    Ok(Connected::new(spy, space(1, "alpha")))
                }
            }
        });

        // no snapshot, no mirror: these go to the remote, which is still being
        // connected; all of them share the one attempt (the task's, or theirs)
        let (one, page) = (p("a/1.md"), page());
        let (a, b, c) = tokio::join!(
            cache.get(&one),
            cache.list("", &[], &page, None),
            cache.history(&one, 5),
        );
        assert_eq!(a.unwrap().unwrap().body, "one");
        assert_eq!(b.unwrap().page().items.len(), 1);
        assert!(c.unwrap().is_empty());
        assert_eq!(attempts.load(Ordering::Relaxed), 1, "single flight");
        cache.close().await;
    }

    #[tokio::test]
    async fn callers_that_waited_for_a_failed_attempt_share_its_failure() {
        let cache = LocalCache::new(None).await;
        let attempts = Arc::new(AtomicUsize::new(0));
        cache.spawn_with(slow_task(), {
            let attempts = attempts.clone();
            move || {
                let attempts = attempts.clone();
                async move {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Err(storage(std::io::Error::other("refused")))
                }
            }
        });
        let (one, two) = (p("a/1.md"), p("a/2.md"));
        let (a, b) = tokio::join!(cache.get(&one), cache.get(&two));
        for err in [a.unwrap_err(), b.unwrap_err()] {
            assert!(is_storage(&err), "{err}");
            assert!(err.chain().to_string().contains("refused"), "{err}");
        }
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        cache.close().await;
    }

    #[tokio::test]
    async fn one_lost_call_fails_that_call_only_and_the_next_one_goes_through_at_once() {
        let (spy, cache) = fixture().await;
        cache.sync_once().await.unwrap();
        // no task runs here: only the calls below can meet the injected failure
        spy.fail_next.store(1, Ordering::Relaxed);
        let err = cache
            .put(&p("w/n.md"), "one", None, "me")
            .await
            .unwrap_err();
        assert!(is_storage(&err), "{err}");
        assert!(cache.is_connected(), "the client is kept");
        let started = std::time::Instant::now();
        cache.put(&p("w/n.md"), "one", None, "me").await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));

        // a failed poll keeps the client too
        spy.fail_next.store(1, Ordering::Relaxed);
        assert!(cache.sync_once().await.is_err());
        assert!(cache.is_connected());
        cache.sync_once().await.unwrap();
    }

    #[tokio::test]
    async fn a_client_shown_to_be_dead_is_replaced_on_demand() {
        let spy = Arc::new(Spy::default());
        other(&spy, "a/1.md", "one").await;
        let cache = LocalCache::new(None).await;
        let dead = Arc::new(AtomicBool::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        cache.spawn_with(slow_task(), {
            let (spy, dead, attempts) = (spy.clone(), dead.clone(), attempts.clone());
            move || {
                let (spy, dead, attempts) = (spy.clone(), dead.clone(), attempts.clone());
                async move {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    // the new connection is alive again
                    dead.store(false, Ordering::Relaxed);
                    let probe = dead.clone();
                    Ok(Connected::new(spy, space(1, "alpha"))
                        .closed_when(move || probe.load(Ordering::Relaxed)))
                }
            }
        });
        assert!(cache.get(&p("a/1.md")).await.unwrap().is_some());
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        assert!(cache.get(&p("a/1.md")).await.unwrap().is_some());
        assert_eq!(attempts.load(Ordering::Relaxed), 1, "alive: kept");

        dead.store(true, Ordering::Relaxed);
        assert!(cache.get(&p("a/1.md")).await.unwrap().is_some());
        assert_eq!(attempts.load(Ordering::Relaxed), 2, "dead: connected anew");
        cache.close().await;
    }

    #[tokio::test]
    async fn a_conflict_refreshes_the_stale_entry_so_the_next_write_can_succeed() {
        let (spy, cache) = fixture().await;
        let n = other(&spy, "w/n.md", "one").await;
        cache.sync_once().await.unwrap();
        // another client moves it on; this mirror is behind until the next poll
        other(&spy, "w/n.md", "two").await;
        assert_eq!(cache.get(&n.path).await.unwrap().unwrap().version, 1);

        let err = cache.put(&n.path, "mine", Some(1), "me").await.unwrap_err();
        assert!(matches!(err, CoreError::VersionConflict { .. }), "{err}");
        let got = cache.get(&n.path).await.unwrap().unwrap();
        assert_eq!((got.body.as_str(), got.version), ("two", 2));
        cache.put(&n.path, "mine", Some(2), "me").await.unwrap();

        // the same for a delete, and for a create that finds the note there
        other(&spy, "w/n.md", "three").await;
        let err = cache.delete(&n.path, 3, "me").await.unwrap_err();
        assert!(matches!(err, CoreError::VersionConflict { .. }), "{err}");
        assert_eq!(cache.get(&n.path).await.unwrap().unwrap().body, "three");
        let err = cache.put(&n.path, "x", None, "me").await.unwrap_err();
        assert!(matches!(err, CoreError::VersionConflict { .. }), "{err}");
    }

    #[tokio::test]
    async fn a_refresh_in_flight_cannot_bring_back_a_note_deleted_meanwhile() {
        let (spy, cache) = fixture().await;
        let n = other(&spy, "w/n.md", "one").await;
        cache.sync_once().await.unwrap();
        other(&spy, "w/n.md", "two").await;

        // this write conflicts (the mirror is behind) and starts a refresh,
        // whose read of the remote is held at the gate
        let gate = spy.gate_get();
        let writer = tokio::spawn({
            let (cache, path) = (cache.clone(), n.path.clone());
            async move { cache.put(&path, "mine", Some(1), "me").await }
        });
        gate.reached.notified().await;
        // meanwhile another session deletes the note (no pass is running)
        cache.delete(&n.path, 2, "me").await.unwrap();
        gate.release.notify_one();
        let err = writer.await.unwrap().unwrap_err();
        assert!(matches!(err, CoreError::VersionConflict { .. }), "{err}");
        assert!(cache.get(&n.path).await.unwrap().is_none(), "stays gone");
    }

    #[tokio::test]
    async fn an_unchanged_put_behind_the_mirror_takes_the_remote_copy() {
        let (spy, cache) = fixture().await;
        let n = other(&spy, "w/n.md", "one").await;
        cache.sync_once().await.unwrap();
        other(&spy, "w/n.md", "same").await;
        // the remote answers without `updated_by`, as RemoteNoteRepo does
        spy.blank_actor.store(true, Ordering::Relaxed);
        let done = cache.put(&n.path, "same", Some(2), "me").await.unwrap();
        assert!(!done.changed);
        let got = cache.get(&n.path).await.unwrap().unwrap();
        assert_eq!((got.version, got.updated_by.as_str()), (2, "other"));
    }

    /// How long a read that must not wait for the fill may take in a test.
    const PROMPT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn a_read_during_a_slow_fill_goes_to_the_remote_without_waiting_for_the_fill() {
        let (spy, cache) = fixture().await;
        for i in 0..3 {
            other(&spy, &format!("a/{i}.md"), "body").await;
        }
        // the fill is held inside the fetch of its first body
        let gate = spy.gate_get();
        let fill = tokio::spawn({
            let cache = cache.clone();
            async move { cache.sync_once().await }
        });
        gate.reached.notified().await;
        assert!(!cache.is_filled());

        let gets = spy.gets();
        let read = tokio::time::timeout(PROMPT, async {
            let got = cache.get(&p("a/2.md")).await.unwrap().unwrap();
            let view = cache.get_view(&p("a/1.md"), &Excerpt::whole()).await;
            let all = listed(&cache).await;
            (got, view.unwrap().unwrap(), all)
        })
        .await
        .expect("the read waited for the fill");
        assert_eq!(read.0.body, "body");
        assert_eq!(read.2.len(), 3);
        assert!(spy.gets() >= gets + 2, "both reads went to the remote");
        assert!(!cache.is_filled(), "the fill is still held");

        gate.release.notify_one();
        fill.await.unwrap().unwrap();
        assert!(cache.is_filled());
    }

    #[tokio::test]
    async fn a_read_while_the_fill_waits_for_a_listing_does_not_wait_for_it_either() {
        let (spy, cache) = fixture().await;
        other(&spy, "a/1.md", "one").await;
        let gate = spy.gate_list();
        let fill = tokio::spawn({
            let cache = cache.clone();
            async move { cache.sync_once().await }
        });
        gate.reached.notified().await;

        let got = tokio::time::timeout(PROMPT, cache.get(&p("a/1.md")))
            .await
            .expect("the read waited for the fill");
        assert_eq!(got.unwrap().unwrap().body, "one");
        assert!(!cache.is_filled());

        gate.release.notify_one();
        fill.await.unwrap().unwrap();
        assert!(cache.is_filled());
    }

    #[tokio::test]
    async fn a_cold_start_read_waits_for_the_connect_and_not_for_the_fill_that_follows() {
        let spy = Arc::new(Spy::default());
        for i in 0..3 {
            other(&spy, &format!("a/{i}.md"), "body").await;
        }
        let gate = spy.gate_get();
        let cache = LocalCache::new(None).await;
        // the task connects (after a delay) and then starts its fill, which
        // the gate holds in its first body fetch
        cache.spawn_with(slow_task(), {
            let spy = spy.clone();
            move || {
                let spy = spy.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Ok(Connected::new(spy, space(1, "alpha")))
                }
            }
        });

        let got = tokio::time::timeout(PROMPT, cache.get_view(&p("a/1.md"), &Excerpt::whole()))
            .await
            .expect("the read waited for more than the connect");
        assert_eq!(got.unwrap().unwrap().body, "body");
        assert!(!cache.is_filled(), "the read did not wait for the fill");
        // the fill does run: it reaches its gate, and finishes when released
        tokio::time::timeout(PROMPT, gate.reached.notified())
            .await
            .expect("the fill never started");
        gate.release.notify_one();
        let c = cache.clone();
        eventually("the fill", || {
            let c = c.clone();
            async move { c.is_filled() }
        })
        .await;
        cache.close().await;
    }

    #[test]
    fn the_back_off_doubles_from_30_s_to_5_min() {
        let t = Timing::default();
        let mut d = t.backoff_min;
        let mut seen = vec![d.as_secs()];
        for _ in 0..5 {
            d = t.next_backoff(d);
            seen.push(d.as_secs());
        }
        assert_eq!(seen, [30, 60, 120, 240, 300, 300]);
        assert_eq!(t.poll, Duration::from_secs(30));
    }
}
