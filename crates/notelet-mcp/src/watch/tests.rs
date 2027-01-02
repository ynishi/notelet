//! Rounds over a scratch root and a memory store that counts its calls and can
//! be taken down. The samples of secrets are put together at run time.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use notelet_core::{
    CoreError, Excerpt, Filter, Listing, MemoryNoteRepo, Note, NotePath, NoteRepo, NoteService,
    NoteView, Page, PageOut, PrefixProbe, PutResult, Revision, RevisionMeta, SearchHit, Space,
    SpaceId, SpaceName,
};

use super::decide::{before_read, on_review, reconcile, BeforeRead, OnReview, Reconciled};
use super::include::{Select, Verdict};
use super::scan::{
    read_between, read_stable, round, stat_of, Ctx, Memory, Read, Refusals, RoundEnd,
};
use super::secret::{find_secret, SecretKind};
use super::state::{
    state_dir, Base, Conflict, Entry, Failures, Record, RecordFile, Skip, SpaceRecord, Stat, Why,
    LISTED_FAILURES,
};
use super::{run, Connector, RemoteConnector, Settings, Target};
use crate::auth::{digest, Access, Actor, Bound, CurrentSpace, Resolver};
use crate::config::Config;
use crate::files::{scratch, FileRoot, Marked};
use crate::write_files::{Patterns, WriteFiles};

const NEVER: usize = usize::MAX;

/// A memory store that counts what `watch` asks of it.
struct Counting {
    inner: MemoryNoteRepo,
    puts: AtomicUsize,
    gets: AtomicUsize,
    histories: AtomicUsize,
    /// The number of puts after which the store goes down.
    down_after: AtomicUsize,
    /// The path whose puts the store refuses.
    refusing: Mutex<Option<String>>,
    /// A state directory whose record is looked at at every put.
    watched: Mutex<Option<PathBuf>>,
    /// How many paths that record held at each put.
    recorded_at_put: Mutex<Vec<usize>>,
}

impl Counting {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryNoteRepo::default(),
            puts: AtomicUsize::new(0),
            gets: AtomicUsize::new(0),
            histories: AtomicUsize::new(0),
            down_after: AtomicUsize::new(NEVER),
            refusing: Mutex::new(None),
            watched: Mutex::new(None),
            recorded_at_put: Mutex::new(Vec::new()),
        })
    }

    fn refuse(&self, path: Option<&str>) {
        *self.refusing.lock().unwrap() = path.map(str::to_string);
    }

    fn puts(&self) -> usize {
        self.puts.load(Ordering::SeqCst)
    }

    /// puts, gets and history reads
    fn calls(&self) -> (usize, usize, usize) {
        (
            self.puts(),
            self.gets.load(Ordering::SeqCst),
            self.histories.load(Ordering::SeqCst),
        )
    }

    fn is_down(&self) -> bool {
        self.puts() >= self.down_after.load(Ordering::SeqCst)
    }

    fn up(&self) {
        self.down_after.store(NEVER, Ordering::SeqCst);
    }

    fn check(&self) -> Result<(), CoreError> {
        if self.is_down() {
            return Err(CoreError::Storage(Box::new(std::io::Error::other("down"))));
        }
        Ok(())
    }
}

#[async_trait]
impl NoteRepo for Counting {
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
        self.check()?;
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(path).await
    }

    async fn get_view(
        &self,
        path: &NotePath,
        excerpt: &Excerpt,
    ) -> Result<Option<NoteView>, CoreError> {
        self.inner.get_view(path, excerpt).await
    }

    async fn put(
        &self,
        path: &NotePath,
        body: &str,
        expected: Option<i64>,
        by: &str,
    ) -> Result<PutResult, CoreError> {
        self.check()?;
        let watched = self.watched.lock().unwrap().clone();
        if let Some(state) = watched {
            let record = RecordFile::unlocked(&state).load().unwrap();
            let paths = record.sent.map_or(0, |s| s.paths.len());
            self.recorded_at_put.lock().unwrap().push(paths);
        }
        let refused = self.refusing.lock().unwrap().as_deref() == Some(path.as_str());
        let put = if refused {
            Err(CoreError::InvalidPath("refused".into()))
        } else {
            self.inner.put(path, body, expected, by).await
        };
        self.puts.fetch_add(1, Ordering::SeqCst);
        put
    }

    async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError> {
        self.inner.append(path, text, by).await
    }

    async fn delete(&self, path: &NotePath, expected: i64, by: &str) -> Result<Note, CoreError> {
        self.inner.delete(path, expected, by).await
    }

    async fn list(
        &self,
        prefix: &str,
        filters: &[Filter],
        page: &Page,
        probe: Option<&PrefixProbe>,
    ) -> Result<Listing, CoreError> {
        self.inner.list(prefix, filters, page, probe).await
    }

    async fn search(
        &self,
        text: &str,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<SearchHit>, CoreError> {
        self.inner.search(text, prefix, page).await
    }

    async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError> {
        self.inner.history(path, limit).await
    }

    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError> {
        self.check()?;
        self.histories.fetch_add(1, Ordering::SeqCst);
        self.inner.history_meta(path, limit).await
    }

    async fn dump(
        &self,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<notelet_core::DumpEntry>, CoreError> {
        self.inner.dump(prefix, page).await
    }
}

fn space(id: i64) -> Space {
    Space {
        id: SpaceId::new(id),
        name: SpaceName::parse("alpha").unwrap(),
    }
}

struct MemoryTarget {
    repo: Arc<Counting>,
    notes: NoteService,
    space: Space,
}

impl MemoryTarget {
    fn new(repo: Arc<Counting>, id: i64) -> Self {
        Self {
            notes: NoteService::new(repo.clone()),
            repo,
            space: space(id),
        }
    }
}

#[async_trait]
impl Target for MemoryTarget {
    fn notes(&self) -> &NoteService {
        &self.notes
    }

    async fn space(&self) -> Result<Space, CoreError> {
        self.repo.check()?;
        Ok(self.space.clone())
    }
}

#[async_trait]
impl Connector for Arc<Counting> {
    async fn connect(&self) -> Result<Box<dyn Target>, CoreError> {
        self.check()?;
        Ok(Box::new(MemoryTarget::new(self.clone(), 1)))
    }
}

fn ctx(root: &Path, dry_run: bool, settle: Duration) -> Ctx {
    Ctx {
        root: root.to_path_buf(),
        select: Select::parse(&["docs/*".into()], &["md".into()]).unwrap(),
        max_bytes: 262_144,
        settle,
        by: Actor::new("watch"),
        dry_run,
    }
}

/// A time at which every file of the test has settled.
fn later(minutes: i64) -> Timestamp {
    Timestamp::now() + SignedDuration::from_mins(60 + minutes)
}

struct Fixture {
    root: PathBuf,
    state: PathBuf,
    repo: Arc<Counting>,
    notes: NoteService,
    /// The refused files, kept from round to round as one process does.
    refused: tokio::sync::Mutex<Refusals>,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let repo = Counting::new();
        let root = scratch(&format!("watch-{tag}"));
        std::fs::create_dir_all(root.join("docs")).unwrap();
        Self {
            root,
            state: scratch(&format!("watch-state-{tag}")),
            notes: NoteService::new(Arc::new(repo.inner_handle())),
            repo,
            refused: tokio::sync::Mutex::new(Refusals::default()),
        }
    }

    /// Write `rel`, with an mtime no earlier write of the test had.
    fn write(&self, rel: &str, body: &str) {
        std::fs::write(self.root.join(rel), body).unwrap();
        self.touch(rel);
    }

    fn touch(&self, rel: &str) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let time: SystemTime = UNIX_EPOCH + Duration::from_secs(1_000_000_000 + n);
        std::fs::File::options()
            .write(true)
            .open(self.root.join(rel))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn record_file(&self) -> RecordFile {
        RecordFile::unlocked(&self.state)
    }

    fn record(&self) -> Record {
        self.record_file().load().unwrap()
    }

    fn entry(&self, path: &str) -> Entry {
        let path = NotePath::parse(path).unwrap();
        self.record().entry(&path).expect("recorded").clone()
    }

    fn why(&self, path: &str) -> Why {
        match self.entry(path) {
            Entry::Stopped { why, .. } => why,
            clean @ Entry::Clean { .. } => panic!("not stopped: {clean:?}"),
        }
    }

    /// The version `watch` holds as the base of a clean `path`.
    fn base(&self, path: &str) -> i64 {
        match self.entry(path) {
            Entry::Clean { base, .. } => base.version,
            stopped @ Entry::Stopped { .. } => panic!("stopped: {stopped:?}"),
        }
    }

    /// Record `rel`, as it is now, as held since a look at `at`, whatever
    /// its body: what an earlier check can leave behind.
    fn hold(&self, rel: &str, base: Option<Base>, at: Timestamp) {
        let mut record = self.record();
        let sent = record.sent.get_or_insert_with(|| SpaceRecord {
            space: space(1),
            paths: BTreeMap::new(),
        });
        let stat = stat_of(&std::fs::metadata(self.root.join(rel)).unwrap()).unwrap();
        let entry = Entry::Stopped {
            base,
            stat,
            why: Why::Held {
                kind: SecretKind::PrivateKey,
            },
            checked_at: at,
        };
        sent.paths.insert(NotePath::parse(rel).unwrap(), entry);
        RecordFile::save(self.record_file().path(), &record.encode().unwrap()).unwrap();
    }

    /// One round against `target`, from the record on disk.
    async fn round_on(
        &self,
        target: &MemoryTarget,
        now: Timestamp,
        dry_run: bool,
    ) -> (RoundEnd, String) {
        let file = self.record_file();
        let mut refused = self.refused.lock().await;
        let mut memory = Memory {
            record: file.load().unwrap(),
            refused: std::mem::take(&mut *refused),
        };
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let mut out = Vec::new();
        let end = round(
            &ctx(&self.root, dry_run, Duration::from_secs(60)),
            &mut memory,
            &file,
            target,
            now,
            &stop,
            &mut out,
        )
        .await
        .unwrap();
        *refused = memory.refused;
        (end, String::from_utf8(out).unwrap())
    }

    async fn round(&self, now: Timestamp) {
        let target = MemoryTarget::new(self.repo.clone(), 1);
        let (end, _) = self.round_on(&target, now, false).await;
        assert!(matches!(end, RoundEnd::Done), "{end:?}");
    }

    async fn body(&self, path: &str) -> String {
        self.notes.get(path).await.unwrap().body
    }

    fn settings(&self, once: bool) -> Settings {
        Settings {
            ctx: ctx(&self.root, false, Duration::ZERO),
            interval: Duration::from_millis(20),
            once,
            state_dir: self.state.clone(),
        }
    }
}

impl Counting {
    /// The store without the counting, for what the test itself does to notes.
    fn inner_handle(self: &Arc<Self>) -> Uncounted {
        Uncounted(self.clone())
    }
}

/// [`Counting`]'s store, reached without being counted.
struct Uncounted(Arc<Counting>);

#[async_trait]
impl NoteRepo for Uncounted {
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
        self.0.inner.get(path).await
    }

    async fn get_view(
        &self,
        path: &NotePath,
        excerpt: &Excerpt,
    ) -> Result<Option<NoteView>, CoreError> {
        self.0.inner.get_view(path, excerpt).await
    }

    async fn put(
        &self,
        path: &NotePath,
        body: &str,
        expected: Option<i64>,
        by: &str,
    ) -> Result<PutResult, CoreError> {
        self.0.inner.put(path, body, expected, by).await
    }

    async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError> {
        self.0.inner.append(path, text, by).await
    }

    async fn delete(&self, path: &NotePath, expected: i64, by: &str) -> Result<Note, CoreError> {
        self.0.inner.delete(path, expected, by).await
    }

    async fn list(
        &self,
        prefix: &str,
        filters: &[Filter],
        page: &Page,
        probe: Option<&PrefixProbe>,
    ) -> Result<Listing, CoreError> {
        self.0.inner.list(prefix, filters, page, probe).await
    }

    async fn search(
        &self,
        text: &str,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<SearchHit>, CoreError> {
        self.0.inner.search(text, prefix, page).await
    }

    async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError> {
        self.0.inner.history(path, limit).await
    }

    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError> {
        self.0.inner.history_meta(path, limit).await
    }

    async fn dump(
        &self,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<notelet_core::DumpEntry>, CoreError> {
        self.0.inner.dump(prefix, page).await
    }
}

// --- one file ---------------------------------------------------------------

#[tokio::test]
async fn an_unsettled_file_waits_and_a_settled_one_is_sent() {
    let f = Fixture::new("settle");
    f.write("docs/a.md", "one\n");
    // its ctime is this moment
    f.round(Timestamp::now()).await;
    assert_eq!(f.repo.calls(), (0, 0, 0));
    assert!(f.record().sent.unwrap().paths.is_empty());

    f.round(later(0)).await;
    assert_eq!(f.repo.puts(), 1);
    assert_eq!(f.body("docs/a.md").await, "one\n");
    assert_eq!(f.base("docs/a.md"), 1);

    f.write("docs/a.md", "two\n");
    f.round(later(1)).await;
    assert_eq!(f.repo.puts(), 2);
    assert_eq!(f.base("docs/a.md"), 2);
    assert_eq!(f.body("docs/a.md").await, "two\n");
}

#[tokio::test]
async fn an_unchanged_stat_calls_nothing_and_an_unchanged_body_is_not_put() {
    let f = Fixture::new("same");
    f.write("docs/a.md", "one\n");
    f.round(later(0)).await;
    let calls = f.repo.calls();
    f.round(later(1)).await;
    assert_eq!(f.repo.calls(), calls);

    let first = f.entry("docs/a.md");
    f.touch("docs/a.md");
    f.round(later(2)).await;
    assert_eq!(f.repo.calls(), calls, "a touch is not put");
    let touched = f.entry("docs/a.md");
    assert_ne!(first, touched, "the stat is recorded anew");

    f.write("docs/a.md", "one\n");
    f.round(later(3)).await;
    assert_eq!(
        f.repo.calls(),
        calls,
        "the same body written again is not put"
    );
    assert_ne!(touched, f.entry("docs/a.md"));
}

#[test]
fn a_file_that_is_not_that_of_the_stat_is_left_to_a_later_round() {
    let f = Fixture::new("stat");
    f.write("docs/a.md", "one\n");
    let stat = stat_of(&std::fs::metadata(f.root.join("docs/a.md")).unwrap()).unwrap();
    assert!(matches!(
        read_stable(&f.root, "docs/a.md", stat),
        Read::Body(b) if b == "one\n"
    ));
    let before = Stat {
        size: stat.size + 1,
        ..stat
    };
    assert!(matches!(
        read_stable(&f.root, "docs/a.md", before),
        Read::Changed
    ));
}

#[test]
fn a_file_that_changes_while_it_is_read_is_left_to_a_later_round() {
    let f = Fixture::new("during");
    f.write("docs/a.md", "one\n");
    let stat = stat_of(&std::fs::metadata(f.root.join("docs/a.md")).unwrap()).unwrap();
    let read = read_between(&f.root, "docs/a.md", stat, |files| {
        let body = files.try_read_body("docs/a.md");
        f.write("docs/a.md", "three\n");
        body
    });
    assert!(matches!(read, Read::Changed), "{read:?}");
}

#[test]
fn an_mtime_ahead_of_the_clock_does_not_hold_a_file_back() {
    let now = Timestamp::now();
    let now_ns = i64::try_from(now.as_nanosecond()).unwrap();
    let hour = 3_600_000_000_000;
    let stat = |changed_ns| Stat {
        modified_ns: now_ns + hour,
        changed_ns,
        size: 1,
    };
    let settle = Duration::from_secs(60);
    assert_eq!(
        before_read(None, stat(now_ns - hour), now, settle),
        BeforeRead::Read
    );
    assert_eq!(
        before_read(None, stat(now_ns - 1), now, settle),
        BeforeRead::Wait
    );
}

#[tokio::test]
async fn a_stopped_file_that_changes_is_sent_from_the_base_it_had() {
    let f = Fixture::new("resumed");
    f.write("docs/a.md", "one\n");
    f.round(later(0)).await;
    let key = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    f.write("docs/a.md", &format!("one\n{key}\n"));
    f.round(later(1)).await;
    assert_eq!(
        f.why("docs/a.md"),
        Why::Held {
            kind: SecretKind::PrivateKey
        }
    );

    // before the stopped file is due for a look
    f.write("docs/a.md", "two\n");
    f.round(later(2)).await;
    assert_eq!((f.repo.puts(), f.base("docs/a.md")), (2, 2));
    assert_eq!(f.body("docs/a.md").await, "two\n");
}

#[tokio::test]
async fn a_conflict_file_without_its_first_header_is_not_sent() {
    let f = Fixture::new("headerless");
    f.write("docs/a.md", "1\n");
    f.round(later(0)).await;
    for version in 1..9 {
        f.notes
            .put(
                "docs/a.md",
                &format!("{}\n", version + 1),
                Some(version),
                "t",
            )
            .await
            .unwrap();
    }
    let marked = Marked {
        ours: "mine\n".into(),
        base: Some((1, "1\n".into())),
        theirs: (9, "9\n".into()),
    }
    .render();
    let (_, headerless) = marked.split_once('\n').unwrap();
    f.write("docs/a.md", headerless);
    let puts = f.repo.puts();
    f.round(later(1)).await;
    assert_eq!(f.repo.puts(), puts);
    assert_eq!(f.why("docs/a.md"), Why::Conflict(Conflict::Unresolved));
    assert_eq!(f.body("docs/a.md").await, "9\n");
}

// --- sending ----------------------------------------------------------------

#[tokio::test]
async fn without_a_base_a_note_with_the_same_body_is_adopted() {
    let f = Fixture::new("adopt");
    // never replaced, so no history: the create loses
    f.notes.put("docs/a.md", "one\n", None, "t").await.unwrap();
    // replaced once, so a history: no put is tried
    f.notes.put("docs/b.md", "old\n", None, "t").await.unwrap();
    f.notes
        .put("docs/b.md", "two\n", Some(1), "t")
        .await
        .unwrap();
    f.write("docs/a.md", "one\n");
    f.write("docs/b.md", "two\n");
    f.round(later(0)).await;
    assert_eq!(f.repo.puts(), 1, "only the create of a.md was tried");
    assert_eq!(f.base("docs/a.md"), 1);
    assert_eq!(f.base("docs/b.md"), 2);
}

#[tokio::test]
async fn a_note_with_another_body_is_a_conflict_and_is_not_overwritten() {
    let f = Fixture::new("diverged");
    f.notes
        .put("docs/a.md", "theirs\n", None, "t")
        .await
        .unwrap();
    f.write("docs/a.md", "ours\n");
    f.write("docs/b.md", "one\n");
    f.round(later(0)).await;
    assert_eq!(
        f.why("docs/a.md"),
        Why::Conflict(Conflict::Diverged { version: 1 })
    );
    assert_eq!(f.body("docs/a.md").await, "theirs\n");

    // with a base: someone else wrote since the last send
    f.notes
        .put("docs/b.md", "theirs\n", Some(1), "t")
        .await
        .unwrap();
    f.write("docs/b.md", "ours\n");
    f.round(later(1)).await;
    assert_eq!(
        f.why("docs/b.md"),
        Why::Conflict(Conflict::Diverged { version: 2 })
    );
    assert_eq!(f.body("docs/b.md").await, "theirs\n");
}

#[tokio::test]
async fn a_deleted_note_is_not_created_again() {
    let f = Fixture::new("deleted");
    f.write("docs/a.md", "one\n");
    f.round(later(0)).await;
    f.notes.delete("docs/a.md", 1, "t").await.unwrap();

    // with a base the put finds no note
    f.write("docs/a.md", "two\n");
    f.round(later(1)).await;
    assert_eq!(f.why("docs/a.md"), Why::Conflict(Conflict::Deleted));
    assert!(f.notes.get("docs/a.md").await.is_err());

    // and without the record, the history keeps it from being put
    std::fs::remove_file(f.record_file().path()).unwrap();
    let puts = f.repo.puts();
    f.round(later(2)).await;
    assert_eq!(f.repo.puts(), puts);
    assert_eq!(f.why("docs/a.md"), Why::Conflict(Conflict::Deleted));
    assert!(f.notes.get("docs/a.md").await.is_err());
}

#[test]
fn reconcile_adopts_the_same_body_only() {
    let note = Note {
        path: NotePath::parse("docs/a.md").unwrap(),
        body: "one\n".into(),
        version: 4,
        updated_at: Timestamp::now(),
        updated_by: "t".into(),
    };
    assert_eq!(
        reconcile("one\n", Some(&note)),
        Reconciled::Adopt { version: 4 }
    );
    assert_eq!(
        reconcile("two\n", Some(&note)),
        Reconciled::Conflict(Conflict::Diverged { version: 4 })
    );
    assert_eq!(
        reconcile("one\n", None),
        Reconciled::Conflict(Conflict::Deleted)
    );
}

#[tokio::test]
async fn a_hand_put_is_adopted_at_the_next_look() {
    let f = Fixture::new("review");
    f.notes
        .put("docs/a.md", "theirs\n", None, "t")
        .await
        .unwrap();
    f.write("docs/a.md", "ours\n");
    f.round(later(0)).await;
    let calls = f.repo.calls();
    // the agent resolves it by putting the file's body
    f.notes
        .put("docs/a.md", "ours\n", Some(1), "t")
        .await
        .unwrap();
    f.round(later(1)).await;
    assert_eq!(f.repo.calls(), calls, "not looked at again yet");
    f.round(later(11)).await;
    assert_eq!(f.repo.puts(), calls.0, "the look sends nothing");
    assert_eq!(f.base("docs/a.md"), 2);
}

/// Put `body` to `path` and write its file, as `note_put` does on a path of
/// `NOTELET_WRITE_FILES`.
async fn put_and_write(f: &Fixture, writes: &WriteFiles, body: &str, expected: Option<i64>) {
    let path = "docs/a.md";
    let before = writes.before_put(&f.notes, path, expected).await;
    let put = f.notes.put(path, body, expected, "t").await.unwrap();
    writes
        .after_put(&f.notes, before, path, body, put.version)
        .await;
}

#[tokio::test]
async fn a_path_that_is_also_written_by_a_put_gets_no_second_version_and_no_conflict() {
    let f = Fixture::new("write-files");
    let writes = WriteFiles::new(
        FileRoot::new(f.root.clone()),
        Patterns::parse("docs/*").unwrap().unwrap(),
    );
    put_and_write(&f, &writes, "one\n", None).await;
    f.round(later(0)).await;
    assert_eq!(f.base("docs/a.md"), 1);
    put_and_write(&f, &writes, "two\n", Some(1)).await;
    f.round(later(1)).await;
    assert_eq!(f.base("docs/a.md"), 2);
    assert_eq!(f.notes.get("docs/a.md").await.unwrap().version, 2);

    // another client writes between our write and the round
    put_and_write(&f, &writes, "three\n", Some(2)).await;
    f.notes
        .put("docs/a.md", "theirs\n", Some(3), "other")
        .await
        .unwrap();
    f.round(later(2)).await;
    assert!(matches!(f.why("docs/a.md"), Why::Conflict(_)));
    // the next put brings the file to the note, and the look adopts it
    put_and_write(&f, &writes, "five\n", Some(4)).await;
    assert_eq!(f.body("docs/a.md").await, "five\n");
    f.round(later(3)).await;
    assert_eq!(f.base("docs/a.md"), 5);
    assert_eq!(f.notes.get("docs/a.md").await.unwrap().version, 5);
}

#[test]
fn a_look_sends_only_what_is_held_no_longer() {
    let held = Why::Held {
        kind: SecretKind::ApiKey,
    };
    assert_eq!(on_review(held, None), OnReview::Send);
    assert_eq!(on_review(held, Some(SecretKind::ApiKey)), OnReview::Compare);
    for conflict in [
        Conflict::Unresolved,
        Conflict::Diverged { version: 1 },
        Conflict::Deleted,
    ] {
        assert_eq!(
            on_review(Why::Conflict(conflict), None),
            OnReview::Compare,
            "{conflict}"
        );
    }
}

#[tokio::test]
async fn a_held_file_the_check_lets_through_is_sent_once_at_the_next_look() {
    let f = Fixture::new("released");
    f.write("docs/a.md", "one\n");
    f.hold("docs/a.md", None, later(0));
    f.round(later(9)).await;
    assert_eq!(f.repo.calls(), (0, 0, 0), "not looked at again yet");

    let target = MemoryTarget::new(f.repo.clone(), 1);
    let (_, out) = f.round_on(&target, later(10), true).await;
    assert!(out.contains("create docs/a.md"), "{out}");
    assert_eq!(f.repo.puts(), 0, "a dry run puts nothing");

    f.round(later(10)).await;
    assert_eq!(f.repo.puts(), 1);
    assert_eq!(f.body("docs/a.md").await, "one\n");
    assert_eq!(f.base("docs/a.md"), 1);

    f.round(later(21)).await;
    assert_eq!(f.repo.puts(), 1, "sent once");
}

#[tokio::test]
async fn a_held_file_that_is_let_through_replaces_the_version_of_its_base() {
    let f = Fixture::new("released-base");
    f.write("docs/a.md", "one\n");
    f.round(later(0)).await;
    let Entry::Clean { base, .. } = f.entry("docs/a.md") else {
        panic!("not clean");
    };
    f.write("docs/a.md", "two\n");
    f.hold("docs/a.md", Some(base), later(1));
    f.round(later(11)).await;
    assert_eq!((f.repo.puts(), f.base("docs/a.md")), (2, 2));
    assert_eq!(f.body("docs/a.md").await, "two\n");
}

#[tokio::test]
async fn a_held_file_that_still_holds_a_secret_is_sent_at_no_look() {
    let f = Fixture::new("still-held");
    let key = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    f.write("docs/a.md", &format!("{key}\n"));
    for minutes in [0, 11, 22, 33] {
        f.round(later(minutes)).await;
    }
    assert_eq!(f.repo.puts(), 0);
    assert_eq!(
        f.why("docs/a.md"),
        Why::Held {
            kind: SecretKind::PrivateKey
        }
    );
}

#[tokio::test]
async fn a_dry_run_reads_the_note_where_the_record_has_a_base() {
    let f = Fixture::new("foresee");
    f.write("docs/a.md", "one\n");
    f.round(later(0)).await;
    f.write("docs/a.md", "two\n");
    let target = MemoryTarget::new(f.repo.clone(), 1);
    let (_, out) = f.round_on(&target, later(1), true).await;
    assert!(out.contains("replace docs/a.md (expected v1)"), "{out}");

    f.notes
        .put("docs/a.md", "theirs\n", Some(1), "t")
        .await
        .unwrap();
    let (_, out) = f.round_on(&target, later(1), true).await;
    assert!(
        out.contains("conflict docs/a.md: the note differs (v2)"),
        "{out}"
    );

    f.notes.delete("docs/a.md", 2, "t").await.unwrap();
    let (_, out) = f.round_on(&target, later(1), true).await;
    assert!(
        out.contains("conflict docs/a.md: the note was deleted"),
        "{out}"
    );
    assert_eq!(f.repo.puts(), 1, "a dry run puts nothing");
}

#[tokio::test]
async fn a_file_the_remote_refuses_is_not_sent_again_until_it_changes_or_rests() {
    let f = Fixture::new("refused");
    f.write("docs/a.md", "one\n");
    f.repo.refuse(Some("docs/a.md"));
    let failed = || f.record().last.unwrap().tally.failures.total();

    f.round(later(0)).await;
    assert_eq!((f.repo.puts(), failed()), (1, 1));
    f.round(later(1)).await;
    assert_eq!((f.repo.puts(), failed()), (1, 1), "not sent, still failed");
    f.round(later(11)).await;
    assert_eq!((f.repo.puts(), failed()), (2, 1), "sent again once rested");

    f.write("docs/a.md", "two\n");
    f.round(later(12)).await;
    assert_eq!(f.repo.puts(), 3, "sent at once when it changes");

    f.repo.refuse(None);
    f.round(later(23)).await;
    assert_eq!((f.repo.puts(), failed()), (4, 0));
    assert_eq!(f.base("docs/a.md"), 1);
}

// --- secrets ----------------------------------------------------------------

#[tokio::test]
async fn a_held_value_is_in_no_record_and_no_output() {
    let f = Fixture::new("held");
    let value = ["a1B2c3".repeat(3), "d4E5f6".repeat(3)].concat();
    let token = format!("{}{value}", ["gh", "p_"].concat());
    f.write("docs/a.md", &format!("token: {token}\n"));

    let target = MemoryTarget::new(f.repo.clone(), 1);
    let (_, dry) = f.round_on(&target, later(0), true).await;
    assert!(dry.contains("held docs/a.md: GitHub token"), "{dry}");
    assert!(!dry.contains(&value), "{dry}");
    assert!(!f.record_file().path().exists(), "a dry run writes nothing");

    f.round(later(0)).await;
    // also at the later look, and in the dry run over the record
    f.round(later(11)).await;
    let (_, dry) = f.round_on(&target, later(12), true).await;
    assert!(!dry.contains(&value), "{dry}");
    let record = std::fs::read_to_string(f.record_file().path()).unwrap();
    assert!(!record.contains(&value), "{record}");
    assert_eq!(f.repo.puts(), 0);
    assert_eq!(
        f.why("docs/a.md"),
        Why::Held {
            kind: SecretKind::GithubToken
        }
    );
}

#[test]
fn each_shape_of_secret_is_found() {
    let mixed = "a1B2".repeat(10);
    let samples = [
        (
            ["-----BEGIN ", "PRIVATE KEY-----"].concat(),
            SecretKind::PrivateKey,
        ),
        (
            format!("{}{mixed}", ["gh", "o_"].concat()),
            SecretKind::GithubToken,
        ),
        (
            format!("{}{}", ["AK", "IA"].concat(), "Q7".repeat(8)),
            SecretKind::AwsAccessKeyId,
        ),
        (
            format!("{}{mixed}", ["xo", "xb-"].concat()),
            SecretKind::SlackToken,
        ),
        (
            format!("{}{mixed}", ["s", "k-"].concat()),
            SecretKind::ApiKey,
        ),
        // lower-case hex, and a key with named parts before the random one
        (
            format!("{}{}", ["s", "k-"].concat(), "0a1b2c3d".repeat(4)),
            SecretKind::ApiKey,
        ),
        (
            format!("{}proj-{mixed}_x-y", ["s", "k-"].concat()),
            SecretKind::ApiKey,
        ),
        (
            format!("{}{}", ["nl", "t_"].concat(), "0f".repeat(32)),
            SecretKind::NoteletToken,
        ),
        (
            format!("{}1-{mixed}", ["xa", "pp-"].concat()),
            SecretKind::SlackToken,
        ),
        (
            ["postgres:", "//user:pw", "@example.invalid/db"].concat(),
            SecretKind::UrlPassword,
        ),
    ];
    for (sample, kind) in samples {
        assert_eq!(find_secret(&format!("x = {sample}\n")), Some(kind));
    }
    for plain in [
        "https://example.invalid/a@b",
        "git@example.invalid:x/y.git",
        "postgres://user@example.invalid/db",
        "a task-list and a risk-based-approach-to-the-whole-thing",
        "sk-based-approach-to-the-whole-thing-of-2027",
        "an nlt_ token is 64 hex digits, not nlt_0f0f",
        "the public key of the pair",
    ] {
        assert_eq!(find_secret(plain), None, "{plain}");
    }
    let no_digit = format!("{}{}", ["s", "k-"].concat(), "a".repeat(24));
    assert_eq!(find_secret(&no_digit), None);
}

#[test]
fn a_private_key_is_told_by_the_whole_marker_that_opens_it() {
    let dashes = "-".repeat(5);
    let marker = |label: &str| format!("{dashes}BEGIN {label}{dashes}");
    let private = marker(&["PRIVATE", " KEY"].concat());
    let held = [
        private.clone(),
        marker(&["RSA PRIVATE", " KEY"].concat()),
        marker(&["EC PRIVATE", " KEY"].concat()),
        marker(&["OPENSSH PRIVATE", " KEY"].concat()),
        marker(&["ENCRYPTED PRIVATE", " KEY"].concat()),
        marker(&["PGP PRIVATE", " KEY BLOCK"].concat()),
        // a word of the label may hold digits
        marker(&["X25519 PRIVATE", " KEY"].concat()),
        format!("  key: \"{private}\""),
        // one line, with `\n` as two characters
        format!("{private}\\nAAAA\\n"),
        format!("{} {private}", marker("CERTIFICATE")),
    ];
    for sample in held {
        assert_eq!(
            find_secret(&sample),
            Some(SecretKind::PrivateKey),
            "{sample}"
        );
    }
    let unclosed = format!("{dashes}BEGIN {}", ["PRIVATE", " KEY"].concat());
    let plain = [
        // a pattern with other characters where the label is
        marker(&["[A-Z ]*PRIVATE", " KEY"].concat()),
        // no five dashes at once after the label
        unclosed.clone(),
        format!("{unclosed} and later {dashes}"),
        // `PRIVATE KEY` as the end of another word
        marker(&["XPRIVATE", " KEY"].concat()),
        "a PRIVATE KEY is kept out of notes".to_string(),
        marker("PUBLIC KEY"),
        marker("RSA PUBLIC KEY"),
        marker("CERTIFICATE"),
    ];
    for sample in plain {
        assert_eq!(find_secret(&sample), None, "{sample}");
    }
}

#[test]
fn a_url_password_is_held_unless_its_host_is_loopback() {
    let url = |host: &str| ["postgres:", "//user:pw", "@", host, "/db"].concat();
    for sent in [
        "localhost",
        "LocalHost:5432",
        "127.0.0.1",
        "127.0.0.1:5432",
        "127.255.0.9",
        "[::1]",
        "[::1]:5432",
    ] {
        assert_eq!(find_secret(&url(sent)), None, "{sent}");
    }
    for held in [
        "localhost.example.com",
        "127.0.0.1.example.com",
        "example-localhost:5432",
        "128.0.0.1",
        "[::2]",
        "[::1].example.com",
        "localhost:5432,db.example.invalid:5432",
        "db.example.invalid",
    ] {
        assert_eq!(
            find_secret(&url(held)),
            Some(SecretKind::UrlPassword),
            "{held}"
        );
    }
    let both = format!("{}\n{}\n", url("localhost"), url("db.example.invalid"));
    assert_eq!(find_secret(&both), Some(SecretKind::UrlPassword));
}

// --- the walk ---------------------------------------------------------------

#[test]
fn patterns_say_where_to_descend_and_what_is_a_target() {
    let select = Select::parse(&["notes/*/drafts/d-*".into()], &["MD".into()]).unwrap();
    assert_eq!(select.judge(&["notes"], true), Verdict::Descend);
    assert_eq!(
        select.judge(&["notes", "x", "drafts"], true),
        Verdict::Descend
    );
    assert_eq!(select.judge(&["notes", "x", "out"], true), Verdict::Outside);
    assert_eq!(
        select.judge(&["notes", "x", "drafts", "d-1"], true),
        Verdict::Outside,
        "nothing deeper than the pattern is read"
    );
    assert_eq!(
        select.judge(&["notes", "x", "drafts", "d-1.Md"], false),
        Verdict::Target
    );
    for other in ["d-1.txt", "e-1.md", "d-1md"] {
        assert_eq!(
            select.judge(&["notes", "x", "drafts", other], false),
            Verdict::Outside,
            "{other}"
        );
    }
    for bad in ["", "/a", "a//b", "a/", "./a", "a/..", "a/**", "a?", "a[1]"] {
        assert!(
            Select::parse(&[bad.into()], &["md".into()]).is_err(),
            "{bad:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn nothing_deeper_than_the_patterns_is_read() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("depth");
    let deep = f.root.join("docs/deep");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::set_permissions(&deep, std::fs::Permissions::from_mode(0o000)).unwrap();
    f.write("docs/a.md", "one\n");
    f.round(later(0)).await;
    std::fs::set_permissions(&deep, std::fs::Permissions::from_mode(0o700)).unwrap();
    let tally = f.record().last.unwrap().tally;
    assert_eq!((tally.created, tally.failures.total()), (1, 0));
}

#[cfg(unix)]
#[tokio::test]
async fn what_is_left_out_is_counted_by_reason_and_not_sent() {
    let f = Fixture::new("left-out");
    f.write("docs/.hidden.md", "one\n");
    // its target is outside the patterns: only following the link would send it
    f.write("elsewhere.md", "one\n");
    std::os::unix::fs::symlink(f.root.join("elsewhere.md"), f.root.join("docs/link.md")).unwrap();
    f.write("docs/big.md", &"a".repeat(262_145));
    std::fs::write(f.root.join("docs/bin.md"), [0xff, 0xfe, b'\n']).unwrap();
    f.touch("docs/bin.md");
    f.write("docs/a b.md", "one\n");
    f.write("docs/nul.md", "one\0two\n");
    f.round(later(0)).await;

    assert_eq!(f.repo.puts(), 0);
    let tally = f.record().last.unwrap().tally;
    let reasons = [
        Skip::Hidden,
        Skip::Symlink,
        Skip::TooLarge,
        Skip::NotUtf8,
        Skip::Nul,
        Skip::BadName,
    ];
    let once_each: BTreeMap<Skip, u64> = reasons.map(|why| (why, 1)).into();
    assert_eq!(tally.skipped, once_each);
    assert_eq!(tally.failures.total(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn a_directory_that_cannot_be_read_is_failed() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("locked");
    let docs = f.root.join("docs");
    f.write("docs/a.md", "one\n");
    std::fs::set_permissions(&docs, std::fs::Permissions::from_mode(0o000)).unwrap();
    // a privileged user reads it all the same: nothing to check then
    let privileged = std::fs::read_dir(&docs).is_ok();
    if !privileged {
        f.round(later(0)).await;
    }
    std::fs::set_permissions(&docs, std::fs::Permissions::from_mode(0o700)).unwrap();
    if privileged {
        return;
    }
    assert_eq!(f.repo.puts(), 0);
    let failures = f.record().last.unwrap().tally.failures;
    assert_eq!(failures.total(), 1);
    assert_eq!(failures.listed()[0].path, "docs");
}

// --- what failed ------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn what_cannot_be_read_is_listed_by_path() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("locked-order");
    // made neither in the order of their names nor in the reverse of it
    let names = ["c", "h", "a", "f", "b", "g", "d", "e"];
    let dirs = names.map(|name| f.root.join("docs").join(name));
    let mode = |mode| {
        for dir in &dirs {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    for dir in &dirs {
        std::fs::create_dir_all(dir).unwrap();
    }
    mode(0o000);
    // a privileged user reads them all the same: nothing to check then
    let privileged = std::fs::read_dir(&dirs[0]).is_ok();
    if !privileged {
        let mut settings = f.settings(true);
        settings.ctx.select = Select::parse(&["docs/*/*".into()], &["md".into()]).unwrap();
        let (_tx, stop) = tokio::sync::watch::channel(false);
        run(settings, &f.repo, stop, &mut Vec::new()).await.unwrap();
    }
    mode(0o700);
    if privileged {
        return;
    }
    let failures = f.record().last.unwrap().tally.failures;
    let listed: Vec<&str> = failures
        .listed()
        .iter()
        .map(|failure| failure.path.as_str())
        .collect();
    let sorted = ["a", "b", "c", "d", "e", "f", "g", "h"].map(|name| format!("docs/{name}"));
    assert_eq!(listed, sorted);
}

#[tokio::test]
async fn what_failed_is_recorded_by_path_with_its_reason() {
    let f = Fixture::new("listed");
    f.write("docs/a.md", "one\n");
    f.repo.refuse(Some("docs/a.md"));
    let listed = || f.record().last.unwrap().tally.failures.listed().to_vec();

    f.round(later(0)).await;
    let first = listed();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].path, "docs/a.md");
    assert!(first[0].reason.contains("refused"), "{first:?}");

    // held back: not sent, and still named with the same reason
    f.round(later(1)).await;
    assert_eq!(f.repo.puts(), 1);
    assert_eq!(listed(), first);

    // sent again once rested, and refused again
    f.round(later(11)).await;
    assert_eq!(f.repo.puts(), 2);
    assert_eq!(listed(), first);
}

#[test]
fn failures_beyond_the_listed_ones_are_counted() {
    let mut failures = Failures::default();
    for n in 0..LISTED_FAILURES + 3 {
        failures.push(&format!("docs/{n}.md"), "down");
    }
    assert_eq!(failures.listed().len(), LISTED_FAILURES);
    assert_eq!(failures.unlisted(), 3);
    assert_eq!(failures.total(), 103);
}

#[test]
fn a_record_written_by_0_12_0_is_read_with_its_states_and_numbers() {
    let f = Fixture::new("record-0-12");
    let old = concat!(
        r#"{"format":1,"space":{"id":1,"name":"alpha"},"paths":{"#,
        r#""docs/a.md":{"state":"clean","base":{"version":3,"hash":"00"},"#,
        r#""stat":{"modified_ns":1,"changed_ns":2,"size":3}},"#,
        r#""docs/b.md":{"state":"stopped","base":null,"#,
        r#""stat":{"modified_ns":4,"changed_ns":5,"size":6},"#,
        r#""why":{"kind":"held","secret":"github_token"},"#,
        r#""checked_at":"2027-01-01T00:00:00Z"}},"#,
        r#""last_round":{"at":"2027-01-01T00:00:00Z","created":1,"replaced":2,"#,
        r#""adopted":0,"skipped":{"not_utf8":4},"failed":2,"space_changed":false}}"#
    );
    std::fs::write(f.record_file().path(), old).unwrap();

    let record = f.record();
    assert_eq!(f.base("docs/a.md"), 3);
    assert_eq!(
        f.why("docs/b.md"),
        Why::Held {
            kind: SecretKind::GithubToken
        }
    );
    let tally = record.last.clone().unwrap().tally;
    assert_eq!((tally.created, tally.replaced), (1, 2));
    assert_eq!(tally.skipped, BTreeMap::from([(Skip::NotUtf8, 4)]));
    assert!(tally.failures.listed().is_empty());
    assert_eq!(tally.failures.unlisted(), 2);
    assert_eq!(tally.failures.total(), 2);

    // and what this build writes of it reads back the same
    RecordFile::save(f.record_file().path(), &record.encode().unwrap()).unwrap();
    assert_eq!(f.record(), record);
}

#[test]
fn the_times_of_a_record_written_by_0_13_are_read() {
    let f = Fixture::new("record-0-13");
    // the fraction as 0.13 wrote it (0, 3, 6 or 9 digits, `Z`), and `+00:00`
    let stopped = |path: &str, checked_at: &str| {
        format!(
            r#""{path}":{{"state":"stopped","base":null,"stat":{{"modified_ns":0,"changed_ns":0,"size":0}},"why":{{"kind":"unresolved"}},"checked_at":"{checked_at}"}}"#
        )
    };
    let paths = [
        stopped("docs/0.md", "2026-01-02T03:04:05Z"),
        stopped("docs/3.md", "2026-01-02T03:04:05.120Z"),
        stopped("docs/6.md", "2026-01-02T03:04:05.123400Z"),
        stopped("docs/9.md", "2026-01-02T03:04:05.123456789+00:00"),
    ]
    .join(",");
    let old = format!(
        r#"{{"format":1,"space":{{"id":1,"name":"alpha"}},"paths":{{{paths}}},"last_round":{{"at":"2026-01-02T03:04:05.123456789Z","created":0,"replaced":0,"adopted":0,"skipped":{{}},"failed":0,"space_changed":false}}}}"#
    );
    std::fs::write(f.record_file().path(), old).unwrap();

    let record = f.record();
    let at = |nanos| Timestamp::constant(1_767_323_045, nanos);
    for (path, nanos) in [
        ("docs/0.md", 0),
        ("docs/3.md", 120_000_000),
        ("docs/6.md", 123_400_000),
        ("docs/9.md", 123_456_789),
    ] {
        let entry = record.entry(&NotePath::parse(path).unwrap());
        assert!(
            matches!(entry, Some(Entry::Stopped { checked_at, .. }) if *checked_at == at(nanos)),
            "{path}: {entry:?}"
        );
    }
    assert_eq!(record.last.unwrap().at, at(123_456_789));
}

// --- the record in time -----------------------------------------------------

#[tokio::test]
async fn the_record_is_written_during_a_long_round() {
    let f = Fixture::new("checkpoint");
    for n in 0..51 {
        f.write(&format!("docs/{n:02}.md"), "one\n");
    }
    *f.repo.watched.lock().unwrap() = Some(f.state.clone());
    f.round(later(0)).await;
    let seen = f.repo.recorded_at_put.lock().unwrap().clone();
    assert_eq!(seen.len(), 51);
    assert_eq!(
        seen[50], 50,
        "written after 50 sends, before the round ends"
    );
}

#[tokio::test]
async fn a_round_that_changes_nothing_writes_its_time_once_in_ten_minutes() {
    let f = Fixture::new("quiet");
    f.write("docs/a.md", "one\n");
    f.round(later(0)).await;
    let written = || f.record().last.unwrap().at;

    // the first quiet round: its tally is not that of the round before
    let quiet = later(1);
    f.round(quiet).await;
    assert_eq!(written(), quiet);
    f.round(quiet + SignedDuration::from_mins(1)).await;
    assert_eq!(written(), quiet, "nothing changed: not written");
    let due = quiet + SignedDuration::from_mins(10);
    f.round(due).await;
    assert_eq!(written(), due);
}

#[cfg(unix)]
#[test]
fn a_state_home_that_is_not_utf8_is_used_as_it_is() {
    use std::os::unix::ffi::OsStrExt;
    let xdg = OsStr::from_bytes(b"/state-\xff");
    let dir = state_dir(
        "http://example.invalid/mcp",
        Path::new("/root"),
        Some(xdg),
        None,
    )
    .unwrap();
    assert!(dir.starts_with(Path::new(xdg)), "{dir:?}");
}

// --- the space and the record -----------------------------------------------

#[tokio::test]
async fn in_another_space_nothing_is_sent() {
    let f = Fixture::new("space");
    f.write("docs/a.md", "one\n");
    f.round(later(0)).await;

    // the same path at the same version in the other space
    let other = Counting::new();
    let other_notes = NoteService::new(Arc::new(other.inner_handle()));
    other_notes
        .put("docs/a.md", "other\n", None, "t")
        .await
        .unwrap();
    f.write("docs/a.md", "two\n");
    let target = MemoryTarget::new(other.clone(), 2);
    let (end, _) = f.round_on(&target, later(1), false).await;
    assert!(matches!(end, RoundEnd::SpaceChanged), "{end:?}");
    assert_eq!(other.calls(), (0, 0, 0));
    let note = other_notes.get("docs/a.md").await.unwrap();
    assert_eq!((note.body.as_str(), note.version), ("other\n", 1));
    let record = f.record();
    assert_eq!(record.space(), Some(&space(1)));
    assert!(record.last.unwrap().tally.space_changed);
}

#[tokio::test]
async fn a_broken_record_stops_the_start_and_is_left_as_it_is() {
    let f = Fixture::new("broken");
    f.write("docs/a.md", "one\n");
    let path = f.record_file().path().to_path_buf();
    let paths_and_no_space = concat!(
        r#"{"format":1,"space":null,"paths":{"docs/a.md":{"state":"clean","#,
        r#""base":{"version":1,"hash":"00"},"#,
        r#""stat":{"modified_ns":0,"changed_ns":0,"size":0}}},"last_round":null}"#
    );
    for broken in [
        "not json",
        r#"{"format":2}"#,
        r#"{"format":1}"#,
        paths_and_no_space,
    ] {
        std::fs::write(&path, broken).unwrap();
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let result = run(f.settings(true), &f.repo, stop, &mut Vec::new()).await;
        assert!(result.is_err(), "{broken}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
    }
    assert_eq!(f.repo.puts(), 0);
}

// --- the process ------------------------------------------------------------

#[tokio::test]
async fn it_goes_on_when_the_remote_is_lost_and_back() {
    let f = Fixture::new("outage");
    let paths = ["docs/a.md", "docs/b.md", "docs/c.md"];
    for path in paths {
        f.write(path, "one\n");
    }
    f.repo.down_after.store(1, Ordering::SeqCst);
    let (tx, stop) = tokio::sync::watch::channel(false);
    let mut out = Vec::new();
    let driver = async {
        while !f.repo.is_down() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // some rounds without a remote
        tokio::time::sleep(Duration::from_millis(100)).await;
        f.repo.up();
        while f.repo.puts() < paths.len() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tx.send(true).unwrap();
    };
    let watching = run(f.settings(false), &f.repo, stop, &mut out);
    let (result, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(watching, driver)
    })
    .await
    .expect("the rest was not sent");
    result.unwrap();
    assert_eq!(f.repo.puts(), 3);
    for path in paths {
        assert_eq!(f.base(path), 1, "{path}");
    }
}

#[tokio::test]
async fn once_an_unreachable_remote_is_an_error() {
    let f = Fixture::new("once-down");
    f.write("docs/a.md", "one\n");
    f.write("docs/b.md", "one\n");
    let (_tx, stop) = tokio::sync::watch::channel(false);

    // not there at the connect
    f.repo.down_after.store(0, Ordering::SeqCst);
    let at_connect = run(f.settings(true), &f.repo, stop.clone(), &mut Vec::new()).await;
    assert!(at_connect.is_err(), "{at_connect:?}");

    // lost during the round
    f.repo.down_after.store(1, Ordering::SeqCst);
    let in_round = run(f.settings(true), &f.repo, stop, &mut Vec::new()).await;
    assert!(in_round.is_err(), "{in_round:?}");
    assert_eq!(f.repo.puts(), 1);
}

#[tokio::test]
async fn a_refused_token_ends_a_watch_that_would_go_on() {
    let bound = Bound::new(
        CurrentSpace::Known(space(1)),
        Actor::new("alice"),
        NoteService::new(Arc::new(MemoryNoteRepo::default())),
    );
    let access = Access::Tokens {
        resolver: Arc::new(Resolver::from_bound([(digest("throwaway-token"), bound)])),
        login: None,
    };
    let config = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        actor: "fallback".into(),
        file_root: None,
        write_files: None,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = crate::server::build_router(&access, &config);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let f = Fixture::new("refused-token");
    let connector = RemoteConnector {
        url: format!("http://{addr}/mcp"),
        token: Some("wrong".into()),
    };
    let (_tx, stop) = tokio::sync::watch::channel(false);
    let mut out = Vec::new();
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        run(f.settings(false), &connector, stop, &mut out),
    )
    .await
    .expect("it went on with a refused token");
    assert!(result.is_err(), "{result:?}");
}

#[tokio::test]
async fn a_held_lock_is_an_error_once_and_a_quiet_exit_otherwise() {
    let f = Fixture::new("lock");
    f.write("docs/a.md", "one\n");
    let _held = RecordFile::lock(&f.state).unwrap().expect("free");
    let (_tx, stop) = tokio::sync::watch::channel(false);
    let once = run(f.settings(true), &f.repo, stop.clone(), &mut Vec::new()).await;
    assert!(once.is_err());
    let again = run(f.settings(false), &f.repo, stop, &mut Vec::new()).await;
    assert!(again.is_ok(), "{again:?}");
    assert_eq!(f.repo.puts(), 0);
}
