//! The contract of [`Spaces`] and the [`NoteRepo`] it hands out, written once
//! and run against every adapter in this crate (memory in `memory.rs`,
//! Postgres in `pg.rs`). It is the guard for the one thing the types cannot
//! enforce: a repository bound to one space reads and writes that space and
//! nothing else. In Postgres that is the `space_id` condition in the SQL
//! text, which is discipline, not structure; here is where a statement that
//! forgot it is found.
//!
//! Adding a method to [`NoteRepo`] breaks this file until the new method is
//! covered: [`Recording`] must implement it (the trait has no defaults), and
//! the test destructures [`Calls`], which has one field per method, without
//! `..`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::domain::{
    DumpEntry, Excerpt, Filter, Listing, Note, NotePath, NoteView, Page, PageOut, PrefixHint,
    PrefixProbe, Revision, RevisionMeta, SearchHit, SpaceId, SpaceName,
};
use crate::error::CoreError;
use crate::port::{NoteRepo, PutResult, Spaces};

/// How many times each [`NoteRepo`] method was called: one field per method.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Calls {
    get: u32,
    get_view: u32,
    put: u32,
    append: u32,
    delete: u32,
    list: u32,
    search: u32,
    history: u32,
    history_meta: u32,
    dump: u32,
}

/// A repository that counts the calls it forwards.
struct Recording {
    inner: Arc<dyn NoteRepo>,
    calls: Mutex<Calls>,
}

impl Recording {
    fn new(inner: Arc<dyn NoteRepo>) -> Self {
        Self {
            inner,
            calls: Mutex::new(Calls::default()),
        }
    }

    fn calls(&self) -> Calls {
        self.calls.lock().unwrap().clone()
    }

    fn count(&self, bump: impl FnOnce(&mut Calls)) {
        bump(&mut self.calls.lock().unwrap());
    }
}

#[async_trait]
impl NoteRepo for Recording {
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
        self.count(|c| c.get += 1);
        self.inner.get(path).await
    }
    async fn get_view(
        &self,
        path: &NotePath,
        excerpt: &Excerpt,
    ) -> Result<Option<NoteView>, CoreError> {
        self.count(|c| c.get_view += 1);
        self.inner.get_view(path, excerpt).await
    }
    async fn put(
        &self,
        path: &NotePath,
        body: &str,
        expected: Option<i64>,
        by: &str,
    ) -> Result<PutResult, CoreError> {
        self.count(|c| c.put += 1);
        self.inner.put(path, body, expected, by).await
    }
    async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError> {
        self.count(|c| c.append += 1);
        self.inner.append(path, text, by).await
    }
    async fn delete(&self, path: &NotePath, expected: i64, by: &str) -> Result<Note, CoreError> {
        self.count(|c| c.delete += 1);
        self.inner.delete(path, expected, by).await
    }
    async fn list(
        &self,
        prefix: &str,
        filters: &[Filter],
        page: &Page,
        probe: Option<&PrefixProbe>,
    ) -> Result<Listing, CoreError> {
        self.count(|c| c.list += 1);
        self.inner.list(prefix, filters, page, probe).await
    }
    async fn search(
        &self,
        text: &str,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<SearchHit>, CoreError> {
        self.count(|c| c.search += 1);
        self.inner.search(text, prefix, page).await
    }
    async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError> {
        self.count(|c| c.history += 1);
        self.inner.history(path, limit).await
    }
    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError> {
        self.count(|c| c.history_meta += 1);
        self.inner.history_meta(path, limit).await
    }
    async fn dump(&self, prefix: &str, page: &Page) -> Result<PageOut<DumpEntry>, CoreError> {
        self.count(|c| c.dump += 1);
        self.inner.dump(prefix, page).await
    }
}

/// The page of a listing made without a probe (no hint, as the port says).
async fn page_of(
    repo: &dyn NoteRepo,
    prefix: &str,
    page: &Page,
) -> PageOut<crate::domain::NoteMeta> {
    let listing = repo.list(prefix, &[], page, None).await.unwrap();
    assert_eq!(listing.hint(), &PrefixHint::NotLooked, "no probe, no hint");
    listing.into_parts().0
}

fn name(s: &str) -> SpaceName {
    SpaceName::parse(s).unwrap()
}

fn path(s: &str) -> NotePath {
    NotePath::parse(s).unwrap()
}

fn is_space_not_found<T>(r: Result<T, CoreError>) -> bool {
    matches!(r, Err(CoreError::SpaceNotFound(_)))
}

/// Remove a leftover of an earlier, failed run; anything but "not there" is a
/// failure.
async fn drop_if_exists(spaces: &dyn Spaces, n: &SpaceName) {
    match spaces.delete(n).await {
        Ok(()) | Err(CoreError::SpaceNotFound(_)) => {}
        Err(e) => panic!("cleanup of {n}: {e}"),
    }
}

/// How many notes and revisions an adapter stores for a space, read from the
/// store itself and not through a repository, so that "the space's rows are
/// gone" can be checked after a delete.
#[async_trait]
pub(crate) trait RowCounts: Sync {
    /// `(notes, revisions)` stored under `space`.
    async fn counts(&self, space: SpaceId) -> (i64, i64);
}

/// B's two notes must be exactly what B wrote, whatever happened in A.
async fn assert_b_intact(b: &dyn NoteRepo, note: &NotePath, journal: &NotePath, step: &str) {
    let n = b.get(note).await.unwrap();
    let n = n.unwrap_or_else(|| panic!("{step}: B lost {note}"));
    assert_eq!(
        (n.body.as_str(), n.version),
        ("beta-body", 1),
        "{step}: {note}"
    );
    let j = b.get(journal).await.unwrap();
    let j = j.unwrap_or_else(|| panic!("{step}: B lost {journal}"));
    assert_eq!(
        (j.body.as_str(), j.version),
        ("beta-line", 1),
        "{step}: {journal}"
    );
    for p in [note, journal] {
        assert!(
            b.history(p, 50).await.unwrap().is_empty(),
            "{step}: B grew a history for {p}"
        );
    }
}

/// Write in space A, then call every [`NoteRepo`] method through space B:
/// nothing of A comes back, the same path is an independent note, deleting a
/// space takes its notes and revisions with it, and a write into a space that
/// is gone (or never was) creates nothing. `tag` keeps the space names of
/// concurrent runs on one database apart.
///
/// The order matters. B first creates paths that A already holds, and creates
/// paths that have revisions only in A; only then does A replace, append to
/// and delete those paths again. A statement that forgot its space condition
/// would then touch B's rows (an UPDATE or DELETE by path) or count A's
/// revisions (the first version of a create), and B's notes would change.
pub(crate) async fn spaces_do_not_mix(spaces: &dyn Spaces, counts: &dyn RowCounts, tag: &str) {
    let (name_a, name_b) = (name(&format!("{tag}-a")), name(&format!("{tag}-b")));
    drop_if_exists(spaces, &name_a).await;
    drop_if_exists(spaces, &name_b).await;
    let page = Page::new(None, None).unwrap();
    let whole = Excerpt::whole();

    let a = spaces.create(&name_a).await.unwrap();
    let b = spaces.create(&name_b).await.unwrap();
    let open_a = spaces.open(&name_a).await.unwrap();
    let open_b = spaces.open(&name_b).await.unwrap();
    assert_eq!(open_a.space, a);
    assert_eq!(open_b.space, b);
    let repo_a = open_a.repo;

    // Space A: a replaced note (one revision), a two-line journal, and two
    // deleted notes (their bodies kept as revisions: one, and two).
    let (note, journal) = (path("n/a.md"), path("n/j.md"));
    // (names that sort the same by bytes and by a database collation)
    let (gone, gone2) = (path("n/gone.md"), path("n/hist.md"));
    repo_a.put(&note, "alpha-secret", None, "ta").await.unwrap();
    repo_a.put(&note, "alpha-two", Some(1), "ta").await.unwrap();
    repo_a.append(&journal, "alpha-line-1", "ta").await.unwrap();
    repo_a.append(&journal, "alpha-line-2", "ta").await.unwrap();
    repo_a.put(&gone, "gone-body", None, "ta").await.unwrap();
    repo_a.delete(&gone, 1, "ta").await.unwrap();
    repo_a.put(&gone2, "g2-one", None, "ta").await.unwrap();
    repo_a.put(&gone2, "g2-two", Some(1), "ta").await.unwrap();
    repo_a.delete(&gone2, 2, "ta").await.unwrap();

    // Space B, ten methods: nothing of A.
    let b_repo = Recording::new(open_b.repo);
    assert_eq!(b_repo.get(&note).await.unwrap(), None);
    assert_eq!(b_repo.get_view(&note, &whole).await.unwrap(), None);
    for prefix in ["", "n/", "n/a"] {
        assert!(page_of(&b_repo, prefix, &page).await.items.is_empty());
        assert!(b_repo.dump(prefix, &page).await.unwrap().items.is_empty());
    }
    // The hint looks only at B's notes: A's paths are never "nearby", and A's
    // notes do not make B's prefix occupied.
    for prefix in ["n/", "n/a", "n/gon", "n/j.md"] {
        let probe = PrefixProbe::for_listing(prefix, None).unwrap();
        let hint = b_repo.list(prefix, &[], &page, Some(&probe)).await.unwrap();
        assert!(hint.page().items.is_empty());
        assert_eq!(
            hint.hint(),
            &PrefixHint::Nearby(vec![]),
            "A's paths leaked into B's hint for {prefix:?}"
        );
    }
    for text in ["alpha", "a.md", "gone", "secret"] {
        assert!(b_repo
            .search(text, "", &page)
            .await
            .unwrap()
            .items
            .is_empty());
    }
    for p in [&note, &journal, &gone, &gone2] {
        assert!(b_repo.history(p, 50).await.unwrap().is_empty());
        assert!(b_repo.history_meta(p, 50).await.unwrap().is_empty());
    }
    // A write that names A's current version finds no note in B.
    assert!(matches!(
        b_repo.put(&note, "beta-x", Some(2), "tb").await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        b_repo.delete(&note, 2, "tb").await,
        Err(CoreError::NotFound(_))
    ));

    // The same path is an independent note: a create is not a conflict with
    // A's note, and it starts at 1 although A's is at 2.
    let put = b_repo.put(&note, "beta-body", None, "tb").await.unwrap();
    assert_eq!((put.note.version, put.changed), (1, true));
    let appended = b_repo.append(&journal, "beta-line", "tb").await.unwrap();
    assert_eq!(appended.version, 1);
    assert_eq!(appended.body, "beta-line");
    let listed = page_of(&b_repo, "", &page).await.items;
    assert_eq!(
        listed.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(),
        ["n/a.md", "n/j.md"]
    );
    assert_b_intact(&b_repo, &note, &journal, "after B's creates").await;

    // Now A replaces, appends to and deletes the very paths B holds. Each
    // step leaves B's notes as B wrote them.
    let replaced = repo_a
        .put(&note, "alpha-three", Some(2), "ta")
        .await
        .unwrap();
    assert_eq!(replaced.note.version, 3);
    assert_b_intact(&b_repo, &note, &journal, "A replaced n/a.md").await;
    let appended_a = repo_a.append(&journal, "alpha-line-3", "ta").await.unwrap();
    assert_eq!(appended_a.version, 3);
    assert_b_intact(&b_repo, &note, &journal, "A appended to n/j.md").await;
    let removed = repo_a.delete(&note, 3, "ta").await.unwrap();
    assert_eq!(removed.version, 3);
    assert_b_intact(&b_repo, &note, &journal, "A deleted n/a.md").await;

    // B creates, by put and by append, paths whose revisions exist only in
    // A: they start at 1, not one past A's revisions.
    let created = b_repo.put(&gone2, "beta-g2", None, "tb").await.unwrap();
    assert_eq!(created.note.version, 1, "put-create counted A's revisions");
    let appended_g = b_repo.append(&gone, "beta-g", "tb").await.unwrap();
    assert_eq!(appended_g.version, 1, "append-create counted A's revisions");
    for p in [&gone, &gone2] {
        assert!(b_repo.history(p, 50).await.unwrap().is_empty());
    }
    assert_b_intact(
        &b_repo,
        &note,
        &journal,
        "B created the revision-only paths",
    )
    .await;
    let listed = page_of(&b_repo, "", &page).await.items;
    assert_eq!(
        listed.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(),
        ["n/a.md", "n/gone.md", "n/hist.md", "n/j.md"]
    );

    // Every method went through B, so none is left uncovered.
    let Calls {
        get,
        get_view,
        put,
        append,
        delete,
        list,
        search,
        history,
        history_meta,
        dump,
    } = b_repo.calls();
    for (method, n) in [
        ("get", get),
        ("get_view", get_view),
        ("put", put),
        ("append", append),
        ("delete", delete),
        ("list", list),
        ("search", search),
        ("history", history),
        ("history_meta", history_meta),
        ("dump", dump),
    ] {
        assert!(n > 0, "{method} was not called through space B");
    }

    // Space A is what A's own writes made it, and nothing B did shows in it.
    assert_eq!(repo_a.get(&note).await.unwrap(), None);
    let j = repo_a.get(&journal).await.unwrap().unwrap();
    assert_eq!(
        (j.body.as_str(), j.version),
        ("alpha-line-1\nalpha-line-2\nalpha-line-3", 3)
    );
    let a_paths: Vec<String> = page_of(&*repo_a, "", &page)
        .await
        .items
        .into_iter()
        .map(|m| m.path.into_string())
        .collect();
    assert_eq!(a_paths, ["n/j.md"]);
    let h = repo_a.history(&note, 50).await.unwrap();
    let kept: Vec<(i64, &str)> = h.iter().map(|r| (r.version, r.body.as_str())).collect();
    assert_eq!(
        kept,
        [(3, "alpha-three"), (2, "alpha-two"), (1, "alpha-secret")]
    );
    assert_eq!(repo_a.history(&gone, 50).await.unwrap().len(), 1);
    assert_eq!(repo_a.history(&gone2, 50).await.unwrap().len(), 2);

    // Deleting A removes its notes and revisions (they exist before, and are
    // gone after); a handle that was bound to it before can no longer write
    // anything, and the failure is its own kind, not "note not found" - also
    // for a replace or a delete of a note that went with the space.
    let (notes_before, revisions_before) = counts.counts(a.id).await;
    assert!(
        notes_before > 0 && revisions_before > 0,
        "nothing to cascade"
    );
    spaces.delete(&name_a).await.unwrap();
    assert_eq!(counts.counts(a.id).await, (0, 0), "rows outlived the space");
    let stale = path("n/stale.md");
    assert!(is_space_not_found(
        repo_a.put(&stale, "late", None, "ta").await
    ));
    assert!(is_space_not_found(
        repo_a.put(&journal, "late", Some(3), "ta").await
    ));
    assert!(is_space_not_found(
        repo_a.append(&stale, "late", "ta").await
    ));
    assert!(is_space_not_found(repo_a.delete(&journal, 3, "ta").await));
    assert_eq!(repo_a.get(&note).await.unwrap(), None);
    assert!(page_of(&*repo_a, "", &page).await.items.is_empty());
    // B is untouched, and the same name made again is an empty space.
    assert_eq!(b_repo.get(&note).await.unwrap().unwrap().body, "beta-body");
    let a2 = spaces.create(&name_a).await.unwrap();
    assert_ne!(a2.id, a.id, "an id is never reused");
    let repo_a2 = spaces.open(&name_a).await.unwrap().repo;
    assert_eq!(repo_a2.get(&note).await.unwrap(), None);
    assert!(page_of(&*repo_a2, "", &page).await.items.is_empty());
    assert!(repo_a2.dump("", &page).await.unwrap().items.is_empty());
    for p in [&note, &gone, &gone2] {
        assert!(repo_a2.history(p, 50).await.unwrap().is_empty());
    }
    assert_eq!(repo_a2.get(&stale).await.unwrap(), None);
    assert_eq!(b_repo.get(&stale).await.unwrap(), None);

    // A mistyped name creates nothing.
    let unknown = name(&format!("{tag}-typo"));
    assert!(is_space_not_found(spaces.open(&unknown).await));
    let names: Vec<String> = spaces
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.name.into_string())
        .filter(|n| n.starts_with(tag))
        .collect();
    assert_eq!(names, [name_a.to_string(), name_b.to_string()]);

    // B holds notes, and goes with all of them.
    assert!(counts.counts(b.id).await.0 > 0);
    spaces.delete(&name_a).await.unwrap();
    spaces.delete(&name_b).await.unwrap();
    assert_eq!(counts.counts(a2.id).await, (0, 0));
    assert_eq!(counts.counts(b.id).await, (0, 0));
}

/// The hint of an empty listing is the same in every adapter: the same
/// `Listing` for the same notes, prefix and filters. The judgment is
/// `PrefixProbe::hint`; this checks that adapters hand it the same facts
/// (the paths under the scan prefix, whether the prefix has a note with the
/// filters ignored, `_` in a prefix taken literally, no probe on a later page).
pub(crate) async fn listing_hint(spaces: &dyn Spaces, tag: &str) {
    let n = name(&format!("{tag}-h"));
    drop_if_exists(spaces, &n).await;
    spaces.create(&n).await.unwrap();
    let repo = spaces.open(&n).await.unwrap().repo;
    for (p, by) in [
        ("projects/foo-proto/a.md", "t"),
        ("projects/foo-proto/b.md", "bot"),
        ("projects/foobar/x.md", "t"),
        ("lists/a.md", "t"),
    ] {
        repo.put(&path(p), "body", None, by).await.unwrap();
    }
    let page = Page::new(None, None).unwrap();
    let ask = |prefix: &'static str, filters: Vec<Filter>, cursor: Option<&'static str>| {
        let repo = repo.clone();
        let page = Page::new(None, cursor.map(str::to_string)).unwrap();
        async move {
            let probe = PrefixProbe::for_listing(prefix, cursor);
            repo.list(prefix, &filters, &page, probe.as_ref())
                .await
                .unwrap()
        }
    };

    // A page with notes carries no hint.
    let l = ask("projects/", vec![], None).await;
    assert_eq!(l.page().items.len(), 3);
    assert_eq!(l.hint(), &PrefixHint::NotLooked);
    // No probe for an empty prefix.
    let l = ask("", vec![], None).await;
    assert_eq!(l.page().items.len(), 4);
    assert_eq!(l.hint(), &PrefixHint::NotLooked);

    // Empty: the near directories, in the rule's order.
    let l = ask("projects/foo/", vec![], None).await;
    assert!(l.page().items.is_empty());
    assert_eq!(
        l.hint(),
        &PrefixHint::Nearby(vec![
            "projects/foo-proto/".to_string(),
            "projects/foobar/".to_string()
        ])
    );
    // Empty: nothing near.
    let l = ask("lists/x", vec![], None).await;
    assert_eq!(l.hint(), &PrefixHint::Nearby(vec![]));
    // `_` is literal in the prefix (unescaped it would match `foo-`).
    let l = ask("projects/foo_", vec![], None).await;
    assert!(
        matches!(l.hint(), PrefixHint::Nearby(v) if v.len() == 2),
        "{:?}",
        l.hint()
    );

    // The prefix has notes and the filter removed them all.
    let nobody = Filter::parse("updated_by", "eq", "nobody").unwrap();
    let l = ask("projects/foo-proto/", vec![nobody.clone()], None).await;
    assert!(l.page().items.is_empty());
    assert_eq!(l.hint(), &PrefixHint::PrefixHasNotes);
    // A filter that matches leaves a page and no hint.
    let bot = Filter::parse("updated_by", "eq", "bot").unwrap();
    let l = ask("projects/foo-proto/", vec![bot], None).await;
    assert_eq!(l.page().items.len(), 1);
    assert_eq!(l.hint(), &PrefixHint::NotLooked);

    // A later page is never probed.
    let l = ask("projects/foo/", vec![], Some("zzz")).await;
    assert_eq!(l.hint(), &PrefixHint::NotLooked);

    // Handing a probe to an adapter with a non-empty page changes nothing.
    let probe = PrefixProbe::for_listing("projects/", None).unwrap();
    let l = repo
        .list("projects/", &[], &page, Some(&probe))
        .await
        .unwrap();
    assert_eq!(l.hint(), &PrefixHint::NotLooked);

    spaces.delete(&n).await.unwrap();
}

/// Create, list, rename, delete and open by name.
pub(crate) async fn space_management(spaces: &dyn Spaces, tag: &str) {
    let (n1, n2, n3) = (
        name(&format!("{tag}-m1")),
        name(&format!("{tag}-m2")),
        name(&format!("{tag}-m3")),
    );
    for n in [&n1, &n2, &n3] {
        drop_if_exists(spaces, n).await;
    }

    let s1 = spaces.create(&n1).await.unwrap();
    assert_eq!(s1.name, n1);
    assert!(matches!(
        spaces.create(&n1).await,
        Err(CoreError::SpaceExists(_))
    ));
    let s2 = spaces.create(&n2).await.unwrap();
    assert_ne!(s1.id, s2.id);
    let mine: Vec<_> = spaces
        .list()
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.name.as_str().starts_with(tag))
        .collect();
    assert_eq!(mine, [s1.clone(), s2.clone()]);

    // Open is by name; an unknown name is its own error.
    let handle = spaces.open(&n1).await.unwrap();
    assert_eq!(handle.space, s1);
    assert!(is_space_not_found(spaces.open(&n3).await));

    // A rename keeps the id and so the notes; the old name is free again; a
    // repository opened before the rename is still bound to the same space.
    let note = path("n/r.md");
    handle.repo.put(&note, "kept", None, "t").await.unwrap();
    assert!(matches!(
        spaces.rename(&n1, &n2).await,
        Err(CoreError::SpaceExists(_))
    ));
    assert!(is_space_not_found(spaces.rename(&n3, &n1).await));
    assert_eq!(spaces.rename(&n1, &n1).await.unwrap(), s1);
    let renamed = spaces.rename(&n1, &n3).await.unwrap();
    assert_eq!((renamed.id, &renamed.name), (s1.id, &n3));
    assert!(is_space_not_found(spaces.open(&n1).await));
    let reopened = spaces.open(&n3).await.unwrap();
    assert_eq!(reopened.space, renamed);
    assert_eq!(
        reopened.repo.get(&note).await.unwrap().unwrap().body,
        "kept"
    );
    handle.repo.append(&note, "more", "t").await.unwrap();
    assert_eq!(
        reopened.repo.get(&note).await.unwrap().unwrap().body,
        "kept\nmore"
    );
    spaces.create(&n1).await.unwrap();

    // Delete: by name, once.
    assert!(is_space_not_found(
        spaces.delete(&name(&format!("{tag}-m9"))).await
    ));
    for n in [&n1, &n2, &n3] {
        spaces.delete(n).await.unwrap();
        assert!(is_space_not_found(spaces.delete(n).await));
        assert!(is_space_not_found(spaces.open(n).await));
    }
}
