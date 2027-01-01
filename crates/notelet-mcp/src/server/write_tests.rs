//! Tests of `NOTELET_WRITE_FILES` through the tools (see [`super`] and
//! [`crate::write_files`]).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use notelet_core::{
    CoreError, DumpEntry, Excerpt, Filter, Listing, MemoryNoteRepo, Note, NotePath, NoteRepo,
    NoteView, Page, PageOut, PrefixProbe, PutResult, Revision, RevisionMeta, SearchHit,
};
use serde_json::Value;

use super::*;
use crate::auth::{digest, testing, Actor, CurrentSpace, Resolver};
use crate::files::scratch;
use crate::local_cache::{Connected, LocalCache, Timing};

const P: &str = "docs/a.md";

/// Stops one read half way: the read has its answer, says that it reached the
/// gate, and waits to be released.
#[derive(Default)]
struct Gate {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

/// A memory store that counts the reads, can stop answering them and can hold
/// one at a gate. What is done to `inner` is another client's.
#[derive(Default)]
struct Counting {
    inner: MemoryNoteRepo,
    gets: AtomicUsize,
    metas: AtomicUsize,
    bodies: AtomicUsize,
    silent: AtomicBool,
    get_gate: Mutex<Option<Arc<Gate>>>,
    /// Another client deletes the note as soon as a put of it has landed.
    delete_after_put: AtomicBool,
}

impl Counting {
    /// gets, history metadata reads, history body reads since the last call.
    fn take(&self) -> (usize, usize, usize) {
        (
            self.gets.swap(0, Ordering::SeqCst),
            self.metas.swap(0, Ordering::SeqCst),
            self.bodies.swap(0, Ordering::SeqCst),
        )
    }

    async fn answer(&self) {
        if self.silent.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        tokio::task::yield_now().await;
    }

    /// Hold the next `get` after it has its answer.
    fn gate_get(&self) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        *self.get_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    /// Another client's put over whatever is there.
    async fn other(&self, body: &str) {
        let path = NotePath::parse(P).unwrap();
        let version = self.inner.get(&path).await.unwrap().map(|n| n.version);
        self.inner.put(&path, body, version, "other").await.unwrap();
    }
}

#[async_trait]
impl NoteRepo for Counting {
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.answer().await;
        let got = self.inner.get(path).await;
        let gate = self.get_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.release.notified().await;
        }
        got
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
        let done = self.inner.put(path, body, expected, by).await?;
        if self.delete_after_put.load(Ordering::SeqCst) {
            let note = self.inner.get(path).await?.expect("just put");
            self.inner.delete(path, note.version, "other").await?;
        }
        Ok(done)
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
        self.bodies.fetch_add(1, Ordering::SeqCst);
        self.answer().await;
        self.inner.history(path, limit).await
    }

    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError> {
        self.metas.fetch_add(1, Ordering::SeqCst);
        self.answer().await;
        self.inner.history_meta(path, limit).await
    }

    async fn dump(&self, prefix: &str, page: &Page) -> Result<PageOut<DumpEntry>, CoreError> {
        self.inner.dump(prefix, page).await
    }
}

fn patterns() -> Patterns {
    Patterns::parse("docs/*").unwrap().unwrap()
}

/// A local server over `repo` that writes the files of `docs/*`.
fn server(repo: Arc<dyn NoteRepo>, dir: &std::path::Path) -> NoteletMcp {
    server_within(repo, dir, write_files::READ_BUDGET)
}

/// [`server`] whose writes of a file have `budget` for their wait and reads.
fn server_within(repo: Arc<dyn NoteRepo>, dir: &std::path::Path, budget: Duration) -> NoteletMcp {
    let space = testing::bound("alpha", "test");
    let bound = Bound::new(
        space.space().clone(),
        Actor::new("test"),
        NoteService::new(repo),
    );
    let root = FileRoot::new(dir.to_path_buf());
    let writes = Arc::new(WriteFiles::new(root.clone(), patterns()).with_budget(budget));
    NoteletMcp::local(Binding::Fixed(bound), root).with_write_files(writes)
}

struct Fixture {
    s: NoteletMcp,
    repo: Arc<Counting>,
    dir: PathBuf,
}

fn fixture(name: &str) -> Fixture {
    fixture_within(name, write_files::READ_BUDGET)
}

fn fixture_within(name: &str, budget: Duration) -> Fixture {
    let dir = scratch(&format!("write-{name}"));
    let repo = Arc::new(Counting::default());
    let s = server_within(repo.clone(), &dir, budget);
    Fixture { s, repo, dir }
}

impl Fixture {
    fn file(&self) -> String {
        std::fs::read_to_string(self.dir.join(P)).unwrap()
    }

    fn write(&self, body: &str) {
        std::fs::create_dir_all(self.dir.join("docs")).unwrap();
        std::fs::write(self.dir.join(P), body).unwrap();
    }

    async fn note(&self) -> String {
        let path = NotePath::parse(P).unwrap();
        self.repo.inner.get(&path).await.unwrap().unwrap().body
    }
}

fn json_of(r: &CallToolResult) -> Value {
    let text: String = r
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect();
    assert_ne!(r.is_error, Some(true), "{text}");
    serde_json::from_str(&text).unwrap()
}

async fn put(s: &NoteletMcp, path: &str, body: &str, expected: Option<i64>) -> Value {
    let r = s
        .note_put(
            Parameters(PutParams {
                path: path.into(),
                body: Some(body.into()),
                from_file: None,
                expected_version: expected,
                on_conflict: None,
            }),
            Extensions::default(),
        )
        .await
        .unwrap();
    json_of(&r)
}

async fn append(s: &NoteletMcp, text: &str) -> Value {
    let r = s
        .note_append(
            Parameters(AppendParams {
                path: P.into(),
                text: text.into(),
            }),
            Extensions::default(),
        )
        .await
        .unwrap();
    json_of(&r)
}

#[tokio::test]
async fn a_put_writes_the_file_and_another_path_touches_none() {
    let f = fixture("basic");
    let w = put(&f.s, P, "one\n", None).await;
    assert_eq!(w["local_file"]["path"], P);
    assert_eq!(w["local_file"]["state"], "written");
    assert_eq!(w["local_file"]["version"], 1);
    assert_eq!(f.file(), "one\n");
    let again = put(&f.s, P, "one\n", Some(1)).await;
    assert_eq!(again["changed"], false);
    assert_eq!(again["local_file"]["state"], "unchanged");

    f.repo.take();
    std::fs::create_dir_all(f.dir.join("other")).unwrap();
    std::fs::write(f.dir.join("other/a.md"), "mine\n").unwrap();
    let w = put(&f.s, "other/a.md", "theirs\n", None).await;
    let w2 = put(&f.s, "other/a.md", "more\n", Some(1)).await;
    assert!(w.get("local_file").is_none(), "{w}");
    assert!(w2.get("local_file").is_none(), "{w2}");
    assert_eq!(f.repo.take(), (0, 0, 0));
    assert_eq!(
        std::fs::read_to_string(f.dir.join("other/a.md")).unwrap(),
        "mine\n"
    );
}

#[tokio::test]
async fn a_usual_put_reads_the_note_once_and_no_history() {
    let f = fixture("usual");
    put(&f.s, P, "one\n", None).await;
    assert_eq!(f.repo.take(), (0, 0, 0), "no file, nothing to read");
    let w = put(&f.s, P, "two\n", Some(1)).await;
    assert_eq!(w["local_file"]["state"], "written");
    assert_eq!(f.repo.take(), (1, 0, 0));
    assert_eq!(f.file(), "two\n");
}

#[tokio::test]
async fn an_old_file_takes_the_current_note_after_two_writes_of_another_client() {
    let f = fixture("old");
    put(&f.s, P, "one\n", None).await;
    f.repo.other("two\n").await;
    f.repo.other("three\n").await;
    f.repo.take();
    let w = put(&f.s, P, "four\n", Some(3)).await;
    assert_eq!(w["local_file"]["state"], "written");
    assert_eq!(w["local_file"]["version"], 4);
    assert_eq!(f.file(), "four\n");
    // the read before the put, then the note, the metadata and the bodies
    assert_eq!(f.repo.take(), (2, 1, 1));
}

#[tokio::test]
async fn a_file_edited_by_hand_survives_a_put_and_is_named() {
    let f = fixture("hand");
    put(&f.s, P, "one\n", None).await;
    let by_hand = "a text far longer than any body the note ever had\n";
    f.write(by_hand);
    f.repo.take();
    let w = put(&f.s, P, "two\n", Some(1)).await;
    assert_eq!(w["version"], 2);
    assert_eq!(w["local_file"]["state"], "kept");
    assert_eq!(w["local_file"]["reason"], "changed_by_hand");
    assert_eq!(w["local_file"]["path"], P);
    assert_eq!(f.file(), by_hand);
    let (_, metas, bodies) = f.repo.take();
    assert_eq!((metas, bodies), (1, 0), "no revision is long enough");
}

#[tokio::test]
async fn appends_keep_the_file_at_the_note() {
    let f = fixture("append");
    for line in ["one", "two", "three"] {
        let w = append(&f.s, line).await;
        assert_eq!(w["local_file"]["state"], "written", "{w}");
        assert_eq!(f.file(), f.note().await);
    }
}

#[tokio::test]
async fn parallel_appends_of_one_path_take_turns() {
    let f = fixture("turns");
    let gate = f.repo.gate_get();
    let first = append(&f.s, "a");
    let second = async {
        // the first has read the note for its file and holds the turn
        gate.reached.notified().await;
        let mut second = std::pin::pin!(append(&f.s, "b"));
        let meanwhile = tokio::time::timeout(Duration::from_millis(200), &mut second).await;
        assert!(meanwhile.is_err(), "the second did not wait: {meanwhile:?}");
        assert_eq!(f.repo.take().0, 1, "the second has not read the note");
        gate.release.notify_one();
        second.await
    };
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first["local_file"]["state"], "written", "{first}");
    assert_eq!(first["local_file"]["version"], 1);
    assert_eq!(second["local_file"]["state"], "written", "{second}");
    assert_eq!(second["local_file"]["version"], 2);
    assert_eq!(f.file(), f.note().await);
}

#[tokio::test]
async fn queued_appends_do_not_add_their_waits_up() {
    let budget = Duration::from_millis(500);
    let f = fixture_within("queued", budget);
    f.repo.silent.store(true, Ordering::SeqCst);
    let start = std::time::Instant::now();
    let all = tokio::join!(
        append(&f.s, "a"),
        append(&f.s, "b"),
        append(&f.s, "c"),
        append(&f.s, "d"),
    );
    let took = start.elapsed();
    for w in [all.0, all.1, all.2, all.3] {
        assert_eq!(w["local_file"]["state"], "failed", "{w}");
        assert_eq!(w["local_file"]["reason"], "timed_out", "{w}");
    }
    // one after the other they would take four times the budget
    assert!(took >= budget && took < budget * 3, "{took:?}");
}

#[tokio::test]
async fn a_directory_at_the_path_is_named_and_the_put_stands() {
    let f = fixture("directory");
    std::fs::create_dir_all(f.dir.join(P)).unwrap();
    let w = put(&f.s, P, "one\n", None).await;
    assert_eq!(w["version"], 1);
    assert_eq!(w["local_file"]["state"], "kept", "{w}");
    assert_eq!(w["local_file"]["reason"], "not_a_file");
    assert!(f.dir.join(P).is_dir());
}

#[tokio::test]
async fn a_note_deleted_after_the_put_leaves_the_file() {
    let f = fixture("deleted");
    // a file the judgment cannot settle without looking at the note
    f.write("by hand\n");
    f.repo.delete_after_put.store(true, Ordering::SeqCst);
    let w = put(&f.s, P, "one\n", None).await;
    assert_eq!(w["version"], 1);
    assert_eq!(w["local_file"]["state"], "kept", "{w}");
    assert_eq!(w["local_file"]["reason"], "note_deleted");
    assert_eq!(f.file(), "by hand\n");
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_written_leaves_the_put_standing() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture("unwritable");
    f.write("one\n");
    let dir = f.dir.join("docs");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    // a privileged user writes into it all the same: nothing to check then
    let privileged = std::fs::write(dir.join("probe"), "").is_ok();
    let w = if privileged {
        None
    } else {
        Some(put(&f.s, P, "one\ntwo\n", None).await)
    };
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let Some(w) = w else {
        return;
    };
    assert_eq!(w["version"], 1);
    assert_eq!(w["local_file"]["state"], "failed");
    assert_eq!(w["local_file"]["reason"], "unwritable");
    assert_eq!(f.file(), "one\n");
}

#[tokio::test]
async fn a_remote_that_does_not_answer_reads_does_not_hold_the_answer() {
    let f = fixture("silent");
    put(&f.s, P, "one\n", None).await;
    f.write("by hand\n");
    f.repo.silent.store(true, Ordering::SeqCst);
    let start = std::time::Instant::now();
    let w = put(&f.s, P, "two\n", Some(1)).await;
    let took = start.elapsed();
    assert_eq!(w["version"], 2);
    assert_eq!(w["local_file"]["state"], "failed");
    assert_eq!(w["local_file"]["reason"], "timed_out");
    assert!(
        took >= Duration::from_secs(4) && took < Duration::from_secs(9),
        "{took:?}"
    );
    assert_eq!(f.file(), "by hand\n");
}

/// With the local cache the reads come from a mirror that may be behind.
#[tokio::test]
async fn with_a_stale_cache_no_body_is_lost() {
    let dir = scratch("write-cache");
    let repo = Arc::new(Counting::default());
    let cache = LocalCache::new(None).await;
    let hour = Duration::from_secs(3600);
    let timing = Timing {
        poll: hour,
        backoff_min: hour,
        backoff_max: hour,
    };
    let space = testing::bound("alpha", "test");
    let space = match space.space() {
        CurrentSpace::Known(space) => space.clone(),
        CurrentSpace::Remote(_) | CurrentSpace::Cached(_) => panic!("a known space"),
    };
    cache.spawn_with(timing, {
        let repo = repo.clone();
        move || {
            let connected = Connected::new(repo.clone(), space.clone());
            async move { Ok(connected) }
        }
    });
    let s = server(Arc::new(cache.clone()), &dir);
    let f = Fixture {
        s,
        repo: repo.clone(),
        dir,
    };
    put(&f.s, P, "one\n", None).await;
    // let the first pass fill the mirror; after it the next is an hour away
    tokio::time::sleep(Duration::from_millis(200)).await;
    f.repo.other("two\n").await;

    let w = put(&f.s, P, "three\n", Some(2)).await;
    assert_eq!(w["local_file"]["state"], "written", "{w}");
    assert_eq!(f.file(), "three\n");

    f.write("by hand\n");
    f.repo.other("four\n").await;
    let w = put(&f.s, P, "five\n", Some(4)).await;
    assert_eq!(w["local_file"]["state"], "kept", "{w}");
    assert_eq!(f.file(), "by hand\n");
    assert_eq!(f.note().await, "five\n");
    cache.close().await;
}

#[tokio::test]
async fn outside_local_mode_no_file_is_touched_or_mentioned() {
    let dir = scratch("write-public");
    let bound = testing::bound("alpha", "test");
    let writes = Arc::new(WriteFiles::new(FileRoot::new(dir.clone()), patterns()));
    let s = NoteletMcp::new(Binding::Fixed(bound)).with_write_files(writes);
    let w = put(&s, P, "one\n", None).await;
    assert!(w.get("local_file").is_none(), "{w}");
    assert!(!dir.join(P).exists());

    let described = |local: bool, name: &str| {
        NoteletMcp::router_for(local)
            .get(name)
            .unwrap()
            .description
            .as_deref()
            .unwrap_or_default()
            .contains("NOTELET_WRITE_FILES")
    };
    for name in ["note_put", "note_append"] {
        assert!(described(true, name), "{name}");
        assert!(!described(false, name), "{name}");
    }
}

fn config(root: Option<&str>, writes: Option<&str>) -> Config {
    Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        actor: "a".into(),
        file_root: root.map(Into::into),
        write_files: writes.map(Into::into),
    }
}

#[test]
fn stdio_needs_a_root_and_good_patterns() {
    assert!(stdio_write_files(&config(None, None)).unwrap().is_none());
    assert!(stdio_write_files(&config(Some("/r"), Some("docs/*")))
        .unwrap()
        .is_some());
    assert!(stdio_write_files(&config(None, Some("docs/*"))).is_err());
    assert!(stdio_write_files(&config(Some("/r"), Some("docs/**"))).is_err());
}

#[tokio::test]
async fn a_serve_whose_tokens_reach_two_spaces_does_not_start() {
    let access = |second: i64| Access::Tokens {
        resolver: Arc::new(Resolver::from_bound([(1, "one"), (second, "two")].map(
            |(id, token)| {
                let bound = Bound::new(
                    CurrentSpace::Known(Space {
                        id: SpaceId::new(id),
                        name: SpaceName::parse("alpha").unwrap(),
                    }),
                    Actor::new("test"),
                    NoteService::new(Arc::new(MemoryNoteRepo::default())),
                );
                (digest(token), bound)
            },
        ))),
        login: None,
    };
    let cfg = config(Some("/r"), Some("docs/*"));
    assert!(matches!(
        serve_write_files(&access(1), &cfg),
        Startup::On(_)
    ));
    assert!(matches!(
        serve_write_files(&access(2), &cfg),
        Startup::Refused(_)
    ));
    let err = run_http(access(2), cfg).await.unwrap_err();
    assert!(err.to_string().contains("each space"), "{err}");
}
