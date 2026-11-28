//! `notelet-mcp`: the transport binary. It owns nothing but wiring.
//!
//! ```text
//! notelet-mcp serve     # streamable HTTP MCP at http://<bind>/mcp (default), read-only view at /ui/
//! notelet-mcp stdio     # the same server over stdin/stdout, for local clients
//! notelet-mcp migrate   # apply migrations and exit
//! notelet-mcp import <dir> [--prefix <p>] [--dry-run]   # file tree -> notes (operator)
//! notelet-mcp export <dir> [--prefix <p>]               # notes -> file tree (operator)
//! notelet-mcp token <actor>                             # new bearer token + its NOTELET_TOKENS entry
//! ```
//!
//! Configuration is environment only (see [`config`]): a database URL (or,
//! for `serve` and `stdio`, the URL and token of a remote notelet in its
//! place, see [`remote`]; under `stdio` with `NOTELET_LOCAL_CACHE=true` behind
//! a local cache that starts without waiting for the remote, see
//! [`local_cache`]), bearer tokens (each mapped to the actor it writes as), a bind address, a fallback actor name. There is no config file,
//! because the host (Fly, systemd, a shell) already has a way to set
//! environment variables and a second mechanism would have to be kept in
//! agreement with it.
//!
//! The server itself lives in [`server`] (its local mode, which needs `NOTELET_FILE_ROOT`,
//! adds the file projection of [`files`]); the bundled guides in
//! [`resources`]; token lookup and the per-token actor in [`auth`]; the
//! operator's bulk
//! `import` / `export` (not MCP tools) in [`transfer`]; the read-only
//! browser view (`/ui`, HTTP Basic, no writes) in [`ui`], rendering through
//! [`render`].
//!
//! ## Spaces
//!
//! A store is one tree of paths, and every token reads and writes all of it
//! ([`auth`]: a token only names the actor). The clients are coding agents,
//! and an agent reads what it can list and copies what it has read. So two
//! sets of notes that must not mix (say, the notes of two clients) do mix
//! once they share a store; a path convention such as `client-a/...` is a
//! rule for the agent, not a boundary.
//!
//! The unit that keeps them apart is a **space**, and a space is one
//! instance: one process, one database, one database role, one token table.
//! A client switches spaces by switching its connection (URL and token) and
//! in no other way. notelet has no name for a space and no feature that
//! refers to one; that is the point.
//!
//! - **Space**: a closed world of notes. A path identifies a note inside one
//!   space only.
//! - **Principal**: whoever holds a token of the space. It reads and writes
//!   every note there; nothing finer exists.
//! - **Threat**: mixing by accident, not an attacker. An agent that can list
//!   two sets of notes will carry text from one to the other.
//! - **Unit of the guarantee**: the connection (one URL, one token).
//!
//! Given the operator preconditions below, notelet guarantees:
//!
//! | guarantee | why it holds |
//! |---|---|
//! | **Closed**: a connection reaches the notes and revisions of its own space only, through every tool, `/ui` and `note_dump` | a process opens exactly one store, and refuses to start with both a database and a remote configured ([`config`]) |
//! | **Unnameable**: no argument, path syntax, tool or resource refers to another space | no tool argument selects a store; the resources are the bundled guides |
//! | **Exclusive**: a connection is in one space from start to end | the store is chosen once at startup; there is nothing to switch inside a connection |
//! | **Physical**: two spaces share no database, so a wrong query cannot cross | the SQL names its tables unqualified and uses nothing that reaches another database |
//! | **No carrier**: no notelet mechanism moves a body from one space to another; a transfer is `export` then `import`, run by a person | `import` / `export` exist only on the command line and only with a database ([`transfer`]) |
//!
//! These hold by construction; nothing in the code checks them at run time.
//!
//! ### Operator preconditions
//!
//! Instances do not know each other, so notelet does not check these; they
//! are the operator's to keep, and breaking one is a configuration mistake.
//!
//! - Each space has its own database, and its database role has no rights on
//!   another space's database.
//! - No instance of one space uses an instance of another as its store
//!   (`NOTELET_REMOTE_URL`, see [`remote`]).
//! - Tokens are per space: the same token is not listed in two instances.
//! - Each client registration has its own `NOTELET_FILE_ROOT`. A file under
//!   the root does not record which store it came from, so with a shared root
//!   a body written by `to_file` from one space can be put into another by
//!   `from_file` ([`files`]).
//! - A URL keeps pointing at the same store. The local cache is keyed by the
//!   remote URL alone ([`local_cache`]); if the store behind a URL changes,
//!   delete the cache directory.
//! - `import` / `export` are run with the database URL of the intended space.
//! - A stdio registration sets its variables itself (`NOTELET_DATABASE_URL`
//!   or `NOTELET_REMOTE_URL`, `NOTELET_FILE_ROOT`) instead of inheriting
//!   them; an inherited global `DATABASE_URL` counts as a database URL.
//!
//! ### Not provided, and why
//!
//! - **Device, session or connection-count management.** The principal is
//!   the token holder; where and how often it connects is outside the model.
//!   It would stop no mixing and would break ordinary use (several agent
//!   sessions at once). Revocation is "remove the line and restart"
//!   ([`auth`]).
//! - **What a holder of two connections does with what it read.** The
//!   guarantee is per connection. Giving one agent two connections is the
//!   holder's choice, like holding the keys to two environments.
//! - **Separation of local copies.** The local cache, the file root and an
//!   `export` tree put bodies on the client machine when the operator turns
//!   them on; they are protected by file permissions only.
//! - **A space in a reference.** `notelet:<path>@v<version>` ([`render`])
//!   carries a path and a version. Resolved in another space it names another
//!   note.
//! - **Sync or references between spaces.** Separation is preferred over
//!   convenience.
//! - **Erasing history.** `note_delete` keeps the removed body as a revision,
//!   and `note_history` answers for a path whose note is gone. After a note is
//!   moved to another space and deleted, its body can still be read in the
//!   space it left. Removing it is a database operation outside notelet.
//! - **Secrecy from the operator or the host.** Bodies are plain text in
//!   Postgres.
//!
//! ### The cause behind the local preconditions
//!
//! An instance has no identity, so local state (a file under the file root,
//! a cache snapshot, a reference) cannot say which store it belongs to. The
//! shared file root, the reused URL and the space-less reference are all this
//! one gap. It is left to these docs and the operator while spaces are few.
//! Closing it would mean an instance name written into local state, so that a
//! mismatch is refused, and a check that finds two registrations sharing a
//! file root; neither exists.

mod auth;
mod config;
mod files;
mod local_cache;
mod remote;
mod render;
mod resources;
mod server;
mod transfer;
mod ui;

use std::sync::Arc;

use clap::{Parser, Subcommand};
use notelet_core::{NoteRepo, NoteService, PgNoteRepo};

use crate::config::{Backend, Config};
use crate::local_cache::{Connected, DiskCache, LocalCache};
use crate::remote::RemoteNoteRepo;

#[derive(Parser)]
#[command(
    name = "notelet-mcp",
    version,
    about = "notelet: a thin hosted Markdown note store over MCP"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve MCP over streamable HTTP (default).
    Serve,
    /// Serve MCP over stdio (one local client).
    Stdio,
    /// Apply migrations and exit.
    Migrate,
    /// Import every regular file under DIR as a note (operator bulk load).
    Import {
        /// Directory to walk recursively.
        dir: std::path::PathBuf,
        /// Path prefix for every note, e.g. `projects/x`.
        #[arg(long)]
        prefix: Option<String>,
        /// Report what would be created / updated without writing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Make a bearer token for ACTOR and print it with its NOTELET_TOKENS entry
    /// (needs no database).
    Token {
        /// Name written to `updated_by` by this token: `[A-Za-z0-9._-]{1,64}`.
        actor: String,
    },
    /// Write every note (under --prefix) to DIR as a file tree.
    Export {
        /// Destination directory (created as needed).
        dir: std::path::PathBuf,
        /// Only notes whose path starts with this.
        #[arg(long)]
        prefix: Option<String>,
    },
}

/// The directives added to the filter text unless it already names the
/// target (see the comment in `main`). The match is on the exact target:
/// the text of a directive before its first `=` or `[`, trimmed. A
/// sub-target such as `rmcp::transport` does not count as naming `rmcp`;
/// it stays more specific than the added hold, so it still wins.
fn extra_directives(raw: &str) -> Vec<&'static str> {
    let named: Vec<&str> = raw
        .split(',')
        .map(|d| d.split(['=', '[']).next().unwrap_or("").trim())
        .collect();
    [("rmcp", "rmcp=info"), ("sqlx", "sqlx=warn")]
        .into_iter()
        .filter(|(target, _)| !named.contains(target))
        .map(|(_, d)| d)
        .collect()
}

/// A fresh token: `nlt_` and 32 random bytes from the operating system, as hex.
fn new_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no system randomness: {e}"))?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{}{hex}", auth::TOKEN_PREFIX))
}

/// `notelet-mcp token <actor>`: print the token for the client and the line
/// for the server's `NOTELET_TOKENS` (the token itself is never stored).
fn print_token(actor: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        auth::valid_actor(actor),
        "actor must match [A-Za-z0-9._-]{{1,64}}"
    );
    let token = new_token()?;
    let hex: String = auth::digest(&token)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    println!("token (give to the client, keep secret): {token}");
    println!("entry (add to NOTELET_TOKENS or NOTELET_TOKENS_FILE): {actor}:{hex}");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // stderr only: stdout is the protocol channel in stdio mode, and a
    // daemon's stderr is its log. No ANSI: the reader is a file or journal.
    // `rmcp` is held at `info` because its `debug` events carry whole
    // requests and results, i.e. note bodies: `RUST_LOG=debug` must not
    // print them. `sqlx` is held at `warn` (statement logging is noise; slow
    // statements stay visible). Naming either target in `RUST_LOG` wins.
    let raw = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into());
    let mut filter = tracing_subscriber::EnvFilter::try_new(&raw)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    for d in extra_directives(&raw) {
        if let Ok(d) = d.parse() {
            filter = filter.add_directive(d);
        }
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();

    let cli = Cli::parse();
    if let Some(Cmd::Token { actor }) = &cli.cmd {
        return print_token(actor);
    }
    let (cfg, backend) = Config::from_env()?;

    match cli.cmd.unwrap_or(Cmd::Serve) {
        Cmd::Stdio => {
            cfg.check_file_root()?;
            let mut backend = backend;
            backend.read_local_cache_env()?;
            let (repo, cache) = open_stdio_repo(&backend).await?;
            let svc = Arc::new(NoteService::new(repo));
            let ran =
                server::run_stdio(svc, cfg.actor, cfg.file_root.map(files::FileRoot::new)).await;
            close_cache(cache).await;
            ran
        }
        Cmd::Serve => {
            cfg.check_file_root()?;
            let svc = Arc::new(NoteService::new(open_serving_repo(&backend).await?));
            server::run_http(svc, cfg).await
        }
        Cmd::Migrate => {
            let repo = PgNoteRepo::connect(backend.database_url("migrate")?).await?;
            repo.migrate().await?;
            tracing::info!("migrations applied");
            Ok(())
        }
        Cmd::Import {
            dir,
            prefix,
            dry_run,
        } => {
            let repo = PgNoteRepo::connect(backend.database_url("import")?).await?;
            // A dry run only reads; it must not change the schema either.
            if !dry_run {
                repo.migrate().await?;
            }
            let svc = NoteService::new(Arc::new(repo));
            let summary =
                transfer::import(&svc, &dir, prefix.as_deref(), dry_run, &cfg.actor).await?;
            println!("{summary}{}", if dry_run { " (dry run)" } else { "" });
            Ok(())
        }
        Cmd::Export { dir, prefix } => {
            let repo = PgNoteRepo::connect(backend.database_url("export")?).await?;
            let svc = NoteService::new(Arc::new(repo));
            let summary = transfer::export(&svc, &dir, prefix.as_deref()).await?;
            println!("{summary}");
            Ok(())
        }
        Cmd::Token { .. } => unreachable!("handled before the database is opened"),
    }
}

/// The store `serve` and `stdio` run on: Postgres (migrated on start), or
/// the remote notelet, in which case nothing is migrated and no database is
/// touched. A remote is connected here, so an unreachable one stops the start.
async fn open_serving_repo(backend: &Backend) -> anyhow::Result<Arc<dyn NoteRepo>> {
    Ok(match backend {
        Backend::Database(url) => {
            let repo = PgNoteRepo::connect(url).await?;
            repo.migrate().await?;
            Arc::new(repo)
        }
        Backend::Remote(r) => {
            tracing::info!("using a remote notelet as the store");
            Arc::new(RemoteNoteRepo::connect(&r.url, r.token.as_deref()).await?)
        }
    })
}

/// The store `stdio` runs on: [`open_serving_repo`], except that a remote with
/// `NOTELET_LOCAL_CACHE=true` is wrapped in the [`local_cache`] instead and
/// nothing is awaited: the cache connects in the background (or in the first
/// call that needs the remote), and starts answering at once if it has a
/// snapshot. The cache is also returned, so that its end can be run (see
/// [`close_cache`]). `serve` never uses it, and the switch is unused with a
/// database.
async fn open_stdio_repo(
    backend: &Backend,
) -> anyhow::Result<(Arc<dyn NoteRepo>, Option<LocalCache>)> {
    let r = match backend {
        Backend::Remote(r) if r.cache => r,
        _ => return Ok((open_serving_repo(backend).await?, None)),
    };
    let disk = match r.cache_dir.clone() {
        Some(dir) => match tokio::task::spawn_blocking(move || DiskCache::open(dir)).await? {
            Ok(disk) => Some(disk),
            Err(e) => {
                tracing::warn!(error = %e, "local cache: the cache directory is unusable; keeping the cache in memory only");
                None
            }
        },
        None => {
            tracing::warn!("local cache: no cache directory (neither XDG_CACHE_HOME nor HOME is an absolute path); keeping the cache in memory only");
            None
        }
    };
    let cache = LocalCache::new(disk).await;
    let (url, token) = (r.url.clone(), r.token.clone());
    cache.spawn(move || {
        let (url, token) = (url.clone(), token.clone());
        async move {
            let remote = Arc::new(RemoteNoteRepo::connect(&url, token.as_deref()).await?);
            let probe = remote.clone();
            Ok(Connected::new(remote).closed_when(move || probe.is_closed()))
        }
    });
    tracing::info!("using a remote notelet as the store, behind a local cache");
    Ok((Arc::new(cache.clone()), Some(cache)))
}

/// The explicit end of the local cache: stop its task and write a pending
/// change to the snapshot (a drop does neither). It runs when `stdio` returns,
/// that is when stdin reaches EOF, and not when the process is ended by a
/// signal; then up to one persist interval (30 s) of changes is not written.
/// That loses nothing that matters: the writes are already on the remote, and
/// the next start's full relist repairs the snapshot.
async fn close_cache(cache: Option<LocalCache>) {
    if let Some(cache) = cache {
        cache.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::{extra_directives, new_token};

    /// `initialize` must not wait for the remote: with the local cache on,
    /// `stdio` opens its store without awaiting the connect. Here the
    /// remote accepts connections and never answers; the plain remote would
    /// wait for it for 30 s.
    #[tokio::test]
    async fn the_local_cache_starts_without_waiting_for_the_remote() {
        use crate::config::{Backend, RemoteConfig};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let held = tokio::spawn(async move {
            let mut conns = Vec::new();
            while let Ok(c) = listener.accept().await {
                conns.push(c);
            }
        });
        let backend = Backend::Remote(RemoteConfig {
            url,
            token: None,
            cache: true,
            cache_dir: None,
        });
        let (_repo, cache) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::open_stdio_repo(&backend),
        )
        .await
        .expect("the start waited for the remote")
        .unwrap();
        assert!(cache.is_some());
        held.abort();
    }

    #[test]
    fn tokens_are_prefixed_hex_and_differ() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        let hex = a.strip_prefix("nlt_").expect("prefix");
        assert_eq!(hex.len(), 64);
        assert!(hex.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn both_held_by_default() {
        assert_eq!(extra_directives("info"), vec!["rmcp=info", "sqlx=warn"]);
    }

    #[test]
    fn named_target_is_left_alone() {
        assert_eq!(extra_directives("debug,rmcp=debug"), vec!["sqlx=warn"]);
        assert_eq!(extra_directives("sqlx=trace"), vec!["rmcp=info"]);
        assert_eq!(extra_directives(" rmcp = trace "), vec!["sqlx=warn"]);
    }

    #[test]
    fn sub_targets_do_not_count_as_naming() {
        assert_eq!(
            extra_directives("debug,rmcp::transport=trace"),
            vec!["rmcp=info", "sqlx=warn"]
        );
        assert_eq!(
            extra_directives("sqlx::query=debug"),
            vec!["rmcp=info", "sqlx=warn"]
        );
    }
}
