//! `notelet-mcp watch`: send the files put under the file root to their notes,
//! without anyone calling `note_put`.
//!
//! ```text
//! notelet-mcp watch --include <pattern>... --ext <list> [--max-bytes 262144]
//!                   [--interval 30] [--settle 60] [--once] [--dry-run]
//!
//! agent ── note_put(from_file, expected_version) ──▶ note      the agent keeps the base (unchanged)
//! watch ── walk ─ settle ─ read_body ─ secret check ─ put(recorded version) ──▶ note
//!            └ record: space id, state per path, last round (on this machine)
//! ```
//!
//! # What it keeps, and what it does not
//!
//! The file projection of `note_get` / `note_put` stores nothing beside a
//! file, and notelet has no directory sync. That left one gap: a file that is
//! only written to disk never becomes a note, unless whoever wrote it also
//! remembers to put it. So `watch` does keep something: **a one-way send from
//! files to notes, and for it a record of the last version sent** per path.
//! There is still no two-way sync, no merge, no propagation of deletions, no
//! checkout and no commit history. Work that needs those belongs in git.
//!
//! The core's model, its port and the MCP tools do not change: `watch` is an
//! adapter beside `stdio`, and every write it makes is an ordinary put.
//!
//! # A path whose file a put also writes
//!
//! A path can be a target of `watch` and of `NOTELET_WRITE_FILES`
//! ([`crate::write_files`]) at once. There is still no merge:
//!
//! - After a put or an append through that process, the file has the note's
//!   body, so `watch` only records the version: no second version, no
//!   conflict.
//! - A file edited by hand is sent by `watch`. A put that comes first leaves
//!   the file (`kept`), and `watch` reports the conflict; neither body is
//!   lost.
//!
//! # What is sent
//!
//! `--include` and `--ext` are required and have no default ([`include`]).
//! Nothing deeper than the deepest pattern is read. The note path of a file is
//! its path relative to `NOTELET_FILE_ROOT`. A matching file is left out, and
//! counted, when it is hidden (or under a hidden directory), a symlink (links
//! to directories are not followed either), over `--max-bytes`, not UTF-8,
//! holds a NUL character (the store does not take one, so it is never sent),
//! or its relative path is not a note path. What cannot be read counts as
//! `failed` and is not taken for absent; what is gone by the time it is looked
//! at is simply not there (the file root excepted).
//!
//! The store is a remote notelet (`NOTELET_REMOTE_URL`); a database is
//! refused, and the local cache is not used.
//!
//! # One file
//!
//! 1. A file changed (mtime or ctime, the newer) less than `--settle` seconds
//!    ago is left to a later round. An mtime ahead of the clock is not used:
//!    the ctime alone says when such a file changed.
//! 2. A stat equal to the recorded one ends it: nothing is read or sent.
//! 3. It is read with [`crate::files::FileRoot::read_body`]; a stat that
//!    differs after the read leaves it to a later round. A file with the
//!    header lines of a conflict file is stopped as unresolved.
//! 4. A body with the hash of the last one sent only updates the recorded
//!    stat.
//! 5. A body that holds a secret of a known shape is held ([`secret`]). A URL
//!    with a password whose host is loopback is not counted as one.
//! 6. It is sent. **Whether the version holds is decided by the put of the
//!    server alone.** With a recorded version, that version is the
//!    `expected_version`. Without one, a path that has a history (it may have
//!    been deleted) is not put; else it is put as a new note. When the put
//!    loses, or is not tried, the note is read and [`decide::reconcile`]d:
//!    the same body is adopted as the base, another body is a conflict, and a
//!    note that is gone is not created again. [`decide::delivery`] says which
//!    of the two it is, also for a dry run, which reads the note where this
//!    would put.
//!
//! A file that is gone changes nothing: the note stays, and so does the record.
//!
//! A call that fails while the remote still says which space it is in is a
//! refusal of that file: the round goes on. The file counts as `failed` in
//! every round, is warned of once, and is not sent again until its stat changes
//! or ten minutes pass. That is kept in the memory of the process, not in the
//! record.
//!
//! The record of a round names what failed in it, each path with the reason
//! that was logged ([`state::Failures`]); `service status` shows them.
//!
//! A stopped file (conflict or held) is looked at again when its stat changes,
//! from step 1, and otherwise ten minutes after the last look
//! ([`decide::on_review`]). For a conflict the note is only compared with the
//! file: **nothing is sent**, and a note that has the file's body (someone put
//! it by hand) is adopted. A held file is first checked again as in step 5, by
//! the build that runs now. While a secret is still found it is treated like a
//! conflict. Once none is found, what held it is gone and it is sent as in
//! step 6, from the base it had before it stopped: a file that an earlier check
//! held by mistake goes in without anyone touching it. A conflict is resolved
//! with what is already there: `note_put { from_file, expected_version,
//! on_conflict: "mark" }` and `note_restore`.
//!
//! # The record and the space
//!
//! See [`state`] for the file. Every round asks the remote for its space
//! before anything is sent; another id than the recorded one sends nothing and
//! is reported until a person removes the record (dropping it here would
//! create every file anew in the other space).
//!
//! # Running
//!
//! Without `--once` it runs a round every `--interval` seconds. A remote that
//! cannot be used (it does not answer, or the token's space is gone) is a
//! warning and another try at the next round; a mistake in the setup (a bad
//! pattern, no file root, a refused token) ends the process. When another
//! `watch` of the same remote and root holds the lock it says so and exits 0,
//! so that a service manager does not start it again and again. SIGTERM and
//! SIGINT finish the file in hand, write the record and exit 0. With `--once`,
//! an unreachable remote, another space and a held lock are errors. `--dry-run` (one round) writes neither notes nor the record and
//! takes no lock; it prints what it would do.
//!
//! # Known limitations
//!
//! - Only what a file holds once it has settled is kept. It is sent at most
//!   settle + interval after its last change (about 90 seconds by default);
//!   content overwritten before that is not kept, and a file that is written
//!   all the time is not sent until it rests.
//! - When the token's space changes during a round, the rest of that round can
//!   reach the new space.
//! - A file that is also put by hand makes whichever comes second a conflict,
//!   when the two bodies differ.
//! - On a path whose file a put also writes: when another client writes the
//!   note after that write and before `watch` has sent the file (about 90
//!   seconds by default), `watch` reports a conflict although nobody edited
//!   the file. The next put or append of that process on the path, or
//!   `note_get` with `to_file`, resolves it.
//! - Only secrets of a fixed shape are found.
//! - When the process dies after a put and before the record is written, and
//!   the file changes after that, it is reported as diverged (nothing is
//!   overwritten).

pub mod decide;
pub mod include;
mod scan;
pub mod secret;
pub mod state;
#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use notelet_core::{CoreError, NoteService, Space};

use self::include::Select;
use self::scan::{round, Ctx, Memory, Refusals, RoundEnd};
use self::state::{state_dir, Record, RecordFile};
use crate::auth::Actor;
use crate::config::{Backend, Config};
use crate::remote::RemoteNoteRepo;

/// The arguments of `notelet-mcp watch`.
#[derive(Debug, clap::Args)]
pub struct WatchArgs {
    /// Which files, as a path pattern relative to NOTELET_FILE_ROOT; `*`
    /// matches inside one segment. Give it once per pattern.
    #[arg(long, required = true)]
    pub(crate) include: Vec<String>,
    /// The extensions to send, separated by `,` (case does not matter).
    #[arg(long, required = true, value_delimiter = ',')]
    pub(crate) ext: Vec<String>,
    /// Leave out files larger than this.
    #[arg(long, default_value_t = 262_144)]
    max_bytes: u64,
    /// Seconds between two rounds.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    interval: u64,
    /// Seconds a file must be unchanged before it is read.
    #[arg(long, default_value_t = 60)]
    settle: u64,
    /// Run one round and exit.
    #[arg(long)]
    pub(crate) once: bool,
    /// Print what one round would do, and write nothing.
    #[arg(long)]
    pub(crate) dry_run: bool,
}

/// The store of a connected `watch`.
#[async_trait]
trait Target: Send + Sync {
    /// The notes of the space.
    fn notes(&self) -> &NoteService;
    /// Ask now which space the notes are of.
    async fn space(&self) -> Result<Space, CoreError>;
}

/// How `watch` gets its store, at start and again after it was lost.
#[async_trait]
trait Connector: Send + Sync {
    async fn connect(&self) -> Result<Box<dyn Target>, CoreError>;
}

struct RemoteTarget {
    repo: Arc<RemoteNoteRepo>,
    notes: NoteService,
}

#[async_trait]
impl Target for RemoteTarget {
    fn notes(&self) -> &NoteService {
        &self.notes
    }

    async fn space(&self) -> Result<Space, CoreError> {
        self.repo.current_space().await
    }
}

struct RemoteConnector {
    url: String,
    token: Option<String>,
}

#[async_trait]
impl Connector for RemoteConnector {
    async fn connect(&self) -> Result<Box<dyn Target>, CoreError> {
        let repo = Arc::new(RemoteNoteRepo::connect(&self.url, self.token.as_deref()).await?);
        let notes = NoteService::new(repo.clone());
        Ok(Box::new(RemoteTarget { repo, notes }))
    }
}

/// Everything decided before the first round.
struct Settings {
    ctx: Ctx,
    interval: Duration,
    once: bool,
    /// Where the record of this remote and root is.
    state_dir: PathBuf,
}

/// `notelet-mcp watch`: check the setup, then [`run`].
pub async fn command(args: WatchArgs, cfg: Config, backend: Backend) -> anyhow::Result<()> {
    let Backend::Remote { remote, .. } = backend else {
        anyhow::bail!(
            "`watch` sends to a remote notelet: set NOTELET_REMOTE_URL (and unset \
             NOTELET_DATABASE_URL / DATABASE_URL)"
        );
    };
    let select = Select::parse(&args.include, &args.ext)?;
    cfg.check_file_root()?;
    let Some(root) = cfg.file_root else {
        anyhow::bail!("`watch` needs NOTELET_FILE_ROOT: the directory whose files are sent");
    };
    let root = tokio::task::spawn_blocking(move || std::fs::canonicalize(root))
        .await?
        .map_err(|e| anyhow::anyhow!("NOTELET_FILE_ROOT cannot be opened: {}", e.kind()))?;
    // paths are taken as they are: they need not be UTF-8
    let Some(state_dir) = state_dir(
        &remote.url,
        &root,
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    ) else {
        anyhow::bail!(
            "`watch` has nowhere to keep its record: set XDG_STATE_HOME or HOME to an absolute path"
        );
    };
    let settings = Settings {
        ctx: Ctx {
            root,
            select,
            max_bytes: args.max_bytes,
            settle: Duration::from_secs(args.settle),
            by: Actor::new(&cfg.actor),
            dry_run: args.dry_run,
        },
        interval: Duration::from_secs(args.interval),
        once: args.once || args.dry_run,
        state_dir,
    };
    let connector = RemoteConnector {
        url: remote.url,
        token: remote.token,
    };
    let stop = stop_on_signal()?;
    run(settings, &connector, stop, &mut std::io::stdout()).await
}

/// A flag that turns true on SIGTERM or SIGINT (Ctrl-C where there are no
/// signals).
fn stop_on_signal() -> anyhow::Result<tokio::sync::watch::Receiver<bool>> {
    let (tx, rx) = tokio::sync::watch::channel(false);
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        tokio::spawn(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            // an error is a receiver that is gone: the process is ending
            let _ = tx.send(true);
        });
    }
    #[cfg(not(unix))]
    tokio::spawn(async move {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::warn!(error = %e, "cannot wait for Ctrl-C");
            std::future::pending::<()>().await;
        }
        let _ = tx.send(true);
    });
    Ok(rx)
}

/// Take the lock, load the record, and run rounds until `stop` (or one round).
async fn run(
    settings: Settings,
    connector: &dyn Connector,
    mut stop: tokio::sync::watch::Receiver<bool>,
    out: &mut (dyn Write + Send),
) -> anyhow::Result<()> {
    let dir = settings.state_dir.clone();
    let dry_run = settings.ctx.dry_run;
    let loaded = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let file = if dry_run {
            RecordFile::unlocked(&dir)
        } else {
            match RecordFile::lock(&dir)? {
                Some(file) => file,
                None => return Ok(None),
            }
        };
        let record: Record = file.load()?;
        Ok(Some((file, record)))
    })
    .await??;
    let Some((file, record)) = loaded else {
        anyhow::ensure!(
            !settings.once,
            "another watch of this remote and file root is running"
        );
        tracing::info!("another watch of this remote and file root is running; nothing to do");
        return Ok(());
    };

    let mut memory = Memory {
        record,
        refused: Refusals::default(),
    };
    let mut target: Option<Box<dyn Target>> = None;
    loop {
        if target.is_none() {
            let connected = tokio::select! {
                connected = connector.connect() => connected,
                _ = stop.wait_for(|s| *s) => break,
            };
            match connected {
                Ok(connected) => target = Some(connected),
                Err(e) if settings.once || crate::remote::token_refused(&e) => {
                    return Err(anyhow::Error::new(e).context("connecting to the remote"));
                }
                Err(e) => {
                    tracing::warn!(error = %e.chain(), "cannot connect to the remote; trying again");
                }
            }
        }
        if let Some(connected) = target.as_deref() {
            let end = round(
                &settings.ctx,
                &mut memory,
                &file,
                connected,
                Timestamp::now(),
                &stop,
                &mut *out,
            )
            .await?;
            match end {
                RoundEnd::Done => {}
                RoundEnd::SpaceChanged => anyhow::ensure!(
                    !settings.once,
                    "the remote is not in the space of the record {}: nothing was sent",
                    file.path().display()
                ),
                RoundEnd::Unusable(e) => {
                    if settings.once {
                        return Err(anyhow::Error::new(e).context("the remote could not be used"));
                    }
                    tracing::warn!(error = %e.chain(), "the remote could not be used; trying again");
                    // connect anew next time: that is where a refused token shows
                    target = None;
                }
            }
        }
        if settings.once || *stop.borrow() {
            break;
        }
        tokio::select! {
            () = tokio::time::sleep(settings.interval) => {}
            _ = stop.wait_for(|s| *s) => break,
        }
    }
    Ok(())
}
