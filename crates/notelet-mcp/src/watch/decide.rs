//! The judgments of one file, as pure functions: what to do with it before it
//! is read, what a look at a stopped file does, what to do once its body is
//! known, whether to put it or only compare it with the note, what to do when
//! the note does not have the expected version, whether a file the remote
//! refused is tried again, and whether the remote is still in the space of the
//! record. The time is passed in; nothing here reads a clock, a file or the
//! remote.

use std::time::Duration;

use jiff::Timestamp;
use notelet_core::{Note, Space};

use super::secret::SecretKind;
use super::state::{Base, Conflict, Entry, Stat, Why};

/// How long a stopped file rests before the note is looked at again, and a
/// refused file before it is sent again.
pub const RECHECK: Duration = Duration::from_secs(600);

/// Whether [`RECHECK`] has passed since `since`.
fn rested(since: Timestamp, now: Timestamp) -> bool {
    // a negative span, `since` ahead of `now`, is not a `Duration`
    Duration::try_from(now.duration_since(since)).is_ok_and(|passed| passed >= RECHECK)
}

/// What to do with a file, knowing only its stat and its record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeforeRead {
    /// Changed less than `settle` ago: leave it to a later round.
    Wait,
    /// The stat is that of the clean record: neither read nor communicate.
    Unchanged,
    /// The stat is that of the stopped record, looked at less than [`RECHECK`]
    /// ago: neither read nor communicate. It is still stopped, for this reason.
    Stopped(Why),
    /// Stopped and not looked at for [`RECHECK`]: look at it again
    /// ([`on_review`]).
    Review,
    /// Read the body.
    Read,
}

/// See [`BeforeRead`]. A file last changed when its mtime or its ctime says,
/// the newer; an mtime ahead of `now` is not used.
pub fn before_read(
    entry: Option<&Entry>,
    stat: Stat,
    now: Timestamp,
    settle: Duration,
) -> BeforeRead {
    let now_ns = i64::try_from(now.as_nanosecond()).unwrap_or(i64::MAX);
    // a file dated ahead of the clock would otherwise wait until that date
    let changed_ns = if stat.modified_ns > now_ns {
        stat.changed_ns
    } else {
        stat.modified_ns.max(stat.changed_ns)
    };
    let age = now_ns.saturating_sub(changed_ns);
    let settle_ns = i64::try_from(settle.as_nanos()).unwrap_or(i64::MAX);
    if age < settle_ns {
        return BeforeRead::Wait;
    }
    match entry {
        Some(Entry::Clean { stat: seen, .. }) if *seen == stat => BeforeRead::Unchanged,
        Some(Entry::Stopped {
            stat: seen,
            why,
            checked_at,
            ..
        }) if *seen == stat => {
            if rested(*checked_at, now) {
                BeforeRead::Review
            } else {
                BeforeRead::Stopped(*why)
            }
        }
        _ => BeforeRead::Read,
    }
}

/// What a look at a stopped file ([`BeforeRead::Review`]) does with its body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnReview {
    /// Send nothing: adopt a note that has this body, else it stays stopped.
    Compare,
    /// What held the file is not found in it any more: send it.
    Send,
}

/// See [`OnReview`]. `found` is what the secret check of this build finds in
/// the body. Only a held file is let go this way: a conflict needs a person.
pub fn on_review(why: Why, found: Option<SecretKind>) -> OnReview {
    match (why, found) {
        (Why::Held { .. }, None) => OnReview::Send,
        (Why::Held { .. }, Some(_)) | (Why::Conflict(_), _) => OnReview::Compare,
    }
}

/// What to do with a body that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterRead {
    /// It is the body that was last sent: record the new stat, send nothing.
    StatOnly(Base),
    /// Send it, with the base when there is one.
    Send(Option<Base>),
}

/// See [`AfterRead`]. `hash` is the SHA-256 of the body.
pub fn after_read(entry: Option<&Entry>, hash: &str) -> AfterRead {
    match entry.and_then(Entry::base) {
        Some(base) if base.hash == hash => AfterRead::StatOnly(base.clone()),
        base => AfterRead::Send(base.cloned()),
    }
}

/// How a body that is to be sent reaches the note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Put it: `expected` is the `expected_version`, `None` creates.
    Put { expected: Option<i64> },
    /// Put nothing: read the note and [`reconcile`].
    Compare,
}

/// See [`Delivery`]. `has_history` counts only without a base: a path with a
/// history may be that of a note that was deleted.
pub fn delivery(base: Option<&Base>, has_history: bool) -> Delivery {
    match base {
        Some(base) => Delivery::Put {
            expected: Some(base.version),
        },
        None if has_history => Delivery::Compare,
        None => Delivery::Put { expected: None },
    }
}

/// What a file becomes when its body and the note disagree about the version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconciled {
    /// The note already has this body: take its version as the base.
    Adopt { version: i64 },
    /// Stop and report.
    Conflict(Conflict),
}

/// `note` is the note as it is now, `None` when there is none. A note that is
/// gone is not created again.
pub fn reconcile(body: &str, note: Option<&Note>) -> Reconciled {
    match note {
        Some(note) if note.body == body => Reconciled::Adopt {
            version: note.version,
        },
        Some(note) => Reconciled::Conflict(Conflict::Diverged {
            version: note.version,
        }),
        None => Reconciled::Conflict(Conflict::Deleted),
    }
}

/// A file the remote refused. It is kept in the memory of the process only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The stat of the file that was refused.
    pub stat: Stat,
    /// When it was refused.
    pub at: Timestamp,
    /// The reason as it was logged: a round that does not send the file again
    /// still names it.
    pub reason: String,
}

/// Whether a file is not sent again yet: it has the stat that was refused, and
/// that was less than [`RECHECK`] ago.
pub fn held_back(refusal: Option<&Refusal>, stat: Stat, now: Timestamp) -> bool {
    refusal.is_some_and(|r| r.stat == stat && !rested(r.at, now))
}

/// Whether the remote's space is the one the record was made in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceMatch {
    Same,
    /// The record has no space yet.
    First,
    /// Another space: nothing may be sent.
    Other,
}

/// Compare by id: a renamed space is the same space.
pub fn space_match(recorded: Option<&Space>, now: &Space) -> SpaceMatch {
    match recorded {
        None => SpaceMatch::First,
        Some(space) if space.id == now.id => SpaceMatch::Same,
        Some(_) => SpaceMatch::Other,
    }
}
