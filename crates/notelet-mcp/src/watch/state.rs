//! The record of `watch`: what was last sent for each path, and the file it is
//! kept in.
//!
//! ```text
//! <state>/notelet/<key>/lock        exclusive `File::try_lock`, one `watch` at a time
//! <state>/notelet/<key>/watch.json  format, space, per-path state, last round
//! ```
//!
//! `<state>` is `$XDG_STATE_HOME`, else `$HOME/.local/state`. `<key>` is made
//! from the remote URL and the canonical file root, **not from the token**: a
//! rotated token keeps the record, and a token that reaches another space is
//! caught by the space id in the record. The directory is 0700 and the files
//! 0600 on unix. No body is recorded, only its version and hash.
//!
//! A record that is not there is an empty one. A record that is there and
//! cannot be read, has another format, or has paths without the space they
//! were sent to, is an error and is left as it is: reading it as empty would
//! send every file again, and recreate notes that were deleted on purpose.
//!
//! The last round names what failed in it: path and reason for the first
//! [`LISTED_FAILURES`], and the number of the rest ([`Failures`]). The format
//! is still 1: a record without that list, as 0.12.0 wrote it, is read as a
//! number of failures of which none is listed. The other way does not always
//! hold: a record whose `skipped` counts `nul` cannot be read by 0.12.0, which
//! stops with an error.
//!
//! Times are RFC 3339 strings ending in `Z`, with no trailing zeros in the
//! fraction of a second. A record that has the fraction with 0, 3, 6 or 9
//! digits, as 0.13 wrote it, is read the same.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context;
use jiff::Timestamp;
use notelet_core::{NotePath, Space, SpaceId, SpaceName};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::secret::SecretKind;

/// The format of `watch.json` this build writes and reads.
const FORMAT: u32 = 1;

/// What the stat of a file said. Two equal values are taken as "not changed".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    /// mtime, in nanoseconds since the epoch.
    pub modified_ns: i64,
    /// ctime, in nanoseconds since the epoch (the mtime where there is no
    /// ctime).
    pub changed_ns: i64,
    pub size: u64,
}

/// The last version of the note that is known to hold this file's body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub version: i64,
    /// SHA-256 of the body, in hex.
    pub hash: String,
}

/// Why the note and the file cannot be brought together without a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    /// The file still has the header lines of a conflict file.
    Unresolved,
    /// The note has another body, at this version.
    Diverged { version: i64 },
    /// The note was deleted.
    Deleted,
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unresolved => f.write_str("unresolved conflict markers"),
            Self::Diverged { version } => write!(f, "the note differs (v{version})"),
            Self::Deleted => f.write_str("the note was deleted"),
        }
    }
}

/// Why a file is not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Conflict(Conflict),
    Held { kind: SecretKind },
}

/// The state of one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// The file, as of `stat`, is the note at `base`.
    Clean { base: Base, stat: Stat },
    /// Not sent, as of `stat`.
    Stopped {
        /// The base from before it stopped.
        base: Option<Base>,
        stat: Stat,
        why: Why,
        /// When the note was last looked at.
        checked_at: Timestamp,
    },
}

impl Entry {
    pub fn base(&self) -> Option<&Base> {
        match self {
            Self::Clean { base, .. } => Some(base),
            Self::Stopped { base, .. } => base.as_ref(),
        }
    }
}

/// Why a file that matched is left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Skip {
    /// The name, or a directory on the way, starts with `.`.
    Hidden,
    Symlink,
    /// Over `--max-bytes`.
    TooLarge,
    NotUtf8,
    /// The body holds a NUL character, which the store does not take.
    Nul,
    /// The relative path is not a note path.
    BadName,
}

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Hidden => "hidden",
            Self::Symlink => "symlink",
            Self::TooLarge => "too large",
            Self::NotUtf8 => "not UTF-8",
            Self::Nul => "NUL character",
            Self::BadName => "not a note path",
        })
    }
}

/// How many failures of a round are listed.
pub const LISTED_FAILURES: usize = 100;

/// A path that could not be read or sent in a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Relative to the file root; `.` is the root itself.
    pub path: String,
    /// The reason as it was logged.
    pub reason: String,
}

/// What failed in a round: the first [`LISTED_FAILURES`], and how many more.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Failures {
    listed: Vec<Failure>,
    unlisted: u64,
}

impl Failures {
    /// Count a failure, and list it while there is room.
    pub fn push(&mut self, path: &str, reason: &str) {
        if self.listed.len() < LISTED_FAILURES {
            self.listed.push(Failure {
                path: path.to_string(),
                reason: reason.to_string(),
            });
        } else {
            self.unlisted += 1;
        }
    }

    /// The failures that are named, in the order they were counted.
    pub fn listed(&self) -> &[Failure] {
        &self.listed
    }

    /// How many failed and are not [`listed`](Self::listed).
    pub fn unlisted(&self) -> u64 {
        self.unlisted
    }

    /// How many failed, listed or not.
    pub fn total(&self) -> u64 {
        u64::try_from(self.listed.len())
            .unwrap_or(u64::MAX)
            .saturating_add(self.unlisted)
    }

    /// As a record holds it: `listed`, out of `total` failures.
    fn recorded(listed: impl IntoIterator<Item = Failure>, total: u64) -> Self {
        let mut failures = Self::default();
        for failure in listed {
            failures.push(&failure.path, &failure.reason);
        }
        failures.unlisted += total.saturating_sub(failures.total());
        failures
    }
}

/// What one round did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    pub created: u64,
    pub replaced: u64,
    pub adopted: u64,
    pub skipped: BTreeMap<Skip, u64>,
    pub failures: Failures,
    /// The remote was in another space than the record, so nothing was sent.
    pub space_changed: bool,
}

impl Tally {
    pub fn skip(&mut self, why: Skip) {
        *self.skipped.entry(why).or_default() += 1;
    }
}

/// The result of the last round that was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastRound {
    pub at: Timestamp,
    pub tally: Tally,
}

/// What was sent, and the space it was sent to. The two are one value: a
/// recorded version means nothing in another space, and paths without a space
/// would be sent to whichever space answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceRecord {
    pub space: Space,
    /// A path stays here after its file is gone, for when it comes back.
    pub paths: BTreeMap<NotePath, Entry>,
}

/// Everything `watch` keeps in `watch.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    /// `None` until a round has learnt the space of the remote.
    pub sent: Option<SpaceRecord>,
    pub last: Option<LastRound>,
}

impl Record {
    /// The space the paths were sent to.
    pub fn space(&self) -> Option<&Space> {
        self.sent.as_ref().map(|s| &s.space)
    }

    /// The state of `path`.
    pub fn entry(&self, path: &NotePath) -> Option<&Entry> {
        self.sent.as_ref()?.paths.get(path)
    }
}

// The shape of `watch.json`. The domain types carry no serde.

#[derive(Serialize, Deserialize)]
struct RecordWire {
    format: u32,
    space: Option<SpaceWire>,
    paths: BTreeMap<String, EntryWire>,
    last_round: Option<LastRoundWire>,
}

#[derive(Serialize, Deserialize)]
struct SpaceWire {
    id: i64,
    name: String,
}

#[derive(Serialize, Deserialize)]
struct LastRoundWire {
    at: Timestamp,
    created: u64,
    replaced: u64,
    adopted: u64,
    skipped: BTreeMap<SkipWire, u64>,
    /// All that failed, listed in `failures` or not.
    failed: u64,
    /// Not in a record of 0.12.0.
    #[serde(default)]
    failures: Vec<FailureWire>,
    space_changed: bool,
}

#[derive(Serialize, Deserialize)]
struct FailureWire {
    path: String,
    reason: String,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SkipWire {
    Hidden,
    Symlink,
    TooLarge,
    NotUtf8,
    Nul,
    BadName,
}

impl From<Skip> for SkipWire {
    fn from(skip: Skip) -> Self {
        match skip {
            Skip::Hidden => Self::Hidden,
            Skip::Symlink => Self::Symlink,
            Skip::TooLarge => Self::TooLarge,
            Skip::NotUtf8 => Self::NotUtf8,
            Skip::Nul => Self::Nul,
            Skip::BadName => Self::BadName,
        }
    }
}

impl From<SkipWire> for Skip {
    fn from(skip: SkipWire) -> Self {
        match skip {
            SkipWire::Hidden => Self::Hidden,
            SkipWire::Symlink => Self::Symlink,
            SkipWire::TooLarge => Self::TooLarge,
            SkipWire::NotUtf8 => Self::NotUtf8,
            SkipWire::Nul => Self::Nul,
            SkipWire::BadName => Self::BadName,
        }
    }
}

impl From<&LastRound> for LastRoundWire {
    fn from(l: &LastRound) -> Self {
        Self {
            at: l.at,
            created: l.tally.created,
            replaced: l.tally.replaced,
            adopted: l.tally.adopted,
            skipped: l
                .tally
                .skipped
                .iter()
                .map(|(why, n)| (SkipWire::from(*why), *n))
                .collect(),
            failed: l.tally.failures.total(),
            failures: l
                .tally
                .failures
                .listed()
                .iter()
                .map(|f| FailureWire {
                    path: f.path.clone(),
                    reason: f.reason.clone(),
                })
                .collect(),
            space_changed: l.tally.space_changed,
        }
    }
}

impl From<LastRoundWire> for LastRound {
    fn from(l: LastRoundWire) -> Self {
        Self {
            at: l.at,
            tally: Tally {
                created: l.created,
                replaced: l.replaced,
                adopted: l.adopted,
                skipped: l
                    .skipped
                    .into_iter()
                    .map(|(why, n)| (Skip::from(why), n))
                    .collect(),
                failures: Failures::recorded(
                    l.failures.into_iter().map(|f| Failure {
                        path: f.path,
                        reason: f.reason,
                    }),
                    l.failed,
                ),
                space_changed: l.space_changed,
            },
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum EntryWire {
    Clean {
        base: BaseWire,
        stat: StatWire,
    },
    Stopped {
        base: Option<BaseWire>,
        stat: StatWire,
        why: WhyWire,
        checked_at: Timestamp,
    },
}

#[derive(Serialize, Deserialize)]
struct BaseWire {
    version: i64,
    hash: String,
}

#[derive(Serialize, Deserialize)]
struct StatWire {
    modified_ns: i64,
    changed_ns: i64,
    size: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WhyWire {
    Unresolved,
    Diverged { version: i64 },
    Deleted,
    Held { secret: SecretWire },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SecretWire {
    PrivateKey,
    NoteletToken,
    GithubToken,
    AwsAccessKeyId,
    SlackToken,
    ApiKey,
    UrlPassword,
}

impl From<&Base> for BaseWire {
    fn from(b: &Base) -> Self {
        Self {
            version: b.version,
            hash: b.hash.clone(),
        }
    }
}

impl From<BaseWire> for Base {
    fn from(b: BaseWire) -> Self {
        Self {
            version: b.version,
            hash: b.hash,
        }
    }
}

impl From<Stat> for StatWire {
    fn from(s: Stat) -> Self {
        Self {
            modified_ns: s.modified_ns,
            changed_ns: s.changed_ns,
            size: s.size,
        }
    }
}

impl From<StatWire> for Stat {
    fn from(s: StatWire) -> Self {
        Self {
            modified_ns: s.modified_ns,
            changed_ns: s.changed_ns,
            size: s.size,
        }
    }
}

impl From<Why> for WhyWire {
    fn from(why: Why) -> Self {
        match why {
            Why::Conflict(Conflict::Unresolved) => Self::Unresolved,
            Why::Conflict(Conflict::Diverged { version }) => Self::Diverged { version },
            Why::Conflict(Conflict::Deleted) => Self::Deleted,
            Why::Held { kind } => Self::Held {
                secret: match kind {
                    SecretKind::PrivateKey => SecretWire::PrivateKey,
                    SecretKind::NoteletToken => SecretWire::NoteletToken,
                    SecretKind::GithubToken => SecretWire::GithubToken,
                    SecretKind::AwsAccessKeyId => SecretWire::AwsAccessKeyId,
                    SecretKind::SlackToken => SecretWire::SlackToken,
                    SecretKind::ApiKey => SecretWire::ApiKey,
                    SecretKind::UrlPassword => SecretWire::UrlPassword,
                },
            },
        }
    }
}

impl From<WhyWire> for Why {
    fn from(why: WhyWire) -> Self {
        match why {
            WhyWire::Unresolved => Self::Conflict(Conflict::Unresolved),
            WhyWire::Diverged { version } => Self::Conflict(Conflict::Diverged { version }),
            WhyWire::Deleted => Self::Conflict(Conflict::Deleted),
            WhyWire::Held { secret } => Self::Held {
                kind: match secret {
                    SecretWire::PrivateKey => SecretKind::PrivateKey,
                    SecretWire::NoteletToken => SecretKind::NoteletToken,
                    SecretWire::GithubToken => SecretKind::GithubToken,
                    SecretWire::AwsAccessKeyId => SecretKind::AwsAccessKeyId,
                    SecretWire::SlackToken => SecretKind::SlackToken,
                    SecretWire::ApiKey => SecretKind::ApiKey,
                    SecretWire::UrlPassword => SecretKind::UrlPassword,
                },
            },
        }
    }
}

impl Record {
    /// The bytes of `watch.json`.
    pub fn encode(&self) -> anyhow::Result<Vec<u8>> {
        let paths = self
            .sent
            .iter()
            .flat_map(|s| &s.paths)
            .map(|(path, entry)| {
                let wire = match entry {
                    Entry::Clean { base, stat } => EntryWire::Clean {
                        base: base.into(),
                        stat: (*stat).into(),
                    },
                    Entry::Stopped {
                        base,
                        stat,
                        why,
                        checked_at,
                    } => EntryWire::Stopped {
                        base: base.as_ref().map(BaseWire::from),
                        stat: (*stat).into(),
                        why: (*why).into(),
                        checked_at: *checked_at,
                    },
                };
                (path.as_str().to_string(), wire)
            })
            .collect();
        let wire = RecordWire {
            format: FORMAT,
            space: self.space().map(|s| SpaceWire {
                id: s.id.get(),
                name: s.name.as_str().to_string(),
            }),
            paths,
            last_round: self.last.as_ref().map(LastRoundWire::from),
        };
        Ok(serde_json::to_vec(&wire)?)
    }

    /// Read the bytes of `watch.json`.
    fn decode(bytes: &[u8]) -> anyhow::Result<Self> {
        #[derive(Deserialize)]
        struct Format {
            format: u32,
        }
        let Format { format } = serde_json::from_slice(bytes).context("not a watch record")?;
        anyhow::ensure!(
            format == FORMAT,
            "the record has format {format}, this build reads format {FORMAT}"
        );
        let wire: RecordWire = serde_json::from_slice(bytes).context("not a watch record")?;
        let space = match wire.space {
            Some(s) => Some(Space {
                id: SpaceId::new(s.id),
                name: SpaceName::parse(&s.name)?,
            }),
            None => None,
        };
        let mut paths = BTreeMap::new();
        for (path, entry) in wire.paths {
            let entry = match entry {
                EntryWire::Clean { base, stat } => Entry::Clean {
                    base: base.into(),
                    stat: stat.into(),
                },
                EntryWire::Stopped {
                    base,
                    stat,
                    why,
                    checked_at,
                } => Entry::Stopped {
                    base: base.map(Base::from),
                    stat: stat.into(),
                    why: why.into(),
                    checked_at,
                },
            };
            paths.insert(NotePath::parse(&path)?, entry);
        }
        let sent = match space {
            Some(space) => Some(SpaceRecord { space, paths }),
            None => {
                anyhow::ensure!(paths.is_empty(), "the record has paths and no space");
                None
            }
        };
        Ok(Self {
            sent,
            last: wire.last_round.map(LastRound::from),
        })
    }
}

/// The directory of the record of `root` sent to `remote_url` (see the module
/// doc). A pure function: the caller reads the environment. `None` when
/// neither `xdg_state_home` nor `home` is an absolute path.
pub fn state_dir(
    remote_url: &str,
    root: &Path,
    xdg_state_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    let absolute = |v: &&OsStr| Path::new(v).is_absolute();
    let base = match xdg_state_home.filter(absolute) {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(home.filter(absolute)?)
            .join(".local")
            .join("state"),
    };
    let mut keyed = Sha256::new();
    keyed.update(Sha256::digest(remote_url.as_bytes()));
    keyed.update(Sha256::digest(root.as_os_str().as_encoded_bytes()));
    let key: String = keyed
        .finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(base.join("notelet").join(key))
}

/// The record file of one state directory. Holding it from
/// [`RecordFile::lock`] holds the lock. All calls block.
#[derive(Debug)]
pub struct RecordFile {
    path: PathBuf,
    _lock: Option<File>,
}

impl RecordFile {
    /// Make the directory and take the lock without waiting. `None` when
    /// another process holds it.
    pub fn lock(dir: &Path) -> io::Result<Option<Self>> {
        crate::local_cache::create_private_dir(dir)?;
        let lock_path = dir.join("lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(&lock_path)?;
        crate::local_cache::private_file(&lock_path)?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self {
                path: dir.join("watch.json"),
                _lock: Some(lock),
            })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// For a dry run, which reads the record and never writes it: nothing is
    /// made and no lock is taken.
    pub fn unlocked(dir: &Path) -> Self {
        Self {
            path: dir.join("watch.json"),
            _lock: None,
        }
    }

    /// Where the record is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The record; an empty one when there is no file.
    pub fn load(&self) -> anyhow::Result<Record> {
        let shown = self.path.display();
        match std::fs::read(&self.path) {
            Ok(bytes) => Record::decode(&bytes).with_context(|| {
                format!("the watch record {shown} cannot be used; it was left as it is")
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Record::default()),
            Err(e) => Err(e).with_context(|| format!("reading the watch record {shown}")),
        }
    }

    /// Replace the record file at `path` with `bytes`.
    pub fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
        crate::files::write_atomic(path, bytes)?;
        crate::local_cache::private_file(path)
    }
}
