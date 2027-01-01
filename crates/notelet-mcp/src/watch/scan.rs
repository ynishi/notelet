//! One round: walk the root, judge each file with [`super::decide`], send
//! what changed, and record it. The walk, the reads and the writes of the
//! record block, so they run on `spawn_blocking`.

use std::collections::BTreeMap;
use std::fs::Metadata;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use notelet_core::domain::sha256_hex;
use notelet_core::{CoreError, History, NotePath, NoteService};

use super::decide::{
    after_read, before_read, delivery, held_back, on_review, reconcile, space_match, AfterRead,
    BeforeRead, Delivery, OnReview, Reconciled, Refusal, SpaceMatch,
};
use super::include::{Select, Verdict};
use super::secret::find_secret;
use super::state::{
    Base, Conflict, Entry, LastRound, Record, RecordFile, Skip, SpaceRecord, Stat, Tally, Why,
};
use super::Target;
use crate::auth::Actor;
use crate::files::{BodyError, FileRoot};

/// The record is written after this many sends, ...
const SAVE_EVERY_SENDS: u32 = 50;
/// ... or this long after the last write, and at the end of a round.
const SAVE_EVERY: Duration = Duration::from_secs(5);
/// A round that changed nothing writes only its time, at most this often.
const QUIET_SAVE_SECS: i64 = 600;

/// What every round of one process shares.
pub struct Ctx {
    /// The canonical file root.
    pub root: PathBuf,
    pub select: Select,
    pub max_bytes: u64,
    pub settle: Duration,
    /// `updated_by` of the writes (a remote records its token's actor instead).
    pub by: Actor,
    pub dry_run: bool,
}

/// The files the remote refused, by path.
pub type Refusals = BTreeMap<NotePath, Refusal>;

/// What one process remembers from round to round.
#[derive(Debug, Default)]
pub struct Memory {
    /// Also on disk, in `watch.json`.
    pub record: Record,
    /// Not on disk: a new process tries the refused files again.
    pub refused: Refusals,
}

/// How a round ended.
#[derive(Debug)]
pub enum RoundEnd {
    Done,
    /// The remote is in another space than the record; nothing (more) was sent.
    SpaceChanged,
    /// The remote could not be used: it did not answer, or it could not say
    /// which space the token reaches (the space is gone, say).
    Unusable(CoreError),
}

/// A file of the walk that may be sent.
struct Found {
    path: NotePath,
    stat: Stat,
}

#[derive(Default)]
struct Walked {
    files: Vec<Found>,
    skipped: Vec<(String, Skip)>,
    /// What could not be read, and why.
    failed: Vec<(String, io::ErrorKind)>,
}

fn nanos(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_nanos()).map_or(i64::MIN, |n| -n),
    }
}

pub(super) fn stat_of(meta: &Metadata) -> io::Result<Stat> {
    let modified_ns = nanos(meta.modified()?);
    #[cfg(unix)]
    let changed_ns = {
        use std::os::unix::fs::MetadataExt;
        meta.ctime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let changed_ns = modified_ns;
    Ok(Stat {
        modified_ns,
        changed_ns,
        size: meta.len(),
    })
}

/// Find the targets under `root`, entering only the directories `select` says
/// to. Links are never followed. Something that is gone by the time it is
/// looked at is simply not there (the root excepted); something that cannot be
/// read is `failed`.
fn walk(root: &Path, select: &Select, max_bytes: u64) -> Walked {
    let mut out = Walked::default();
    // directory, its segments under the root, whether one of them is hidden
    let mut stack = vec![(root.to_path_buf(), Vec::<String>::new(), false)];
    while let Some((dir, segments, hidden)) = stack.pop() {
        let shown = if segments.is_empty() {
            ".".to_string()
        } else {
            segments.join("/")
        };
        let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound && !segments.is_empty();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if gone(&e) => continue,
            Err(e) => {
                out.failed.push((shown, e.kind()));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if gone(&e) => continue,
                Err(e) => {
                    out.failed.push((shown.clone(), e.kind()));
                    continue;
                }
            };
            // a name that is not UTF-8 gets a character no note path takes
            let name = entry.file_name().to_string_lossy().into_owned();
            let mut parts = segments.clone();
            parts.push(name.clone());
            let rel = parts.join("/");
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    out.failed.push((rel, e.kind()));
                    continue;
                }
            };
            let hidden = hidden || name.starts_with('.');
            let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
            match select.judge(&refs, kind.is_dir()) {
                Verdict::Descend => stack.push((entry.path(), parts, hidden)),
                Verdict::Outside => {}
                Verdict::Target if hidden => out.skipped.push((rel, Skip::Hidden)),
                Verdict::Target if kind.is_symlink() => out.skipped.push((rel, Skip::Symlink)),
                // a pipe or a socket is not a file, and reading one can hang
                Verdict::Target if !kind.is_file() => {}
                Verdict::Target => match entry.metadata().and_then(|m| stat_of(&m)) {
                    Ok(stat) if stat.size > max_bytes => out.skipped.push((rel, Skip::TooLarge)),
                    Ok(stat) => match NotePath::parse(&rel) {
                        Ok(path) => out.files.push(Found { path, stat }),
                        Err(_) => out.skipped.push((rel, Skip::BadName)),
                    },
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => out.failed.push((rel, e.kind())),
                },
            }
        }
    }
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    out.skipped.sort();
    // which failures are listed does not hang on the order of `read_dir`
    out.failed.sort();
    out
}

/// What reading a file gave.
#[derive(Debug)]
pub(super) enum Read {
    Body(String),
    /// It has the header lines of a conflict file.
    Unresolved,
    /// What it holds is not sent, for this reason.
    LeftOut(Skip),
    /// It is not the file of `stat` any more: a later round takes it.
    Changed,
    Failed(String),
}

/// Read `rel`, and only as the file of `stat`: the same before and after.
pub(super) fn read_stable(root: &Path, rel: &str, stat: Stat) -> Read {
    read_between(root, rel, stat, |files| files.try_read_body(rel))
}

/// [`read_stable`] with the read itself passed in, so that a test can change
/// the file while it is being read.
pub(super) fn read_between(
    root: &Path,
    rel: &str,
    stat: Stat,
    read: impl FnOnce(&FileRoot) -> Result<String, BodyError>,
) -> Read {
    let same = || -> Result<bool, io::ErrorKind> {
        match std::fs::symlink_metadata(root.join(rel)) {
            Ok(meta) if meta.is_file() => {
                stat_of(&meta).map(|now| now == stat).map_err(|e| e.kind())
            }
            Ok(_) => Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.kind()),
        }
    };
    match same() {
        Ok(true) => {}
        Ok(false) => return Read::Changed,
        Err(kind) => return Read::Failed(kind.to_string()),
    }
    let read = match read(&FileRoot::new(root.to_path_buf())) {
        Ok(body) if body.contains('\0') => Read::LeftOut(Skip::Nul),
        Ok(body) => Read::Body(body),
        Err(BodyError::Unresolved(_)) => Read::Unresolved,
        Err(BodyError::NotUtf8(_)) => Read::LeftOut(Skip::NotUtf8),
        Err(BodyError::Other(e)) => Read::Failed(e.to_string()),
    };
    match same() {
        Ok(true) => read,
        Ok(false) => Read::Changed,
        Err(kind) => Read::Failed(kind.to_string()),
    }
}

/// What sending a body came to.
enum Sent {
    Created(i64),
    Replaced(i64),
    Adopted(i64),
    Stopped(Conflict),
}

impl From<Reconciled> for Sent {
    fn from(reconciled: Reconciled) -> Self {
        match reconciled {
            Reconciled::Adopt { version } => Self::Adopted(version),
            Reconciled::Conflict(conflict) => Self::Stopped(conflict),
        }
    }
}

async fn current_note(
    notes: &NoteService,
    path: &NotePath,
) -> Result<Option<notelet_core::Note>, CoreError> {
    match notes.get(path.as_str()).await {
        Ok(note) => Ok(Some(note)),
        Err(CoreError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether the path has ever had a body replaced or removed.
async fn has_history(notes: &NoteService, path: &NotePath) -> Result<bool, CoreError> {
    Ok(match notes.history(path.as_str(), Some(1), false).await? {
        History::Meta(revisions) => !revisions.is_empty(),
        History::Full(revisions) => !revisions.is_empty(),
    })
}

/// The [`Delivery`] of a body. The history is read only without a base.
async fn delivery_of(
    notes: &NoteService,
    path: &NotePath,
    base: Option<&Base>,
) -> Result<Delivery, CoreError> {
    let history = base.is_none() && has_history(notes, path).await?;
    Ok(delivery(base, history))
}

/// The put lost, or may not be tried: look at the note and [`reconcile`].
async fn settle_with_note(
    notes: &NoteService,
    path: &NotePath,
    body: &str,
) -> Result<Sent, CoreError> {
    let note = current_note(notes, path).await?;
    Ok(reconcile(body, note.as_ref()).into())
}

/// Send `body`. Whether the version holds is decided by the put alone.
async fn send(
    notes: &NoteService,
    path: &NotePath,
    body: &str,
    base: Option<&Base>,
    by: &Actor,
) -> Result<Sent, CoreError> {
    let Delivery::Put { expected } = delivery_of(notes, path, base).await? else {
        return settle_with_note(notes, path, body).await;
    };
    match notes.put(path.as_str(), body, expected, by.as_str()).await {
        Ok(w) if expected.is_none() => Ok(Sent::Created(w.version)),
        Ok(w) if w.changed => Ok(Sent::Replaced(w.version)),
        Ok(w) => Ok(Sent::Adopted(w.version)),
        Err(CoreError::VersionConflict { .. } | CoreError::NotFound(_)) => {
            settle_with_note(notes, path, body).await
        }
        Err(e) => Err(e),
    }
}

/// What [`send`] would do, by reads only (a dry run): the same [`Delivery`],
/// and where `send` would put, the note is read to see whether that put would
/// hold.
async fn foresee(
    notes: &NoteService,
    path: &NotePath,
    body: &str,
    base: Option<&Base>,
) -> Result<Sent, CoreError> {
    let Delivery::Put { expected } = delivery_of(notes, path, base).await? else {
        return settle_with_note(notes, path, body).await;
    };
    let note = current_note(notes, path).await?;
    Ok(match (expected, note.as_ref()) {
        (None, None) => Sent::Created(1),
        (Some(v), Some(note)) if note.version == v && note.body != body => Sent::Replaced(v),
        (_, note) => reconcile(body, note).into(),
    })
}

/// The state of one round while it runs.
struct Round<'a> {
    ctx: &'a Ctx,
    record: &'a mut Record,
    refused: &'a mut Refusals,
    file: &'a RecordFile,
    target: &'a dyn Target,
    now: DateTime<Utc>,
    out: &'a mut (dyn Write + Send),
    tally: Tally,
    /// The record differs from what this round found.
    changed: bool,
    /// The record differs from the file.
    unsaved: bool,
    sends: u32,
    saved_at: Instant,
}

impl Round<'_> {
    /// A line of the dry run's report.
    fn say(&mut self, line: std::fmt::Arguments<'_>) -> anyhow::Result<()> {
        if self.ctx.dry_run {
            writeln!(self.out, "{line}")?;
        }
        Ok(())
    }

    /// The dry run's line of a file that is stopped.
    fn say_stopped(&mut self, path: &NotePath, why: Why) -> anyhow::Result<()> {
        match why {
            Why::Conflict(conflict) => {
                self.say(format_args!("conflict {path}: {conflict}"))?;
            }
            Why::Held { kind } => {
                self.say(format_args!("held {path}: {kind}"))?;
            }
        }
        Ok(())
    }

    fn skip(&mut self, path: &str, why: Skip) -> anyhow::Result<()> {
        self.tally.skip(why);
        tracing::debug!(path = %path, reason = %why, "skip");
        self.say(format_args!("skip {path}: {why}"))
    }

    fn fail(&mut self, path: &str, why: &dyn std::fmt::Display) -> anyhow::Result<()> {
        let why = why.to_string();
        self.tally.failures.push(path, &why);
        tracing::warn!(path = %path, reason = %why, "fail");
        self.say(format_args!("fail {path}: {why}"))
    }

    fn set(&mut self, path: &NotePath, entry: Entry) {
        // `run` has bound the record to the round's space before any file
        let Some(sent) = self.record.sent.as_mut() else {
            return;
        };
        if sent.paths.get(path) != Some(&entry) {
            sent.paths.insert(path.clone(), entry);
            self.changed = true;
            self.unsaved = true;
        }
    }

    /// Record that `path` is not sent. It is logged when it becomes so.
    fn stop_at(
        &mut self,
        path: &NotePath,
        base: Option<Base>,
        stat: Stat,
        why: Why,
    ) -> anyhow::Result<()> {
        let known = matches!(
            self.record.entry(path),
            Some(Entry::Stopped { why: old, .. }) if *old == why
        );
        if !known {
            match why {
                Why::Conflict(conflict) => {
                    tracing::warn!(path = %path, reason = %conflict, "conflict");
                }
                Why::Held { kind } => tracing::warn!(path = %path, kind = %kind, "held"),
            }
        }
        self.say_stopped(path, why)?;
        let checked_at = self.now;
        self.set(
            path,
            Entry::Stopped {
                base,
                stat,
                why,
                checked_at,
            },
        );
        Ok(())
    }

    async fn read(&self, path: &NotePath, stat: Stat) -> anyhow::Result<Read> {
        let root = self.ctx.root.clone();
        let rel = path.as_str().to_string();
        Ok(tokio::task::spawn_blocking(move || read_stable(&root, &rel, stat)).await?)
    }

    /// A file that was read because its stat is not the recorded one.
    /// `Err` is a failed call to the remote.
    async fn examine(&mut self, found: &Found) -> anyhow::Result<Result<(), CoreError>> {
        let Found { path, stat } = found;
        let stat = *stat;
        let entry = self.record.entry(path).cloned();
        let body = match self.read(path, stat).await? {
            Read::Body(body) => body,
            Read::Unresolved => {
                let base = entry.as_ref().and_then(Entry::base).cloned();
                self.stop_at(path, base, stat, Why::Conflict(Conflict::Unresolved))?;
                return Ok(Ok(()));
            }
            Read::LeftOut(why) => {
                self.skip(path.as_str(), why)?;
                return Ok(Ok(()));
            }
            Read::Changed => {
                self.say(format_args!("wait {path}"))?;
                return Ok(Ok(()));
            }
            Read::Failed(why) => {
                self.fail(path.as_str(), &why)?;
                return Ok(Ok(()));
            }
        };
        self.deliver(found, entry.as_ref(), &body).await
    }

    /// Steps 4 to 6 ([`super`]) for a body that was read, whether the file
    /// changed or a look let it go: the one way to a put. `Err` is a failed
    /// call to the remote.
    async fn deliver(
        &mut self,
        found: &Found,
        entry: Option<&Entry>,
        body: &str,
    ) -> anyhow::Result<Result<(), CoreError>> {
        let Found { path, stat } = found;
        let stat = *stat;
        let hash = sha256_hex(body);
        let base = match after_read(entry, &hash) {
            AfterRead::StatOnly(base) => {
                self.set(path, Entry::Clean { base, stat });
                return Ok(Ok(()));
            }
            AfterRead::Send(base) => base,
        };
        if let Some(kind) = find_secret(body) {
            self.stop_at(path, base, stat, Why::Held { kind })?;
            return Ok(Ok(()));
        }
        let notes = self.target.notes();
        let sent = if self.ctx.dry_run {
            foresee(notes, path, body, base.as_ref()).await
        } else {
            send(notes, path, body, base.as_ref(), &self.ctx.by).await
        };
        let version = match sent {
            Ok(Sent::Created(version)) => {
                self.tally.created += 1;
                self.say(format_args!("create {path}"))?;
                version
            }
            Ok(Sent::Replaced(version)) => {
                self.tally.replaced += 1;
                match &base {
                    Some(base) => {
                        self.say(format_args!("replace {path} (expected v{})", base.version))?
                    }
                    None => self.say(format_args!("replace {path}"))?,
                }
                version
            }
            Ok(Sent::Adopted(version)) => {
                self.tally.adopted += 1;
                self.say(format_args!("adopt {path} (v{version})"))?;
                version
            }
            Ok(Sent::Stopped(conflict)) => {
                self.stop_at(path, base, stat, Why::Conflict(conflict))?;
                return Ok(Ok(()));
            }
            Err(e) => return Ok(Err(e)),
        };
        self.set(
            path,
            Entry::Clean {
                base: Base { version, hash },
                stat,
            },
        );
        self.sends += 1;
        Ok(Ok(()))
    }

    /// A stopped file that has rested. A held file in which no secret is found
    /// any more is [delivered](Self::deliver). Otherwise nothing is sent: when
    /// the note has the file's body, it is adopted. `Err` is a failed call to
    /// the remote.
    async fn review(&mut self, found: &Found) -> anyhow::Result<Result<(), CoreError>> {
        let Found { path, stat } = found;
        let stat = *stat;
        let Some(entry) = self.record.entry(path).cloned() else {
            return Ok(Ok(()));
        };
        let Entry::Stopped { base, why, .. } = entry.clone() else {
            return Ok(Ok(()));
        };
        let body = match self.read(path, stat).await? {
            Read::Body(body) => Some(body),
            Read::Unresolved | Read::LeftOut(_) => None,
            Read::Changed => return Ok(Ok(())),
            Read::Failed(reason) => {
                self.fail(path.as_str(), &reason)?;
                return Ok(Ok(()));
            }
        };
        if let Some(body) = body {
            if on_review(why, find_secret(&body)) == OnReview::Send {
                return self.deliver(found, Some(&entry), &body).await;
            }
            let note = match current_note(self.target.notes(), path).await {
                Ok(note) => note,
                Err(e) => return Ok(Err(e)),
            };
            if let Reconciled::Adopt { version } = reconcile(&body, note.as_ref()) {
                self.tally.adopted += 1;
                self.say(format_args!("adopt {path} (v{version})"))?;
                let hash = sha256_hex(&body);
                self.set(
                    path,
                    Entry::Clean {
                        base: Base { version, hash },
                        stat,
                    },
                );
                return Ok(Ok(()));
            }
        }
        self.stop_at(path, base, stat, why)?;
        Ok(Ok(()))
    }

    /// After a failed call: is the remote there, and still in our space? When
    /// it is, it refused this file: the round goes on, and the file is held
    /// back ([`held_back`]). It is warned of once for one stat.
    async fn after_failure(&mut self, found: &Found, error: CoreError) -> anyhow::Result<RoundEnd> {
        match self.target.space().await {
            Err(e) => Ok(RoundEnd::Unusable(e)),
            Ok(now) if space_match(self.record.space(), &now) == SpaceMatch::Other => {
                Ok(RoundEnd::SpaceChanged)
            }
            Ok(_) => {
                let reason = error.chain().to_string();
                let refusal = Refusal {
                    stat: found.stat,
                    at: self.now,
                    reason: reason.clone(),
                };
                let known = self
                    .refused
                    .insert(found.path.clone(), refusal)
                    .is_some_and(|old| old.stat == found.stat);
                if known {
                    self.tally.failures.push(found.path.as_str(), &reason);
                    tracing::debug!(path = %found.path, reason = %reason, "fail again");
                } else {
                    self.fail(found.path.as_str(), &reason)?;
                }
                Ok(RoundEnd::Done)
            }
        }
    }

    async fn write_record(&mut self) -> anyhow::Result<()> {
        if self.ctx.dry_run {
            return Ok(());
        }
        let bytes = self.record.encode()?;
        let path = self.file.path().to_path_buf();
        tokio::task::spawn_blocking(move || RecordFile::save(&path, &bytes)).await??;
        self.unsaved = false;
        self.sends = 0;
        self.saved_at = Instant::now();
        Ok(())
    }

    /// The periodic write, so that a long round does not lose what it sent.
    async fn checkpoint(&mut self) -> anyhow::Result<()> {
        if self.unsaved && (self.sends >= SAVE_EVERY_SENDS || self.saved_at.elapsed() >= SAVE_EVERY)
        {
            self.write_record().await?;
        }
        Ok(())
    }

    /// The write at the end of a round.
    async fn finish(&mut self) -> anyhow::Result<()> {
        let tally = self.tally.clone();
        let due = match &self.record.last {
            Some(last) => {
                last.tally != tally || (self.now - last.at).num_seconds() >= QUIET_SAVE_SECS
            }
            None => true,
        };
        if self.changed || self.unsaved || due {
            self.record.last = Some(LastRound {
                at: self.now,
                tally,
            });
            self.write_record().await?;
        }
        if self.ctx.dry_run {
            let t = &self.tally;
            let skipped: u64 = t.skipped.values().sum();
            writeln!(
                self.out,
                "created {} / replaced {} / adopted {} / skipped {skipped} / failed {} (dry run)",
                t.created,
                t.replaced,
                t.adopted,
                t.failures.total()
            )?;
        }
        Ok(())
    }

    async fn run(&mut self, stop: &tokio::sync::watch::Receiver<bool>) -> anyhow::Result<RoundEnd> {
        let space = match self.target.space().await {
            Ok(space) => space,
            Err(e) => return Ok(RoundEnd::Unusable(e)),
        };
        if space_match(self.record.space(), &space) == SpaceMatch::Other {
            return self.space_changed().await;
        }
        // first seen, or renamed
        if self.record.space() != Some(&space) {
            match self.record.sent.as_mut() {
                Some(sent) => sent.space = space,
                None => {
                    self.record.sent = Some(SpaceRecord {
                        space,
                        paths: BTreeMap::new(),
                    });
                }
            }
            self.changed = true;
            self.unsaved = true;
        }

        let root = self.ctx.root.clone();
        let select = self.ctx.select.clone();
        let max_bytes = self.ctx.max_bytes;
        let walked = tokio::task::spawn_blocking(move || walk(&root, &select, max_bytes)).await?;
        for (path, why) in &walked.skipped {
            self.skip(path, *why)?;
        }
        for (path, kind) in &walked.failed {
            self.fail(path, kind)?;
        }

        for found in &walked.files {
            if *stop.borrow() {
                break;
            }
            let entry = self.record.entry(&found.path);
            let rested = match before_read(entry, found.stat, self.now, self.ctx.settle) {
                BeforeRead::Wait => {
                    self.say(format_args!("wait {}", found.path))?;
                    continue;
                }
                BeforeRead::Unchanged => continue,
                BeforeRead::Stopped(why) => {
                    self.say_stopped(&found.path, why)?;
                    continue;
                }
                BeforeRead::Review => true,
                BeforeRead::Read => false,
            };
            // refused not long ago: it still fails, and is not tried again
            let held = self
                .refused
                .get(&found.path)
                .filter(|r| held_back(Some(r), found.stat, self.now));
            if let Some(refusal) = held {
                self.tally
                    .failures
                    .push(found.path.as_str(), &refusal.reason);
                continue;
            }
            let called = if rested {
                self.review(found).await?
            } else {
                self.examine(found).await?
            };
            match called {
                Ok(()) => {
                    self.refused.remove(&found.path);
                }
                Err(error) => match self.after_failure(found, error).await? {
                    RoundEnd::Done => {}
                    RoundEnd::SpaceChanged => return self.space_changed().await,
                    end @ RoundEnd::Unusable(_) => {
                        self.finish().await?;
                        return Ok(end);
                    }
                },
            }
            self.checkpoint().await?;
        }
        self.finish().await?;
        Ok(RoundEnd::Done)
    }

    /// Nothing is sent, and the record keeps its space: only a person can say
    /// that the other space is the one to send to.
    async fn space_changed(&mut self) -> anyhow::Result<RoundEnd> {
        let record = self.file.path().display();
        let recorded = self
            .record
            .space()
            .map_or_else(String::new, |s| format!("{} (id {})", s.name, s.id));
        tracing::error!(
            record = %record,
            "the remote is not in the space of the record, {recorded}: nothing is sent. To send \
             to the space the token reaches now: stop this watch, delete the record file, start \
             it again (every file is then sent as a new one)"
        );
        self.tally.space_changed = true;
        self.finish().await?;
        Ok(RoundEnd::SpaceChanged)
    }
}

/// One round at the time `now`. It ends early, with the record written, when
/// `stop` turns true (after the file in hand). An `Err` is something a later
/// round would not repair, such as a record that cannot be written.
pub async fn round(
    ctx: &Ctx,
    memory: &mut Memory,
    file: &RecordFile,
    target: &dyn Target,
    now: DateTime<Utc>,
    stop: &tokio::sync::watch::Receiver<bool>,
    out: &mut (dyn Write + Send),
) -> anyhow::Result<RoundEnd> {
    Round {
        ctx,
        record: &mut memory.record,
        refused: &mut memory.refused,
        file,
        target,
        now,
        out,
        tally: Tally::default(),
        changed: false,
        unsaved: false,
        sends: 0,
        saved_at: Instant::now(),
    }
    .run(stop)
    .await
}
