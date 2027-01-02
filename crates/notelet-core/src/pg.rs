//! The Postgres adapter. This is the only module that contains SQL.
//!
//! Three rules keep it safe and small:
//!
//! 1. **Identifiers come from allowlists, values are bound.** A filter's
//!    column and operator are rendered from [`crate::domain::Field::column`]
//!    and [`crate::domain::Op::sql`] (fixed strings); every value, prefix, cursor, limit and
//!    space id is a `$n` parameter. User input is never interpolated into SQL
//!    text.
//! 2. **Prefix and search use LIKE with `\` as escape.** The prefix and the
//!    search text are escaped with [`escape_like`] so `%` and `_` in them
//!    are literal; only the `like` / `ilike` filter ops hand the caller's
//!    pattern through verbatim, which is their point.
//!    The listing hint (`list` with a [`crate::domain::PrefixProbe`] and an
//!    empty page) follows the same rules: one statement, the prefix and the
//!    scan prefix escaped and bound, the limit
//!    ([`crate::domain::PrefixProbe::MAX_SCAN`]) bound, and no judgment in
//!    SQL (it returns whether the prefix has a note and the paths in path
//!    order; the domain decides what is near).
//! 3. **Every statement that touches `notes` or `revisions` carries
//!    `space_id = $n`**, subqueries and the lost-create check included, and
//!    `list`, `search` and `dump` put that condition first. The id comes from
//!    the repository (see below), never from an argument. This one is
//!    discipline, not structure: a struct holding an id does not make the SQL
//!    text mention it. The guard is the contract test in `contract_tests`,
//!    which runs against this adapter and the in-memory one.
//!
//! ## Spaces
//!
//! All spaces share two tables, `notes` and `revisions`, whose primary keys
//! start with `space_id`; `spaces` holds the id and the (unique, renamable)
//! name. The separation is **not physical**: it rests on the repository being
//! bound to one id and on the contract test. A space that must be physically
//! apart is a second store, or later another implementation of [`Spaces`],
//! which is why the mechanism sits behind that port. There is no row-level
//! security: a superuser bypasses it, a pooled connection would have to set
//! the space in every transaction, and for a handful of spaces the contract
//! test is the cheaper guard.
//!
//! [`PgSpaces`] is the entry to the database: it connects, migrates, owns the
//! pool and implements [`Spaces`]. [`PgNoteRepo`] holds a pool and a space id
//! and its constructor is crate-private, so the only way to get one is
//! [`Spaces::open`]; a repository without a space cannot be written. A write
//! that reaches a space deleted after its repository was bound fails the
//! foreign key `space_id` references; that error (and only that error) is
//! recognised here and answered as [`CoreError::SpaceNotFound`], not as a
//! storage failure, so a caller does not take it for a missing note.
//!
//! **Writes take the space's row lock first.** `put`, `append` and `delete`
//! open their transaction with `SELECT 1 FROM spaces WHERE id = $1 FOR KEY
//! SHARE` and only then lock the note (`FOR UPDATE`, below). Without it a
//! writer holds the note's row lock and then needs a `KEY SHARE` lock on the
//! `spaces` row for the foreign key of its revision insert, while
//! `DELETE FROM spaces` holds that row and its cascade waits for the note's
//! lock: each waits for the other and Postgres aborts one with `40P01`, which
//! would reach the caller as a storage failure. With the one order, spaces
//! before notes, a delete of the space waits for the writers in flight and
//! writers that start after it find the row gone. The same statement answers
//! a write into a deleted space before anything else is read, so a replace or
//! a delete there is `SpaceNotFound` too, not `NotFound`. The foreign-key
//! mapping above stays as the second line of defence. A rename takes a weaker
//! lock (it does not touch the key) and blocks no writer.
//!
//! ## Writes
//!
//! `put`, `append` and `delete` run in a transaction with
//! `SELECT ... FOR UPDATE` so the read of the current row and the write
//! cannot interleave with another writer. (A single-statement upsert would
//! not do for `append`: its "one past the highest revision" subquery reads
//! the statement snapshot, so after waiting on a concurrent `delete` it
//! could insert a version that the delete has just kept as a revision.)
//! When no row exists yet, two first appends can both reach the INSERT; the
//! loser gets a unique violation and retries once, finding the row. A `put`
//! without a version on a new path has the same race; its loser answers
//! [`CoreError::VersionConflict`] with the winner's version (if the winner
//! was deleted again before that read, the create is attempted once more;
//! only a second loss is [`CoreError::Contended`]).
//!
//! Every write stamps `updated_at` with `clock_timestamp()`, never `now()`
//! (the transaction start): a writer that waited on a note's row lock commits
//! after the one before it, so for one note `updated_at` follows `version`.
//! This is per note only; across notes it is not a change feed (a long
//! transaction on one note can commit after a reader saw a later stamp on
//! another).
//!
//! A note created at a path that still has revisions in its space (it was
//! deleted earlier) starts one past the highest of them, so its later
//! revisions never collide with the kept ones on `(space_id, path, version)`.

use std::sync::Arc;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgArgumentBuffer, PgPoolOptions, PgTypeInfo, PgValueFormat, PgValueRef};
use sqlx::{PgPool, Postgres, QueryBuilder, Row};

use crate::domain::{
    escape_like, DumpEntry, Excerpt, Filter, FilterValue, Listing, Note, NoteMeta, NotePath,
    NoteView, Page, PageOut, PrefixProbe, PrefixScan, Revision, RevisionMeta, SearchHit, Space,
    SpaceId, SpaceName,
};
use crate::error::CoreError;
use crate::port::{NoteRepo, OpenSpace, PutResult, Spaces};

fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.is_unique_violation())
}

fn is_foreign_key_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.is_foreign_key_violation())
}

/// The spaces of a Postgres database, and the way in: connect, migrate, open.
#[derive(Clone)]
pub struct PgSpaces {
    pool: PgPool,
}

#[derive(sqlx::FromRow)]
struct SpaceRow {
    id: i64,
    name: String,
}

impl SpaceRow {
    fn into_space(self) -> Result<Space, CoreError> {
        Ok(Space {
            id: SpaceId::new(self.id),
            name: SpaceName::parse(&self.name)?,
        })
    }
}

impl PgSpaces {
    /// Connect a small pool to `database_url`.
    pub async fn connect(database_url: &str) -> Result<Self, CoreError> {
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect(database_url)
            .await?;
        Ok(Self { pool })
    }

    /// Wrap an existing pool.
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Apply the embedded migrations (`migrations/`). Idempotent.
    pub async fn migrate(&self) -> Result<(), CoreError> {
        sqlx::migrate!("./migrations").run(&self.pool).await?;
        Ok(())
    }

    /// The pool, for health checks.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

#[async_trait]
impl Spaces for PgSpaces {
    async fn open(&self, name: &SpaceName) -> Result<OpenSpace, CoreError> {
        let row: Option<SpaceRow> = sqlx::query_as("SELECT id, name FROM spaces WHERE name = $1")
            .bind(name.as_str())
            .fetch_optional(&self.pool)
            .await?;
        let space = row
            .ok_or_else(|| CoreError::SpaceNotFound(name.to_string()))?
            .into_space()?;
        let repo = Arc::new(PgNoteRepo::new(self.pool.clone(), space.id));
        Ok(OpenSpace { space, repo })
    }

    /// Ordered by byte value of the name (`COLLATE "C"`), as the in-memory
    /// adapter orders, not by the database's collation.
    async fn list(&self) -> Result<Vec<Space>, CoreError> {
        let rows: Vec<SpaceRow> =
            sqlx::query_as("SELECT id, name FROM spaces ORDER BY name COLLATE \"C\"")
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter().map(SpaceRow::into_space).collect()
    }

    async fn create(&self, name: &SpaceName) -> Result<Space, CoreError> {
        let row: SpaceRow =
            sqlx::query_as("INSERT INTO spaces (name) VALUES ($1) RETURNING id, name")
                .bind(name.as_str())
                .fetch_one(&self.pool)
                .await
                .map_err(|e| {
                    if is_unique_violation(&e) {
                        CoreError::SpaceExists(name.to_string())
                    } else {
                        e.into()
                    }
                })?;
        row.into_space()
    }

    async fn rename(&self, from: &SpaceName, to: &SpaceName) -> Result<Space, CoreError> {
        let row: Option<SpaceRow> =
            sqlx::query_as("UPDATE spaces SET name = $2 WHERE name = $1 RETURNING id, name")
                .bind(from.as_str())
                .bind(to.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| {
                    if is_unique_violation(&e) {
                        CoreError::SpaceExists(to.to_string())
                    } else {
                        e.into()
                    }
                })?;
        row.ok_or_else(|| CoreError::SpaceNotFound(from.to_string()))?
            .into_space()
    }

    /// One statement; `ON DELETE CASCADE` removes the notes and revisions in
    /// the same transaction.
    async fn delete(&self, name: &SpaceName) -> Result<(), CoreError> {
        let done = sqlx::query("DELETE FROM spaces WHERE name = $1")
            .bind(name.as_str())
            .execute(&self.pool)
            .await?;
        if done.rows_affected() == 0 {
            return Err(CoreError::SpaceNotFound(name.to_string()));
        }
        Ok(())
    }
}

/// The notes of one space in Postgres. Made only by [`PgSpaces`] (through
/// [`Spaces::open`]); the space id it holds is in every statement it runs.
#[derive(Clone)]
pub struct PgNoteRepo {
    pool: PgPool,
    space: SpaceId,
}

/// Why one `append` attempt failed: `Exists` (another writer created the
/// note between our lock and our insert) is retried, the rest is final.
enum AppendError {
    Exists,
    Sql(sqlx::Error),
    Core(CoreError),
}

impl From<sqlx::Error> for AppendError {
    fn from(e: sqlx::Error) -> Self {
        AppendError::Sql(e)
    }
}

impl AppendError {
    fn into_core(self, path: &NotePath) -> CoreError {
        match self {
            AppendError::Exists => CoreError::Contended {
                path: path.to_string(),
            },
            AppendError::Sql(e) => e.into(),
            AppendError::Core(e) => e,
        }
    }
}

/// A [`Timestamp`] as a Postgres `timestamptz`. sqlx has no codec for jiff,
/// so this module has its own, and the type does not leave it.
///
/// A value that [`Timestamp`] cannot hold, `infinity` and `-infinity` among
/// them, is a decode error. Writing drops what is finer than a microsecond
/// toward 2000-01-01, as sqlx does for the time types it knows: a time before
/// 2000 moves later, not earlier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PgTimestamp(Timestamp);

/// The instant the binary form of `timestamptz` counts microseconds from:
/// 2000-01-01T00:00:00Z.
const PG_EPOCH: Timestamp = Timestamp::constant(946_684_800, 0);

/// The object id of `timestamptz`.
const TIMESTAMPTZ_OID: Oid = Oid(1184);

impl PgTimestamp {
    /// From the binary form.
    fn from_micros(micros: i64) -> Result<Self, BoxDynError> {
        let instant = PG_EPOCH.checked_add(SignedDuration::from_micros(micros))?;
        Ok(Self(instant))
    }

    /// The binary form.
    fn micros(self) -> Result<i64, BoxDynError> {
        // `as_micros` drops the rest toward zero, that is toward `PG_EPOCH`.
        Ok(i64::try_from(self.0.duration_since(PG_EPOCH).as_micros())?)
    }

    /// From the text form, `2026-01-02 03:04:05.5+00`: the offset is that of
    /// the session's time zone.
    fn from_text(text: &str) -> Result<Self, BoxDynError> {
        Ok(Self(Timestamp::strptime(
            "%Y-%m-%d %H:%M:%S%.f%:::z",
            text,
        )?))
    }
}

impl sqlx::Type<Postgres> for PgTimestamp {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(TIMESTAMPTZ_OID)
    }
}

impl<'q> sqlx::Encode<'q, Postgres> for PgTimestamp {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <i64 as sqlx::Encode<Postgres>>::encode(self.micros()?, buf)
    }

    fn size_hint(&self) -> usize {
        std::mem::size_of::<i64>()
    }
}

impl<'r> sqlx::Decode<'r, Postgres> for PgTimestamp {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            PgValueFormat::Binary => {
                Self::from_micros(<i64 as sqlx::Decode<Postgres>>::decode(value)?)
            }
            PgValueFormat::Text => Self::from_text(value.as_str()?),
        }
    }
}

#[derive(sqlx::FromRow)]
struct NoteRow {
    path: String,
    body: String,
    version: i64,
    updated_at: PgTimestamp,
    updated_by: String,
}

impl NoteRow {
    fn into_note(self) -> Result<Note, CoreError> {
        Ok(Note {
            path: NotePath::parse(&self.path)?,
            body: self.body,
            version: self.version,
            updated_at: self.updated_at.0,
            updated_by: self.updated_by,
        })
    }
}

impl PgNoteRepo {
    /// The notes of `space`. Crate-private on purpose: the id must come from
    /// [`PgSpaces`], so a repository is never made for a space nobody looked up.
    pub(crate) fn new(pool: PgPool, space: SpaceId) -> Self {
        Self { pool, space }
    }

    /// The space id as the bound parameter every statement starts with.
    fn space_id(&self) -> i64 {
        self.space.get()
    }

    /// A write found the space it is bound to gone.
    fn space_gone(&self) -> CoreError {
        CoreError::SpaceNotFound(format!("id {}", self.space))
    }

    /// An error from a statement that inserts into `notes` or `revisions`:
    /// a foreign key violation there means the space was deleted after this
    /// repository was bound (the only foreign key those tables have), which
    /// is [`CoreError::SpaceNotFound`]; anything else is a storage failure.
    fn write_error(&self, e: sqlx::Error) -> CoreError {
        if is_foreign_key_violation(&e) {
            self.space_gone()
        } else {
            e.into()
        }
    }

    /// Copy the current row into `revisions` under its own version.
    async fn keep_revision(
        &self,
        tx: &mut sqlx::Transaction<'_, Postgres>,
        cur: &NoteRow,
    ) -> Result<(), CoreError> {
        sqlx::query(
            "INSERT INTO revisions (space_id, path, version, body, updated_at, updated_by) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(self.space_id())
        .bind(&cur.path)
        .bind(cur.version)
        .bind(&cur.body)
        .bind(cur.updated_at)
        .bind(&cur.updated_by)
        .execute(&mut **tx)
        .await
        .map_err(|e| self.write_error(e))?;
        Ok(())
    }

    /// The error for a `put` that lost the race to create `path`: the
    /// version the winner wrote, read after our transaction is gone. If the
    /// winner has been deleted again in the meantime there is nothing to
    /// name, and [`CoreError::Contended`] comes back for the caller to retry
    /// the create.
    async fn lost_create(&self, path: &NotePath) -> CoreError {
        let current: Result<Option<i64>, sqlx::Error> =
            sqlx::query_scalar("SELECT version FROM notes WHERE space_id = $1 AND path = $2")
                .bind(self.space_id())
                .bind(path.as_str())
                .fetch_optional(&self.pool)
                .await;
        match current {
            Ok(Some(current)) => CoreError::VersionConflict {
                path: path.to_string(),
                expected: None,
                current,
            },
            Ok(None) => CoreError::Contended {
                path: path.to_string(),
            },
            Err(e) => e.into(),
        }
    }

    /// First statement of every write transaction: take a `KEY SHARE` lock on
    /// this space's row in `spaces`, or find it gone. See "Spaces" in the
    /// module doc for why it must come before the note's own row lock.
    async fn lock_space(&self, tx: &mut sqlx::Transaction<'_, Postgres>) -> Result<(), CoreError> {
        let found: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM spaces WHERE id = $1 FOR KEY SHARE")
                .bind(self.space_id())
                .fetch_optional(&mut **tx)
                .await?;
        match found {
            Some(_) => Ok(()),
            None => Err(self.space_gone()),
        }
    }

    /// Lock and read the current row of `path` in this space.
    async fn lock_note(
        &self,
        tx: &mut sqlx::Transaction<'_, Postgres>,
        path: &NotePath,
    ) -> Result<Option<NoteRow>, sqlx::Error> {
        sqlx::query_as(
            "SELECT path, body, version, updated_at, updated_by FROM notes \
             WHERE space_id = $1 AND path = $2 FOR UPDATE",
        )
        .bind(self.space_id())
        .bind(path.as_str())
        .fetch_optional(&mut **tx)
        .await
    }

    /// One `put` attempt; [`CoreError::Contended`] means a create lost its
    /// race and the winner is already gone.
    async fn put_once(
        &self,
        path: &NotePath,
        body: &str,
        expected: Option<i64>,
        by: &str,
    ) -> Result<PutResult, CoreError> {
        let mut tx = self.pool.begin().await?;
        self.lock_space(&mut tx).await?;
        let current = self.lock_note(&mut tx, path).await?;

        let row: NoteRow = match (expected, current) {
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
                tx.commit().await?;
                return Ok(PutResult {
                    note: cur.into_note()?,
                    changed: false,
                });
            }
            (None, None) => {
                match sqlx::query_as(
                    "INSERT INTO notes (space_id, path, body, version, updated_at, updated_by) \
                     VALUES ($1, $2, $3, (SELECT coalesce(max(version), 0) + 1 FROM revisions WHERE space_id = $1 AND path = $2), clock_timestamp(), $4) \
                     RETURNING path, body, version, updated_at, updated_by",
                )
                .bind(self.space_id())
                .bind(path.as_str())
                .bind(body)
                .bind(by)
                .fetch_one(&mut *tx)
                .await
                {
                    Ok(row) => row,
                    Err(e) if is_unique_violation(&e) => {
                        // Another create won the race for this path. Roll
                        // back, read what it wrote, and answer as if the
                        // note had existed when we looked.
                        drop(tx);
                        return Err(self.lost_create(path).await);
                    }
                    Err(e) => return Err(self.write_error(e)),
                }
            }
            (Some(_), Some(cur)) => {
                self.keep_revision(&mut tx, &cur).await?;
                sqlx::query_as(
                    "UPDATE notes SET body = $3, version = version + 1, updated_at = clock_timestamp(), updated_by = $4 \
                     WHERE space_id = $1 AND path = $2 RETURNING path, body, version, updated_at, updated_by",
                )
                .bind(self.space_id())
                .bind(path.as_str())
                .bind(body)
                .bind(by)
                .fetch_one(&mut *tx)
                .await?
            }
        };
        tx.commit().await?;
        Ok(PutResult {
            note: row.into_note()?,
            changed: true,
        })
    }

    /// One `append` attempt in its own transaction: lock the row, then
    /// either create it at one past the highest kept revision, or extend
    /// its body (a newline in between unless the body is empty or already
    /// ends with one) and bump the version.
    async fn append_once(
        &self,
        path: &NotePath,
        text: &str,
        by: &str,
    ) -> Result<Note, AppendError> {
        let mut tx = self.pool.begin().await?;
        self.lock_space(&mut tx).await.map_err(AppendError::Core)?;
        let current = self.lock_note(&mut tx, path).await?;
        let row: NoteRow = match current {
            None => sqlx::query_as(
                "INSERT INTO notes (space_id, path, body, version, updated_at, updated_by) \
                 VALUES ($1, $2, $3, (SELECT coalesce(max(version), 0) + 1 FROM revisions WHERE space_id = $1 AND path = $2), clock_timestamp(), $4) \
                 RETURNING path, body, version, updated_at, updated_by",
            )
            .bind(self.space_id())
            .bind(path.as_str())
            .bind(text)
            .bind(by)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| {
                if is_unique_violation(&e) {
                    AppendError::Exists
                } else if is_foreign_key_violation(&e) {
                    AppendError::Core(self.space_gone())
                } else {
                    AppendError::Sql(e)
                }
            })?,
            Some(cur) => {
                let mut body = cur.body;
                if !body.is_empty() && !body.ends_with('\n') {
                    body.push('\n');
                }
                body.push_str(text);
                sqlx::query_as(
                    "UPDATE notes SET body = $3, version = version + 1, updated_at = clock_timestamp(), updated_by = $4 \
                     WHERE space_id = $1 AND path = $2 RETURNING path, body, version, updated_at, updated_by",
                )
                .bind(self.space_id())
                .bind(path.as_str())
                .bind(&body)
                .bind(by)
                .fetch_one(&mut *tx)
                .await?
            }
        };
        tx.commit().await?;
        row.into_note().map_err(AppendError::Core)
    }

    fn push_prefix_and_cursor(qb: &mut QueryBuilder<Postgres>, prefix: &str, cursor: Option<&str>) {
        if !prefix.is_empty() {
            qb.push(" AND path LIKE ")
                .push_bind(format!("{}%", escape_like(prefix)))
                .push(" ESCAPE '\\'");
        }
        if let Some(c) = cursor {
            qb.push(" AND path > ").push_bind(c.to_string());
        }
    }
}

#[async_trait]
impl NoteRepo for PgNoteRepo {
    async fn get(&self, path: &NotePath) -> Result<Option<Note>, CoreError> {
        let row: Option<NoteRow> = sqlx::query_as(
            "SELECT path, body, version, updated_at, updated_by FROM notes \
             WHERE space_id = $1 AND path = $2",
        )
        .bind(self.space_id())
        .bind(path.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(NoteRow::into_note).transpose()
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
        // A create that lost its race to a note that was deleted again
        // before we could read it finds the path empty: create once more,
        // as `append` does. Only a second loss is `Contended`.
        match self.put_once(path, body, expected, by).await {
            Err(CoreError::Contended { .. }) => self.put_once(path, body, expected, by).await,
            r => r,
        }
    }

    async fn delete(
        &self,
        path: &NotePath,
        expected: i64,
        _by: &str, // not recorded: the kept revision names the last writer
    ) -> Result<Note, CoreError> {
        let mut tx = self.pool.begin().await?;
        self.lock_space(&mut tx).await?;
        let current = self.lock_note(&mut tx, path).await?;
        let Some(cur) = current else {
            return Err(CoreError::NotFound(path.to_string()));
        };
        if cur.version != expected {
            return Err(CoreError::VersionConflict {
                path: path.to_string(),
                expected: Some(expected),
                current: cur.version,
            });
        }
        self.keep_revision(&mut tx, &cur).await?;
        sqlx::query("DELETE FROM notes WHERE space_id = $1 AND path = $2")
            .bind(self.space_id())
            .bind(path.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        cur.into_note()
    }

    async fn append(&self, path: &NotePath, text: &str, by: &str) -> Result<Note, CoreError> {
        // A first append races another first append on the INSERT; the loser
        // sees a unique violation, and on the retry the row exists and is
        // locked like any other.
        match self.append_once(path, text, by).await {
            Err(AppendError::Exists) => match self.append_once(path, text, by).await {
                Err(AppendError::Exists) => Err(CoreError::Contended {
                    path: path.to_string(),
                }),
                r => r.map_err(|e| e.into_core(path)),
            },
            r => r.map_err(|e| e.into_core(path)),
        }
    }

    async fn list(
        &self,
        prefix: &str,
        filters: &[Filter],
        page: &Page,
        probe: Option<&PrefixProbe>,
    ) -> Result<Listing, CoreError> {
        let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
            "SELECT path, version, updated_at, updated_by, octet_length(body)::bigint AS size FROM notes WHERE space_id = ",
        );
        qb.push_bind(self.space_id());
        Self::push_prefix_and_cursor(&mut qb, prefix, page.cursor.as_deref());
        for f in filters {
            qb.push(" AND ")
                .push(f.field.column())
                .push(" ")
                .push(f.op.sql())
                .push(" ");
            match &f.value {
                FilterValue::Text(v) => {
                    qb.push_bind(v.clone());
                    if f.op.is_pattern() {
                        qb.push(" ESCAPE '\\'");
                    }
                }
                FilterValue::Time(t) => {
                    qb.push_bind(PgTimestamp(*t));
                }
            }
        }
        qb.push(" ORDER BY path LIMIT ")
            .push_bind(i64::from(page.limit) + 1);
        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(NoteMeta {
                path: NotePath::parse(r.try_get::<String, _>("path")?.as_str())?,
                version: r.try_get("version")?,
                updated_at: r.try_get::<PgTimestamp, _>("updated_at")?.0,
                updated_by: r.try_get("updated_by")?,
                size: r.try_get("size")?,
            });
        }
        let out = PageOut::from_overfetch(out, page.limit, |m| m.path.as_str());
        match probe {
            Some(probe) if out.items.is_empty() => {
                // Facts only, in one statement: whether any note of this
                // space starts with the prefix (no filters, no cursor), and
                // the paths under the scan prefix in path order. Always one
                // row. `PrefixProbe::hint` does the judging.
                let row = sqlx::query(
                    "SELECT EXISTS (SELECT 1 FROM notes WHERE space_id = $1 AND path LIKE $2 ESCAPE '\\') AS occupied, \
                            coalesce(array_agg(p.path ORDER BY p.path), ARRAY[]::text[]) AS paths \
                     FROM (SELECT path FROM notes WHERE space_id = $1 AND path LIKE $3 ESCAPE '\\' \
                           ORDER BY path LIMIT $4) p",
                )
                .bind(self.space_id())
                .bind(format!("{}%", escape_like(prefix)))
                .bind(format!("{}%", escape_like(&probe.scan_prefix())))
                .bind(i64::from(PrefixProbe::MAX_SCAN))
                .fetch_one(&self.pool)
                .await?;
                let scan = PrefixScan::new(row.try_get("occupied")?, row.try_get("paths")?);
                Ok(Listing::empty(probe.hint(scan)))
            }
            _ => Ok(Listing::of_page(out)),
        }
    }

    /// Case folding (`ILIKE`, `lower()`) follows the database's `LC_CTYPE`;
    /// under `C` non-ASCII letters do not fold, unlike the in-memory adapter.
    async fn search(
        &self,
        text: &str,
        prefix: &str,
        page: &Page,
    ) -> Result<PageOut<SearchHit>, CoreError> {
        let pattern = format!("%{}%", escape_like(text));
        let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
            "SELECT path, updated_at, \
               substr(body, greatest(position(lower(",
        );
        qb.push_bind(text.to_string())
            .push(") in lower(body)) - 60, 1), 200) AS snippet FROM notes WHERE space_id = ")
            .push_bind(self.space_id())
            .push(" AND (path ILIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR body ILIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\')");
        Self::push_prefix_and_cursor(&mut qb, prefix, page.cursor.as_deref());
        qb.push(" ORDER BY path LIMIT ")
            .push_bind(i64::from(page.limit) + 1);
        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(SearchHit {
                path: NotePath::parse(r.try_get::<String, _>("path")?.as_str())?,
                snippet: r.try_get("snippet")?,
                updated_at: r.try_get::<PgTimestamp, _>("updated_at")?.0,
            });
        }
        Ok(PageOut::from_overfetch(out, page.limit, |h| {
            h.path.as_str()
        }))
    }

    async fn history(&self, path: &NotePath, limit: u32) -> Result<Vec<Revision>, CoreError> {
        let rows: Vec<NoteRow> = sqlx::query_as(
            "SELECT path, body, version, updated_at, updated_by FROM revisions \
             WHERE space_id = $1 AND path = $2 ORDER BY version DESC LIMIT $3",
        )
        .bind(self.space_id())
        .bind(path.as_str())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Revision {
                    path: NotePath::parse(&r.path)?,
                    version: r.version,
                    body: r.body,
                    updated_at: r.updated_at.0,
                    updated_by: r.updated_by,
                })
            })
            .collect()
    }

    async fn history_meta(
        &self,
        path: &NotePath,
        limit: u32,
    ) -> Result<Vec<RevisionMeta>, CoreError> {
        let rows = sqlx::query(
            "SELECT path, version, updated_at, updated_by, octet_length(body)::bigint AS size \
             FROM revisions WHERE space_id = $1 AND path = $2 ORDER BY version DESC LIMIT $3",
        )
        .bind(self.space_id())
        .bind(path.as_str())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(RevisionMeta {
                path: NotePath::parse(r.try_get::<String, _>("path")?.as_str())?,
                version: r.try_get("version")?,
                updated_at: r.try_get::<PgTimestamp, _>("updated_at")?.0,
                updated_by: r.try_get("updated_by")?,
                size: r.try_get("size")?,
            });
        }
        Ok(out)
    }

    async fn dump(&self, prefix: &str, page: &Page) -> Result<PageOut<DumpEntry>, CoreError> {
        let mut qb: QueryBuilder<Postgres> =
            QueryBuilder::new("SELECT path, body FROM notes WHERE space_id = ");
        qb.push_bind(self.space_id());
        Self::push_prefix_and_cursor(&mut qb, prefix, page.cursor.as_deref());
        qb.push(" ORDER BY path LIMIT ")
            .push_bind(i64::from(page.limit) + 1);
        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(DumpEntry {
                path: NotePath::parse(r.try_get::<String, _>("path")?.as_str())?,
                body: r.try_get("body")?,
            });
        }
        Ok(PageOut::from_overfetch(out, page.limit, |d| {
            d.path.as_str()
        }))
    }
}

/// Tests against a real Postgres. Each skips (passes trivially) unless
/// `NOTELET_TEST_DATABASE_URL` is set; `just test-pg` and `just test-pg-local`
/// set it. They live in this module because [`PgNoteRepo::new`] is
/// crate-private. They share one database, so each uses space names of its
/// own (`contract_tests` takes a tag).
#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract_tests;
    use sqlx::postgres::PgConnectOptions;

    fn test_url() -> Option<String> {
        let url = std::env::var("NOTELET_TEST_DATABASE_URL").ok();
        if url.is_none() {
            eprintln!("NOTELET_TEST_DATABASE_URL not set; skipping Postgres test");
        }
        url
    }

    async fn migrated(url: &str) -> PgSpaces {
        let spaces = PgSpaces::connect(url).await.expect("connect");
        spaces.migrate().await.expect("migrate");
        spaces
    }

    #[async_trait]
    impl contract_tests::RowCounts for PgSpaces {
        async fn counts(&self, space: SpaceId) -> (i64, i64) {
            let notes = sqlx::query_scalar("SELECT count(*) FROM notes WHERE space_id = $1")
                .bind(space.get())
                .fetch_one(self.pool())
                .await
                .unwrap();
            let revisions =
                sqlx::query_scalar("SELECT count(*) FROM revisions WHERE space_id = $1")
                    .bind(space.get())
                    .fetch_one(self.pool())
                    .await
                    .unwrap();
            (notes, revisions)
        }
    }

    #[test]
    fn timestamptz_counts_microseconds_from_2000() {
        let at = |second, nanos| PgTimestamp(Timestamp::constant(second, nanos));
        for (instant, micros) in [
            (at(0, 0), -946_684_800_000_000),
            (at(946_684_800, 0), 0),
            (at(946_684_800, 999_999_000), 999_999),
            // finer than a microsecond is dropped toward 2000-01-01, from
            // either side of it
            (at(946_684_800, 1_999), 1),
            (at(946_684_799, 999_999_500), 0),
            (at(946_684_799, 999_998_500), -1),
        ] {
            assert_eq!(instant.micros().unwrap(), micros, "{instant:?}");
        }
        assert_eq!(
            PgTimestamp::from_micros(-946_684_800_000_000).unwrap(),
            at(0, 0)
        );
        assert_eq!(PgTimestamp::from_micros(0).unwrap(), at(946_684_800, 0));
        assert_eq!(
            PgTimestamp::from_micros(-1).unwrap(),
            at(946_684_799, 999_999_000)
        );
        // `infinity` and `-infinity`
        assert!(PgTimestamp::from_micros(i64::MAX).is_err());
        assert!(PgTimestamp::from_micros(i64::MIN).is_err());
    }

    #[test]
    fn timestamptz_text_is_read_in_any_time_zone() {
        // 2026-01-02T03:04:05Z
        let second = 1_767_323_045;
        for (text, nanos) in [
            ("2026-01-02 03:04:05+00", 0),
            ("2026-01-02 03:04:05.123456+00", 123_456_000),
            ("2026-01-02 12:04:05.5+09", 500_000_000),
            ("2026-01-02 08:34:05+05:30", 0),
            ("2026-01-01 23:34:05-03:30", 0),
        ] {
            assert_eq!(
                PgTimestamp::from_text(text).unwrap(),
                PgTimestamp(Timestamp::constant(second, nanos)),
                "{text:?}"
            );
        }
        assert!(PgTimestamp::from_text("infinity").is_err());
        assert!(PgTimestamp::from_text("-infinity").is_err());
    }

    #[tokio::test]
    async fn timestamptz_goes_to_postgres_and_back() {
        let Some(url) = test_url() else { return };
        let spaces = PgSpaces::connect(&url).await.expect("connect");
        // the binary form, both ways
        let sent = PgTimestamp(Timestamp::constant(946_684_799, 123_456_000));
        let back: PgTimestamp = sqlx::query_scalar("SELECT $1::timestamptz")
            .bind(sent)
            .fetch_one(spaces.pool())
            .await
            .unwrap();
        assert_eq!(back, sent);
        // the text form, which the simple query protocol answers with
        let row = sqlx::raw_sql("SELECT '2026-01-02 03:04:05.123456+00'::timestamptz")
            .fetch_one(spaces.pool())
            .await
            .unwrap();
        assert_eq!(
            row.try_get::<PgTimestamp, _>(0).unwrap(),
            PgTimestamp(Timestamp::constant(1_767_323_045, 123_456_000))
        );
        let infinity: Result<PgTimestamp, _> = sqlx::query_scalar("SELECT 'infinity'::timestamptz")
            .fetch_one(spaces.pool())
            .await;
        assert!(infinity.is_err());
    }

    #[tokio::test]
    async fn spaces_do_not_mix() {
        let Some(url) = test_url() else { return };
        let spaces = migrated(&url).await;
        let tag = format!("ct{}", std::process::id());
        contract_tests::spaces_do_not_mix(&spaces, &spaces, &tag).await;
    }

    #[tokio::test]
    async fn listing_hint_matches_the_contract() {
        let Some(url) = test_url() else { return };
        let spaces = migrated(&url).await;
        let tag = format!("ch{}", std::process::id());
        contract_tests::listing_hint(&spaces, &tag).await;
    }

    #[tokio::test]
    async fn spaces_are_managed_by_name() {
        let Some(url) = test_url() else { return };
        let spaces = migrated(&url).await;
        let tag = format!("cm{}", std::process::id());
        contract_tests::space_management(&spaces, &tag).await;
    }

    /// A write that reaches a space deleted under a running process is a
    /// `SpaceNotFound`, not a storage error, and leaves nothing behind.
    #[tokio::test]
    async fn write_into_a_deleted_space_is_space_not_found() {
        let Some(url) = test_url() else { return };
        let spaces = migrated(&url).await;
        let name = SpaceName::parse(&format!("cd{}", std::process::id())).unwrap();
        let _ = spaces.delete(&name).await;
        spaces.create(&name).await.unwrap();
        let opened = spaces.open(&name).await.unwrap();
        let p = NotePath::parse("n/late.md").unwrap();
        opened.repo.put(&p, "first", None, "t").await.unwrap();
        spaces.delete(&name).await.unwrap();

        // every kind of write, including a replace and a delete of a note
        // that went with the space, is a SpaceNotFound that names the id
        let errors = [
            opened.repo.put(&p, "late", None, "t").await.map(|_| ()),
            opened.repo.put(&p, "late", Some(1), "t").await.map(|_| ()),
            opened.repo.append(&p, "late", "t").await.map(|_| ()),
            opened.repo.delete(&p, 1, "t").await.map(|_| ()),
        ];
        for r in errors {
            let e = r.unwrap_err();
            assert!(matches!(e, CoreError::SpaceNotFound(_)), "{e:?}");
            assert!(
                e.to_string().contains(&format!("id {}", opened.space.id)),
                "{e}"
            );
        }
        // reads of a deleted space are empty, not an error
        assert_eq!(opened.repo.get(&p).await.unwrap(), None);
    }

    /// The second line of defence: if an insert does reach the foreign key
    /// (the space lock in the write path makes that unlikely), the SQLSTATE
    /// is still answered as `SpaceNotFound`, and any other error is not.
    #[tokio::test]
    async fn a_foreign_key_violation_is_space_not_found() {
        let Some(url) = test_url() else { return };
        let spaces = migrated(&url).await;
        let name = SpaceName::parse(&format!("cf{}", std::process::id())).unwrap();
        let _ = spaces.delete(&name).await;
        let made = spaces.create(&name).await.unwrap();
        spaces.delete(&name).await.unwrap();
        let repo = PgNoteRepo::new(spaces.pool().clone(), made.id);

        let fk = sqlx::query(
            "INSERT INTO notes (space_id, path, body, version, updated_by) VALUES ($1, 'n/x.md', 'x', 1, 't')",
        )
        .bind(made.id.get())
        .execute(spaces.pool())
        .await
        .unwrap_err();
        assert!(matches!(repo.write_error(fk), CoreError::SpaceNotFound(_)));
        // a different failure of the same statement is a storage error
        let unrelated = sqlx::query("SELECT 1/0")
            .execute(spaces.pool())
            .await
            .unwrap_err();
        assert!(matches!(repo.write_error(unrelated), CoreError::Storage(_)));
    }

    /// Writers replace and delete notes while the space is deleted under
    /// them. Every one of them must end with `SpaceNotFound`; a deadlock
    /// between the note's row lock and the space's (Postgres aborts one side
    /// with `40P01`) would show up here as a `Storage` error.
    #[tokio::test]
    async fn deleting_a_space_under_running_writers_ends_them_with_space_not_found() {
        let Some(url) = test_url() else { return };
        let spaces = migrated(&url).await;
        let name = SpaceName::parse(&format!("cw{}", std::process::id())).unwrap();
        let _ = spaces.delete(&name).await;

        async fn step(repo: &dyn NoteRepo, p: &NotePath, i: u32) -> Result<(), CoreError> {
            match repo.get(p).await? {
                None => drop(repo.put(p, &format!("b{i}"), None, "t").await?),
                Some(n) if matches!(i % 3, 0) => drop(repo.delete(p, n.version, "t").await?),
                Some(n) => drop(repo.put(p, &format!("b{i}"), Some(n.version), "t").await?),
            }
            Ok(())
        }

        for round in 0..15u64 {
            spaces.create(&name).await.unwrap();
            let repo = spaces.open(&name).await.unwrap().repo;
            let mut writers = Vec::new();
            for t in 0..8 {
                let repo = repo.clone();
                writers.push(tokio::spawn(async move {
                    let p = NotePath::parse(&format!("n/w{t}.md")).unwrap();
                    let mut i = 0;
                    loop {
                        i += 1;
                        if let Err(e) = step(&*repo, &p, i).await {
                            return e;
                        }
                    }
                }));
            }
            tokio::time::sleep(std::time::Duration::from_millis(10 + round * 3)).await;
            spaces.delete(&name).await.unwrap();
            for w in writers {
                let e = tokio::time::timeout(std::time::Duration::from_secs(30), w)
                    .await
                    .expect("a writer hung")
                    .unwrap();
                assert!(
                    matches!(e, CoreError::SpaceNotFound(_)),
                    "round {round}: {}",
                    e.chain()
                );
            }
        }
    }

    /// `lost_create` names the version of the note that won a create race,
    /// and it must look in its own space only: while space A holds the path,
    /// a repository of space B finds nothing of it.
    #[tokio::test]
    async fn lost_create_reads_its_own_space_only() {
        let Some(url) = test_url() else { return };
        let spaces = migrated(&url).await;
        let tag = std::process::id();
        let (a, b) = (
            SpaceName::parse(&format!("lca{tag}")).unwrap(),
            SpaceName::parse(&format!("lcb{tag}")).unwrap(),
        );
        for name in [&a, &b] {
            let _ = spaces.delete(name).await;
        }
        let a = spaces.create(&a).await.unwrap();
        let b = spaces.create(&b).await.unwrap();
        let p = NotePath::parse("n/race.md").unwrap();
        let in_a = spaces.open(&a.name).await.unwrap();
        in_a.repo.put(&p, "held by a", None, "t").await.unwrap();

        let of_a = PgNoteRepo::new(spaces.pool().clone(), a.id);
        let of_b = PgNoteRepo::new(spaces.pool().clone(), b.id);
        // sanity: the repository of A does see its own note
        assert!(matches!(
            of_a.lost_create(&p).await,
            CoreError::VersionConflict {
                current: 1,
                expected: None,
                ..
            }
        ));
        // B has no such note, so there is no winner to name
        let seen_from_b = of_b.lost_create(&p).await;
        assert!(
            matches!(seen_from_b, CoreError::Contended { .. }),
            "{seen_from_b:?}"
        );

        spaces.delete(&a.name).await.unwrap();
        spaces.delete(&b.name).await.unwrap();
    }

    /// 0001 with rows, then 0002: every row is in `default`, keys and history
    /// are kept, the key leads with `space_id`, no default remains. Runs in a
    /// schema of its own so the shared tables are not touched.
    #[tokio::test]
    async fn migration_files_every_existing_row_under_default() {
        let Some(url) = test_url() else { return };
        // The schema name is built from the process id only (an identifier
        // cannot be a bound parameter); it is never input.
        let schema = format!("notelet_mig_{}", std::process::id());
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}"
        )))
        .execute(&admin)
        .await
        .unwrap();

        let options: PgConnectOptions = url.parse().unwrap();
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options.options([("search_path", schema.as_str())]))
            .await
            .unwrap();

        // the schema of 0001, with rows: two notes, three revisions (one of
        // a note that no longer exists)
        sqlx::raw_sql(include_str!("../migrations/0001_notes.sql"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO notes (path, body, version, updated_by) VALUES \
               ('n/a.md', 'alpha-3', 3, 'u1'), ('n/b.md', 'beta-1', 1, 'u2'); \
             INSERT INTO revisions (path, version, body, updated_at, updated_by) VALUES \
               ('n/a.md', 1, 'alpha-1', now(), 'u1'), ('n/a.md', 2, 'alpha-2', now(), 'u1'), \
               ('n/dead.md', 4, 'dead-4', now(), 'u3')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let notes_sql =
            "SELECT path, body, version, updated_at, updated_by FROM notes ORDER BY path";
        let revisions_sql = "SELECT path, body, version, updated_at, updated_by FROM revisions \
                             ORDER BY path, version";
        let before_notes: Vec<NoteRow> = sqlx::query_as(notes_sql).fetch_all(&pool).await.unwrap();
        let before_revisions: Vec<NoteRow> = sqlx::query_as(revisions_sql)
            .fetch_all(&pool)
            .await
            .unwrap();
        let as_notes = |rows: Vec<NoteRow>| -> Vec<Note> {
            rows.into_iter().map(|r| r.into_note().unwrap()).collect()
        };
        let (before_notes, before_revisions) = (as_notes(before_notes), as_notes(before_revisions));
        assert_eq!((before_notes.len(), before_revisions.len()), (2, 3));

        sqlx::raw_sql(include_str!("../migrations/0002_spaces.sql"))
            .execute(&pool)
            .await
            .unwrap();

        // one space, `default`, and every row in it, unchanged
        let spaces = PgSpaces::from_pool(pool.clone());
        let listed = spaces.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name.as_str(), "default");
        let default_id = listed[0].id;
        for table in ["notes", "revisions"] {
            let sql = if table == "notes" {
                "SELECT count(*) FROM notes WHERE space_id <> $1"
            } else {
                "SELECT count(*) FROM revisions WHERE space_id <> $1"
            };
            let elsewhere: i64 = sqlx::query_scalar(sql)
                .bind(default_id.get())
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(elsewhere, 0, "{table}: a row is outside `default`");
        }
        let after_notes: Vec<NoteRow> = sqlx::query_as(notes_sql).fetch_all(&pool).await.unwrap();
        let after_revisions: Vec<NoteRow> = sqlx::query_as(revisions_sql)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(as_notes(after_notes), before_notes);
        assert_eq!(as_notes(after_revisions), before_revisions);

        // no column default is left on `space_id`; it is NOT NULL and leads the key
        for table in ["notes", "revisions"] {
            let (default, nullable): (Option<String>, String) = sqlx::query_as(
                "SELECT column_default, is_nullable FROM information_schema.columns \
                 WHERE table_schema = $1 AND table_name = $2 AND column_name = 'space_id'",
            )
            .bind(&schema)
            .bind(table)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(default, None, "{table}.space_id kept a default");
            assert_eq!(nullable, "NO");
            let key: Vec<String> = sqlx::query_scalar(
                "SELECT column_name::text FROM information_schema.key_column_usage \
                 WHERE table_schema = $1 AND table_name = $2 AND constraint_name = $3 \
                 ORDER BY ordinal_position",
            )
            .bind(&schema)
            .bind(table)
            .bind(format!("{table}_pkey"))
            .fetch_all(&pool)
            .await
            .unwrap();
            let want: &[&str] = if table == "notes" {
                &["space_id", "path"]
            } else {
                &["space_id", "path", "version"]
            };
            assert_eq!(key, want, "{table}: primary key");
        }

        // and it works: the old note continues its version, its history is
        // readable, and another space may hold the same path
        let default = spaces.open(&listed[0].name).await.unwrap();
        let a = NotePath::parse("n/a.md").unwrap();
        let put = default.repo.put(&a, "alpha-4", Some(3), "t").await.unwrap();
        assert_eq!(put.note.version, 4);
        let h = default.repo.history(&a, 50).await.unwrap();
        assert_eq!(h.iter().map(|r| r.version).collect::<Vec<_>>(), [3, 2, 1]);
        let dead = NotePath::parse("n/dead.md").unwrap();
        let reborn = default
            .repo
            .put(&dead, "dead-again", None, "t")
            .await
            .unwrap();
        assert_eq!(
            reborn.note.version, 5,
            "a re-created note continues past its revisions"
        );
        let other = spaces
            .create(&SpaceName::parse("other").unwrap())
            .await
            .unwrap();
        let other = spaces.open(&other.name).await.unwrap();
        assert_eq!(
            other
                .repo
                .put(&a, "x", None, "t")
                .await
                .unwrap()
                .note
                .version,
            1
        );

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&admin)
            .await
            .unwrap();
    }
}
