//! An in-memory [`NoteRepo`] and [`Spaces`] for tests and dry runs. They
//! mirror the Postgres adapter's semantics (ordering by path, keyset paging,
//! LIKE patterns, revision on replace and delete, no-op on an identical
//! body, spaces that own their notes) so the service tests exercise the same
//! contract the binary will meet in production.
//!
//! **One map, keyed by (space, path)**, the same shape as the Postgres
//! tables, not one map per space. With a map per space the proof that spaces
//! do not mix would hold by construction and say nothing about the real
//! adapter; with one map the bound repository's space id is what keeps them
//! apart here as it is there, and the contract test (`contract_tests`,
//! run against both adapters) has something to find. The revisions are one
//! list tagged with the space.
//!
//! [`MemorySpaces`] hands out repositories bound to a space id. A repository
//! whose space was deleted answers every write (`put`, `append`, `delete`, a
//! replace or a delete of a note that went with the space included) with
//! [`CoreError::SpaceNotFound`], checked before anything else, as the
//! Postgres adapter does by locking the space's row first; reads come back
//! empty. [`MemoryNoteRepo::default`] is a separate store with a single
//! hidden space nobody can delete or list, for tests of code that needs "a
//! `NoteRepo`" and no more; it is not made by [`Spaces::open`].

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use tokio::sync::Mutex;

use crate::domain::{
    DumpEntry, Excerpt, Field, Filter, FilterValue, Listing, Note, NoteMeta, NotePath, NoteView,
    Op, Page, PageOut, PrefixProbe, PrefixScan, Revision, RevisionMeta, SearchHit, Space, SpaceId,
    SpaceName,
};
use crate::error::CoreError;
use crate::port::{NoteRepo, OpenSpace, PutResult, Spaces};

/// The whole in-memory store: what Postgres keeps in three tables.
#[derive(Default)]
struct State {
    /// Last id handed out; ids start at 1 like an identity column.
    last_id: i64,
    spaces: BTreeMap<SpaceId, SpaceName>,
    /// Keyed by (space, path), so iterating one space is a range scan
    /// already ordered by path.
    notes: BTreeMap<(SpaceId, String), Note>,
    revisions: Vec<(SpaceId, Revision)>,
}

impl State {
    fn space_named(&self, name: &SpaceName) -> Option<Space> {
        self.spaces
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(id, n)| Space {
                id: *id,
                name: n.clone(),
            })
    }

    fn add_space(&mut self, name: &SpaceName) -> Result<Space, CoreError> {
        if self.space_named(name).is_some() {
            return Err(CoreError::SpaceExists(name.to_string()));
        }
        self.last_id += 1;
        let id = SpaceId::new(self.last_id);
        self.spaces.insert(id, name.clone());
        Ok(Space {
            id,
            name: name.clone(),
        })
    }

    /// The error for a write in a space that is gone (what the lock on the
    /// space's row answers in Postgres).
    fn require_space(&self, space: SpaceId) -> Result<(), CoreError> {
        if self.spaces.contains_key(&space) {
            Ok(())
        } else {
            Err(CoreError::SpaceNotFound(format!("id {space}")))
        }
    }

    fn note(&self, space: SpaceId, path: &NotePath) -> Option<&Note> {
        self.notes.get(&(space, path.as_str().to_string()))
    }

    /// The notes of one space, ordered by path.
    fn notes_of(&self, space: SpaceId) -> impl Iterator<Item = &Note> + '_ {
        self.notes
            .range((space, String::new())..)
            .take_while(move |((s, _), _)| *s == space)
            .map(|(_, n)| n)
    }

    fn revisions_of<'a>(
        &'a self,
        space: SpaceId,
        path: &'a NotePath,
    ) -> impl Iterator<Item = &'a Revision> + 'a {
        self.revisions
            .iter()
            .filter(move |(s, r)| *s == space && r.path == *path)
            .map(|(_, r)| r)
    }

    /// The version a newly created note at `path` starts at: one past the
    /// highest revision kept for it (1 when there is none), so a note
    /// re-created after `delete` never reuses a revision's version.
    fn first_version(&self, space: SpaceId, path: &NotePath) -> i64 {
        self.revisions_of(space, path)
            .map(|r| r.version)
            .max()
            .unwrap_or(0)
            + 1
    }
}

/// The spaces of an in-memory store. Clones share the store.
#[derive(Clone, Default)]
pub struct MemorySpaces {
    state: Arc<Mutex<State>>,
}

#[async_trait]
impl Spaces for MemorySpaces {
    async fn open(&self, name: &SpaceName) -> Result<OpenSpace, CoreError> {
        let space = self
            .state
            .lock()
            .await
            .space_named(name)
            .ok_or_else(|| CoreError::SpaceNotFound(name.to_string()))?;
        let repo = Arc::new(MemoryNoteRepo {
            state: Arc::clone(&self.state),
            space: space.id,
        });
        Ok(OpenSpace { space, repo })
    }

    async fn list(&self) -> Result<Vec<Space>, CoreError> {
        let g = self.state.lock().await;
        let mut all: Vec<Space> = g
            .spaces
            .iter()
            .map(|(id, name)| Space {
                id: *id,
                name: name.clone(),
            })
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    async fn create(&self, name: &SpaceName) -> Result<Space, CoreError> {
        self.state.lock().await.add_space(name)
    }

    async fn rename(&self, from: &SpaceName, to: &SpaceName) -> Result<Space, CoreError> {
        let mut g = self.state.lock().await;
        let space = g
            .space_named(from)
            .ok_or_else(|| CoreError::SpaceNotFound(from.to_string()))?;
        if from != to && g.space_named(to).is_some() {
            return Err(CoreError::SpaceExists(to.to_string()));
        }
        g.spaces.insert(space.id, to.clone());
        Ok(Space {
            id: space.id,
            name: to.clone(),
        })
    }

    async fn delete(&self, name: &SpaceName) -> Result<(), CoreError> {
        let mut g = self.state.lock().await;
        let space = g
            .space_named(name)
            .ok_or_else(|| CoreError::SpaceNotFound(name.to_string()))?;
        // `ON DELETE CASCADE`: the notes and revisions go with the space.
        g.notes.retain(|(s, _), _| *s != space.id);
        g.revisions.retain(|(s, _)| *s != space.id);
        g.spaces.remove(&space.id);
        Ok(())
    }
}

/// The notes of one in-memory space. Made by [`MemorySpaces::open`]; the
/// [`Default`] one is a store of its own with a single space.
pub struct MemoryNoteRepo {
    state: Arc<Mutex<State>>,
    space: SpaceId,
}

impl Default for MemoryNoteRepo {
    fn default() -> Self {
        // The one space of a store nobody else can reach. The literal is a
        // valid name (the test `default_repo_is_usable` runs this).
        let name = SpaceName::parse("standalone").expect("literal is a valid space name");
        let space = SpaceId::new(1);
        let mut state = State {
            last_id: space.get(),
            ..State::default()
        };
        state.spaces.insert(space, name);
        Self {
            state: Arc::new(Mutex::new(state)),
            space,
        }
    }
}

/// The current note, kept as the revision of its own version.
fn revision_of(n: Note) -> Revision {
    Revision {
        path: n.path,
        version: n.version,
        body: n.body,
        updated_at: n.updated_at,
        updated_by: n.updated_by,
    }
}

/// SQL `LIKE` semantics: `%` any run, `_` one char, `\` escapes.
pub fn sql_like(pattern: &str, text: &str, case_insensitive: bool) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = if case_insensitive {
        (
            pattern.to_lowercase().chars().collect(),
            text.to_lowercase().chars().collect(),
        )
    } else {
        (pattern.chars().collect(), text.chars().collect())
    };
    like_match(&p, &t)
}

/// Lowercase one char at a time with `char::to_lowercase`, so the result
/// depends on no neighbouring char (unlike `str::to_lowercase`, which treats
/// a final sigma specially). It is not guaranteed to equal Postgres `lower()`
/// for every char (e.g. `\u{130}` becomes two chars here).
fn lowercase_chars(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// Byte offset in `body` of the first char whose lowercase form starts a
/// match of `needle` (already lowercased). Lowercasing can change the UTF-8
/// length of a char, so an offset found in the lowercased text is mapped
/// back to the original char it came from, never used on `body` directly.
fn find_lowercase(body: &str, needle: &str) -> Option<usize> {
    let mut lower = String::with_capacity(body.len());
    let mut origin: Vec<usize> = Vec::with_capacity(body.len());
    for (i, c) in body.char_indices() {
        let before = lower.len();
        lower.extend(c.to_lowercase());
        origin.resize(origin.len() + (lower.len() - before), i);
    }
    let at = lower.find(needle)?;
    Some(origin.get(at).copied().unwrap_or(body.len()))
}

fn like_match(p: &[char], t: &[char]) -> bool {
    match p.first() {
        None => t.is_empty(),
        Some('%') => (0..=t.len()).any(|i| like_match(&p[1..], &t[i..])),
        Some('_') => !t.is_empty() && like_match(&p[1..], &t[1..]),
        Some('\\') => match (p.get(1), t.first()) {
            (Some(e), Some(c)) if e == c => like_match(&p[2..], &t[1..]),
            _ => false,
        },
        Some(c) => t.first() == Some(c) && like_match(&p[1..], &t[1..]),
    }
}

fn passes(note: &Note, f: &Filter) -> bool {
    match (&f.value, f.field) {
        (FilterValue::Time(v), Field::UpdatedAt) => match f.op {
            Op::Eq => note.updated_at == *v,
            Op::Ne => note.updated_at != *v,
            Op::Gt => note.updated_at > *v,
            Op::Lt => note.updated_at < *v,
            Op::Gte => note.updated_at >= *v,
            Op::Lte => note.updated_at <= *v,
            Op::Like | Op::ILike => false,
        },
        (FilterValue::Text(v), field) => {
            let s = match field {
                Field::Path => note.path.as_str(),
                Field::UpdatedBy => note.updated_by.as_str(),
                Field::UpdatedAt => return false,
            };
            match f.op {
                Op::Eq => s == v,
                Op::Ne => s != v,
                Op::Like => sql_like(v, s, false),
                Op::ILike => sql_like(v, s, true),
                Op::Gt => s > v.as_str(),
                Op::Lt => s < v.as_str(),
                Op::Gte => s >= v.as_str(),
                Op::Lte => s <= v.as_str(),
            }
        }
        _ => false,
    }
}

fn after_cursor<'a>(
    state: &'a State,
    space: SpaceId,
    prefix: &'a str,
    cursor: Option<&'a str>,
) -> impl Iterator<Item = &'a Note> + 'a {
    state
        .notes_of(space)
        .filter(move |n| n.path.as_str().starts_with(prefix))
        .filter(move |n| cursor.is_none_or(|c| n.path.as_str() > c))
}

#[async_trait]
impl NoteRepo for MemoryNoteRepo {
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
        Ok(self.state.lock().await.note(self.space, path).cloned())
    }

    async fn get_view(
        &self,
        path: &NotePath,
        excerpt: &Excerpt,
    ) -> Result<Option<NoteView>, CoreError> {
        self.get(path)
            .await?
            .map(|note| NoteView::of(note, excerpt))
            .transpose()
    }

    async fn put(
        &self,
        path: &NotePath,
        body: &str,
        expected: Option<i64>,
        by: &str,
    ) -> Result<PutResult, CoreError> {
        let mut g = self.state.lock().await;
        g.require_space(self.space)?;
        let current = g.note(self.space, path).cloned();
        let next = match (expected, current) {
            (None, Some(cur)) => {
                return Err(CoreError::VersionConflict {
                    path: path.to_string(),
                    expected: None,
                    current: cur.version,
                })
            }
            (Some(_), None) => return Err(CoreError::NotFound(path.to_string())),
            (Some(e), Some(cur)) if cur.version != e => {
                return Err(CoreError::VersionConflict {
                    path: path.to_string(),
                    expected: Some(e),
                    current: cur.version,
                })
            }
            (Some(_), Some(cur)) if cur.body == body => {
                return Ok(PutResult {
                    note: cur,
                    changed: false,
                })
            }
            (None, None) => Note {
                path: path.clone(),
                body: body.to_string(),
                version: g.first_version(self.space, path),
                updated_at: Timestamp::now(),
                updated_by: by.to_string(),
            },
            (Some(_), Some(cur)) => {
                let version = cur.version + 1;
                g.revisions.push((self.space, revision_of(cur)));
                Note {
                    path: path.clone(),
                    body: body.to_string(),
                    version,
                    updated_at: Timestamp::now(),
                    updated_by: by.to_string(),
                }
            }
        };
        g.notes
            .insert((self.space, path.as_str().to_string()), next.clone());
        Ok(PutResult {
            note: next,
            changed: true,
        })
    }

    async fn delete(&self, path: &NotePath, expected: i64, _by: &str) -> Result<Note, CoreError> {
        let mut g = self.state.lock().await;
        g.require_space(self.space)?;
        let Some(cur) = g.note(self.space, path).cloned() else {
            return Err(CoreError::NotFound(path.to_string()));
        };
        if cur.version != expected {
            return Err(CoreError::VersionConflict {
                path: path.to_string(),
                expected: Some(expected),
                current: cur.version,
            });
        }
        g.revisions.push((self.space, revision_of(cur.clone())));
        g.notes.remove(&(self.space, path.as_str().to_string()));
        Ok(cur)
    }

    async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError> {
        let mut g = self.state.lock().await;
        g.require_space(self.space)?;
        let start = g.first_version(self.space, path) - 1;
        let entry = g
            .notes
            .entry((self.space, path.as_str().to_string()))
            .or_insert_with(|| Note {
                path: path.clone(),
                body: String::new(),
                version: start,
                updated_at: Timestamp::now(),
                updated_by: by.to_string(),
            });
        if !entry.body.is_empty() && !entry.body.ends_with('\n') {
            entry.body.push('\n');
        }
        entry.body.push_str(text);
        entry.version += 1;
        entry.updated_at = Timestamp::now();
        entry.updated_by = by.to_string();
        Ok(entry.clone())
    }

    async fn list(
        &self,
        prefix: &str,
        filters: &[Filter],
        page: &Page,
        probe: Option<&PrefixProbe>,
    ) -> Result<Listing, CoreError> {
        let g = self.state.lock().await;
        let rows: Vec<NoteMeta> = after_cursor(&g, self.space, prefix, page.cursor.as_deref())
            .filter(|n| filters.iter().all(|f| passes(n, f)))
            .take(page.limit as usize + 1)
            .map(|n| NoteMeta {
                path: n.path.clone(),
                version: n.version,
                updated_at: n.updated_at,
                updated_by: n.updated_by.clone(),
                size: n.body.len() as i64,
            })
            .collect();
        let page = PageOut::from_overfetch(rows, page.limit, |m| m.path.as_str());
        match probe {
            Some(probe) if page.items.is_empty() => {
                // The facts only: whether the prefix has a note (filters
                // ignored) and the paths under the scan prefix, in path order.
                let prefix_occupied = after_cursor(&g, self.space, prefix, None).next().is_some();
                let paths = after_cursor(&g, self.space, &probe.scan_prefix(), None)
                    .take(PrefixProbe::MAX_SCAN as usize)
                    .map(|n| n.path.as_str().to_string())
                    .collect();
                Ok(Listing::empty(
                    probe.hint(PrefixScan::new(prefix_occupied, paths)),
                ))
            }
            _ => Ok(Listing::of_page(page)),
        }
    }

    async fn search(
        &self,
        text: &str,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<SearchHit>, CoreError> {
        let needle = lowercase_chars(text);
        let g = self.state.lock().await;
        let rows: Vec<SearchHit> = after_cursor(&g, self.space, prefix, page.cursor.as_deref())
            .filter_map(|n| {
                let at = find_lowercase(&n.body, &needle);
                if at.is_none() && find_lowercase(n.path.as_str(), &needle).is_none() {
                    return None;
                }
                let start = at.map_or(0, |at| {
                    n.body[..at]
                        .char_indices()
                        .rev()
                        .nth(59)
                        .map_or(0, |(i, _)| i)
                });
                let snippet: String = n.body[start..].chars().take(200).collect();
                Some(SearchHit {
                    path: n.path.clone(),
                    snippet,
                    updated_at: n.updated_at,
                })
            })
            .take(page.limit as usize + 1)
            .collect();
        Ok(PageOut::from_overfetch(rows, page.limit, |h| {
            h.path.as_str()
        }))
    }

    async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError> {
        let g = self.state.lock().await;
        let mut rows: Vec<Revision> = g.revisions_of(self.space, path).cloned().collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.version));
        rows.truncate(limit as usize);
        Ok(rows)
    }

    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError> {
        let g = self.state.lock().await;
        let mut rows: Vec<RevisionMeta> = g
            .revisions_of(self.space, path)
            .map(|r| RevisionMeta {
                path: r.path.clone(),
                version: r.version,
                updated_at: r.updated_at,
                updated_by: r.updated_by.clone(),
                size: r.body.len() as i64,
            })
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.version));
        rows.truncate(limit as usize);
        Ok(rows)
    }

    async fn dump(&self, prefix: &str, page: &Page) -> Result<PageOut<DumpEntry>, CoreError> {
        let g = self.state.lock().await;
        let rows: Vec<DumpEntry> = after_cursor(&g, self.space, prefix, page.cursor.as_deref())
            .take(page.limit as usize + 1)
            .map(|n| DumpEntry {
                path: n.path.clone(),
                body: n.body.clone(),
            })
            .collect();
        Ok(PageOut::from_overfetch(rows, page.limit, |d| {
            d.path.as_str()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract_tests;

    #[async_trait]
    impl contract_tests::RowCounts for MemorySpaces {
        async fn counts(&self, space: SpaceId) -> (i64, i64) {
            let g = self.state.lock().await;
            let notes = g.notes.keys().filter(|(s, _)| *s == space).count();
            let revisions = g.revisions.iter().filter(|(s, _)| *s == space).count();
            (notes as i64, revisions as i64)
        }
    }

    #[tokio::test]
    async fn spaces_do_not_mix() {
        let spaces = MemorySpaces::default();
        contract_tests::spaces_do_not_mix(&spaces, &spaces, "mem").await;
        // the contract deleted both of its spaces: nothing is left anywhere
        let g = spaces.state.lock().await;
        assert!(g.spaces.is_empty() && g.notes.is_empty() && g.revisions.is_empty());
    }

    #[tokio::test]
    async fn spaces_are_managed_by_name() {
        contract_tests::space_management(&MemorySpaces::default(), "mem").await;
    }

    #[tokio::test]
    async fn listing_hint_matches_the_contract() {
        contract_tests::listing_hint(&MemorySpaces::default(), "mem").await;
    }

    #[tokio::test]
    async fn default_repo_is_usable() {
        let repo = MemoryNoteRepo::default();
        let p = NotePath::parse("n/a.md").unwrap();
        assert_eq!(repo.put(&p, "x", None, "t").await.unwrap().note.version, 1);
        assert_eq!(repo.get(&p).await.unwrap().unwrap().body, "x");
    }

    #[test]
    fn like_semantics() {
        assert!(sql_like("%/j.md", "projects/a/j.md", false));
        assert!(sql_like("projects/_/j.md", "projects/a/j.md", false));
        assert!(!sql_like("projects/_/j.md", "projects/ab/j.md", false));
        assert!(sql_like("50\\%", "50%", false));
        assert!(!sql_like("50\\%", "500", false));
        assert!(sql_like("PROJ%", "projects/x", true));
        assert!(!sql_like("PROJ%", "projects/x", false));
    }

    #[tokio::test]
    async fn search_survives_a_char_whose_lowercase_is_longer() {
        // U+023A is 2 bytes; its lowercase U+2C65 is 3, so offsets found in
        // the lowercased body drift from the original's.
        let repo = MemoryNoteRepo::default();
        let path = NotePath::parse("n/u.md").unwrap();
        let body = format!("{}needle after", "\u{23A}".repeat(100));
        repo.put(&path, &body, None, "t").await.unwrap();
        let page = Page::new(None, None).unwrap();
        let hits = repo.search("NEEDLE", "", &page).await.unwrap();
        assert_eq!(hits.items.len(), 1);
        assert!(hits.items[0].snippet.contains("needle after"));
        let hits = repo.search("\u{2C65}needle", "", &page).await.unwrap();
        assert_eq!(hits.items.len(), 1);
    }

    #[test]
    fn find_lowercase_maps_back_to_the_original_char() {
        assert_eq!(find_lowercase("\u{23A}\u{23A}x", "x"), Some(4));
        assert_eq!(find_lowercase("abc", "z"), None);
    }
}
