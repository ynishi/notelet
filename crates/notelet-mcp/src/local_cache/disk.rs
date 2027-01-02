//! The snapshot half of the local cache: one directory, one lock, one file.
//!
//! ```text
//! <dir>/lock        exclusive `File::try_lock`; whoever holds it may write
//! <dir>/notes.json  { "hw": <updated_at or null>, "space": { "id": <n>, "name": "<name>" },
//!                     "notes": [ <Note>, ... ] }
//! ```
//!
//! The snapshot records **which space it mirrors** (`space`): the directory is
//! keyed by the remote's URL and the digest of the token
//! ([`crate::config::cache_dir`]), but a token's space is the operator's to
//! change, so the file says whose notes it holds and the cache compares that
//! with what the remote reports. A snapshot with no `space` was written by a
//! 0.8 binary (which knew no spaces, and kept its cache in a directory keyed by
//! the URL alone, so 0.9 does not normally meet one); it is read as "space
//! unknown", which the cache does not trust (see [`crate::local_cache`]).
//!
//! The directory is created 0700 and its files 0600 (on unix; elsewhere the
//! platform default), because the snapshot holds note bodies. Modes are set
//! explicitly, not only at creation, so a directory or file that already
//! existed with wider ones (an older run, another tool) is tightened. The caller
//! resolves the directory ([`crate::config::cache_dir`]); this module does
//! no environment lookup.
//!
//! [`DiskCache::open`] takes the lock without waiting. The process that gets
//! it is the **writer**: it alone replaces `notes.json`, through a temporary
//! file in the same directory and a rename ([`crate::files::write_atomic`],
//! the pattern `files.rs` uses), so a reader never sees half a file. A
//! process that does not get it is a reader: it may [`DiskCache::read`] the
//! snapshot, once, and then keeps its mirror in memory only. The lock lives as
//! long as the [`DiskCache`] (the OS drops it with the file, so a crashed
//! writer never leaves one behind) and is the only coordination between
//! processes; nothing waits on it.
//!
//! All calls block. The cache runs them on `spawn_blocking`.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::PathBuf;

use jiff::Timestamp;
use notelet_core::Note;
use serde::{Deserialize, Serialize};

/// What `notes.json` holds.
///
/// Times are RFC 3339 strings ending in `Z`, with no trailing zeros in the
/// fraction of a second. A file that has the fraction with 0, 3, 6 or 9
/// digits, as 0.13 wrote it, is read the same.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    /// The highest `updated_at` a listing of the remote had returned when the
    /// snapshot was taken (`None` before the first listing). Polling resumes
    /// from it.
    pub hw: Option<Timestamp>,
    /// The space the notes are of, as the remote reported it. `None` for a
    /// snapshot written before spaces existed (0.8): the notes may be of any
    /// space, so they are not used.
    #[serde(default)]
    pub space: Option<SnapshotSpace>,
    pub notes: Vec<Note>,
}

/// A space as the snapshot records it. A DTO: the domain types carry no
/// serde, so the file's shape is this one, mapped by the cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSpace {
    pub id: i64,
    pub name: String,
}

/// An open cache directory. Dropping it releases the lock.
#[derive(Debug)]
pub struct DiskCache {
    dir: PathBuf,
    writer: bool,
    /// Held for its lock.
    _lock: File,
}

const SNAPSHOT: &str = "notes.json";

impl DiskCache {
    /// Create `dir` (0700) and try to take the lock without waiting. An
    /// `Err` is a directory that cannot be made or a lock the platform
    /// refuses to give; a lock held by another process is not an error, it
    /// makes this a reader (see [`DiskCache::is_writer`]).
    pub fn open(dir: PathBuf) -> io::Result<Self> {
        create_private_dir(&dir)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(dir.join("lock"))?;
        // `mode` above applies only when the file is created
        private_file(&dir.join("lock"))?;
        let writer = match lock.try_lock() {
            Ok(()) => true,
            Err(std::fs::TryLockError::WouldBlock) => false,
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        };
        Ok(Self {
            dir,
            writer,
            _lock: lock,
        })
    }

    /// Whether this process holds the lock and so may [`write`](Self::write).
    pub fn is_writer(&self) -> bool {
        self.writer
    }

    /// The snapshot, or `None` when there is none yet. An unreadable or
    /// malformed file is an `Err`; the caller starts empty.
    pub fn read(&self) -> io::Result<Option<Snapshot>> {
        match std::fs::read(self.dir.join(SNAPSHOT)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Replace the snapshot. Only the lock holder may; for a reader this is
    /// an error and nothing is written.
    pub fn write(&self, snapshot: &Snapshot) -> io::Result<()> {
        if !self.writer {
            return Err(io::Error::other(
                "this process does not hold the cache lock",
            ));
        }
        let bytes = serde_json::to_vec(snapshot).map_err(io::Error::other)?;
        let target = self.dir.join(SNAPSHOT);
        // `write_atomic` gives the new file the mode of the one it replaces,
        // so a file that was ever wider is tightened before (so the copy is
        // never wide) and after
        match private_file(&target) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        crate::files::write_atomic(&target, &bytes)?;
        private_file(&target)
    }

    /// Delete the snapshot (it is of another space than the remote's). Only
    /// the lock holder may; a snapshot that is not there is fine. A reader's
    /// copy stays on disk until the writer replaces it, and is dropped by the
    /// same comparison when it is next read.
    pub fn remove(&self) -> io::Result<()> {
        if !self.writer {
            return Err(io::Error::other(
                "this process does not hold the cache lock",
            ));
        }
        match std::fs::remove_file(self.dir.join(SNAPSHOT)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// Mode 0600 on unix, whatever the file had; elsewhere nothing.
pub(crate) fn private_file(path: &std::path::Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// `dir` and any missing parents, 0700 on unix; an existing `dir` is brought
/// to 0700 too, so a directory made by something else cannot leave bodies
/// readable.
pub(crate) fn create_private_dir(dir: &std::path::Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A scratch directory for the tests of this module and of the cache.
#[cfg(test)]
pub(super) mod testing {
    use std::path::PathBuf;

    /// A fresh path under the system temp dir (not yet created), removed
    /// with everything under it on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!(
                "notelet-cache-test-{}-{tag}-{n}",
                std::process::id()
            )))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::TempDir;
    use super::*;
    use notelet_core::NotePath;

    fn snapshot() -> Snapshot {
        Snapshot {
            hw: Some(Timestamp::now()),
            space: Some(SnapshotSpace {
                id: 7,
                name: "alpha".into(),
            }),
            notes: vec![Note {
                path: NotePath::parse("n/a.md").unwrap(),
                body: "body".into(),
                version: 3,
                updated_at: Timestamp::now(),
                updated_by: "t".into(),
            }],
        }
    }

    #[test]
    fn the_holder_writes_and_a_reader_only_reads() {
        let tmp = TempDir::new("lock");
        let dir = tmp.0.join("a").join("b");
        let first = DiskCache::open(dir.clone()).unwrap();
        assert!(first.is_writer());
        assert_eq!(first.read().unwrap().map(|s| s.notes.len()), None);
        let snap = snapshot();
        first.write(&snap).unwrap();

        let second = DiskCache::open(dir.clone()).unwrap();
        assert!(!second.is_writer(), "the lock is exclusive");
        let read = second.read().unwrap().unwrap();
        assert_eq!(read.hw, snap.hw);
        assert_eq!(read.space, snap.space);
        assert_eq!(read.notes, snap.notes);
        assert!(second.write(&snap).is_err());

        // releasing the lock lets the next open take it
        drop(first);
        drop(second);
        assert!(DiskCache::open(dir).unwrap().is_writer());
    }

    #[test]
    fn a_snapshot_written_by_0_13_is_read() {
        let tmp = TempDir::new("times-old");
        std::fs::create_dir_all(&tmp.0).unwrap();
        // the fraction as 0.13 wrote it (0, 3, 6 or 9 digits, `Z`), and `+00:00`
        std::fs::write(
            tmp.0.join("notes.json"),
            concat!(
                r#"{"hw":"2026-01-02T03:04:05.123456789Z","notes":["#,
                r#"{"path":"a/0.md","body":"","version":1,"updated_at":"2026-01-02T03:04:05Z","updated_by":"t"},"#,
                r#"{"path":"a/3.md","body":"","version":1,"updated_at":"2026-01-02T03:04:05.120Z","updated_by":"t"},"#,
                r#"{"path":"a/6.md","body":"","version":1,"updated_at":"2026-01-02T03:04:05.123400Z","updated_by":"t"},"#,
                r#"{"path":"a/9.md","body":"","version":1,"updated_at":"2026-01-02T03:04:05.123456789+00:00","updated_by":"t"}]}"#
            ),
        )
        .unwrap();
        let read = DiskCache::open(tmp.0.clone())
            .unwrap()
            .read()
            .unwrap()
            .unwrap();
        let at = |nanos| Timestamp::constant(1_767_323_045, nanos);
        assert_eq!(read.hw, Some(at(123_456_789)));
        assert_eq!(
            read.notes.iter().map(|n| n.updated_at).collect::<Vec<_>>(),
            [at(0), at(120_000_000), at(123_400_000), at(123_456_789)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn directory_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("mode");
        // a directory that already exists with loose permissions is tightened
        std::fs::create_dir_all(&tmp.0).unwrap();
        std::fs::set_permissions(&tmp.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cache = DiskCache::open(tmp.0.clone()).unwrap();
        cache.write(&snapshot()).unwrap();
        let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(tmp.0.clone()), 0o700);
        assert_eq!(mode(tmp.0.join("lock")), 0o600);
        assert_eq!(mode(tmp.0.join("notes.json")), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn files_that_already_existed_wide_are_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("wide");
        std::fs::create_dir_all(&tmp.0).unwrap();
        for name in ["lock", "notes.json"] {
            std::fs::write(tmp.0.join(name), b"{}").unwrap();
            let loose = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(tmp.0.join(name), loose).unwrap();
        }
        let cache = DiskCache::open(tmp.0.clone()).unwrap();
        let mode = |name: &str| {
            std::fs::metadata(tmp.0.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode("lock"), 0o600);
        cache.write(&snapshot()).unwrap();
        assert_eq!(mode("notes.json"), 0o600);
    }

    /// What a 0.8 binary wrote has no `space`: it reads as "space unknown".
    #[test]
    fn a_snapshot_without_a_space_reads_as_unknown() {
        let tmp = TempDir::new("v08");
        let cache = DiskCache::open(tmp.0.clone()).unwrap();
        std::fs::write(
            tmp.0.join("notes.json"),
            br#"{"hw":null,"notes":[{"path":"n/a.md","body":"b","version":1,"updated_at":"2026-01-01T00:00:00Z","updated_by":"t"}]}"#,
        )
        .unwrap();
        let read = cache.read().unwrap().unwrap();
        assert_eq!(read.space, None);
        assert_eq!(read.notes.len(), 1);
    }

    #[test]
    fn only_the_holder_removes_the_snapshot() {
        let tmp = TempDir::new("rm");
        let first = DiskCache::open(tmp.0.clone()).unwrap();
        first.write(&snapshot()).unwrap();
        let second = DiskCache::open(tmp.0.clone()).unwrap();
        assert!(second.remove().is_err());
        assert!(tmp.0.join("notes.json").exists());
        first.remove().unwrap();
        assert!(!tmp.0.join("notes.json").exists());
        first.remove().unwrap(); // nothing there is fine
    }

    #[test]
    fn a_malformed_snapshot_is_an_error_not_a_panic() {
        let tmp = TempDir::new("bad");
        let cache = DiskCache::open(tmp.0.clone()).unwrap();
        std::fs::write(tmp.0.join("notes.json"), b"{ not json").unwrap();
        let err = cache.read().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
