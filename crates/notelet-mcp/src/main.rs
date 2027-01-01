//! `notelet-mcp`: the transport binary. It owns nothing but wiring.
//!
//! ```text
//! notelet-mcp serve     # streamable HTTP MCP at http://<bind>/mcp (default), read-only view at /ui/s/<space>/
//! notelet-mcp stdio     # the same server over stdin/stdout, for local clients
//! notelet-mcp migrate   # apply migrations and exit
//! notelet-mcp watch --include <pattern>... --ext <list>  # send files under the file root to a remote
//! notelet-mcp service install --name <name> -- <watch arguments>  # watch as a systemd user service (Linux)
//! notelet-mcp service status [--name <name>]
//! notelet-mcp service uninstall --name <name>
//! notelet-mcp import <dir> --space <name> [--prefix <p>] [--dry-run]   # file tree -> notes (operator)
//! notelet-mcp export <dir> --space <name> [--prefix <p>]               # notes -> file tree (operator)
//! notelet-mcp space list                                # the spaces and their ids (operator)
//! notelet-mcp space create <name>                       # a new, empty space
//! notelet-mcp space rename <old> <new>                  # same space, new name
//! notelet-mcp space delete <name> --yes                 # the space with every note and revision
//! notelet-mcp token <actor> [--space <name>]            # new bearer token + its NOTELET_TOKENS entry
//! ```
//!
//! Configuration is environment only (see [`config`]): a database URL (or,
//! for `serve`, `stdio` and `watch`, the URL and token of a remote notelet in
//! its place, see [`remote`]; under `stdio` with `NOTELET_LOCAL_CACHE=true` behind
//! a local cache that starts without waiting for the remote, see
//! [`local_cache`]), bearer tokens (each mapped to the space it reaches and
//! the actor it writes as), a bind address, a fallback actor name, and with a
//! database and no per-token spaces the space itself (`NOTELET_SPACE`). There
//! is no config file, because the host (Fly, systemd, a shell) already has a
//! way to set environment variables and a second mechanism would have to be
//! kept in agreement with it.
//!
//! The server itself lives in [`server`] (its local mode, which needs `NOTELET_FILE_ROOT`,
//! adds the file projection of [`files`]); writing the file of a note that was
//! put or appended to, for the paths of `NOTELET_WRITE_FILES`, in
//! [`write_files`]; the path patterns it shares with `watch` in [`pattern`];
//! the bundled guides in
//! [`resources`]; token lookup, and the one resolution of a call to a space,
//! an actor and a service, in [`auth`]; the operator's bulk
//! `import` / `export` (not MCP tools) in [`transfer`]; the read-only
//! browser view (`/ui/s/<space>/`, HTTP Basic or, with `NOTELET_UI_SECRET`,
//! a session cookie from a QR-code login, no writes) in [`ui`], rendering
//! through [`render`]; the signed codes and cookies of that login in
//! [`ui_login`]; the wire vocabulary shared by the server and the remote
//! adapter (the body of a failed tool result, and the names of the
//! validation reasons) in [`wire`]; `watch`, which puts the files under the
//! file root to their notes as they change, in [`watch`]; `service`, which
//! registers a `watch` as a systemd user service and reports on it (Linux
//! only, and it opens no store), in [`service`].
//!
//! ## Spaces
//!
//! A **space** is a named, closed set of notes in one store: the way to keep
//! sets of notes that must not mix (the notes of two clients, say) and to
//! manage them by name. The model is in `notelet_core` (crate doc, "Spaces");
//! this is how the entry point uses it.
//!
//! - **A call reaches exactly one space, and the entry point decides which.**
//!   The decision is the credential (a token's entry names its space) or, for
//!   `stdio` and a `serve` without tokens, the start-up configuration
//!   (`NOTELET_SPACE`). It is never a tool argument: no tool takes a space,
//!   so an agent cannot name another one, and a call whose space cannot be
//!   decided is refused. There is no default space. The values and where
//!   they are decided are [`auth`]'s ([`auth::Bound`], [`auth::Binding`]).
//! - **A database store needs a space; a remote store cannot have one.** With
//!   Postgres every token entry is `<space>/<actor>:<sha256>` and a start with
//!   no tokens needs `NOTELET_SPACE`; an entry without a space, or naming a
//!   space that does not exist, stops the start. When this process uses
//!   another notelet as its store, that notelet decides the space by the token
//!   it is given, so a space in a local entry, or `NOTELET_SPACE`, stops the
//!   start; the process learns its space by asking the remote's
//!   `space_current` when it connects ([`remote`]), and a remote that has no
//!   such tool (a 0.8 server) is refused: upgrade the remote first
//!   ([`config`]).
//! - **Knowing where you are.** The read-only tool `space_current` answers the
//!   id and name of the call's space. The browser view puts the space in every
//!   URL and in its heading, and a token of another space gets `401`
//!   ([`ui`]). The local cache of a remote is keyed by URL and token and
//!   remembers the space it mirrored, and drops its snapshot when the remote
//!   reports another ([`local_cache`]).
//! - **Managing spaces** is the operator's: `notelet-mcp space list | create
//!   | rename | delete`, with a database only (like `import` and `export`,
//!   refused for a remote store). There is no tool for it. Tokens are read
//!   once at start-up, so adding a space takes four steps, not one: create
//!   it, issue a token (`notelet-mcp token <actor> --space <name>`), add the
//!   entry, restart; and after a rename or a delete, fix the entries and
//!   restart. A write that reaches a space deleted under a running server
//!   answers `kind: "SpaceNotFound"`.
//! - **Upgrading from 0.8** (migration `0002` puts every existing note in a
//!   space called `default` and cannot be undone; a 0.8 binary does not run on
//!   the new schema): list the tokens as `default/<actor>:<sha256>` (or set
//!   `NOTELET_SPACE=default`), deploy, `space rename default <name>`, update
//!   the entries, restart. A client of a 0.8 server keeps working against a
//!   0.9 one, because the tools keep their shape; a 0.9 process that uses a
//!   remote store needs a 0.9 remote, because it asks `space_current`.
//!
//! What the separation is **not**: it is not physical. All spaces share two
//! tables, and what keeps them apart is the space the bound repository holds
//! plus the contract test of `notelet_core`. A space that must be physically
//! apart is a second store. And three things are decided on purpose and
//! left as they are, because local state does not say which space it belongs
//! to:
//!
//! - **Files** under `NOTELET_FILE_ROOT` carry no space ([`files`]): two
//!   registrations sharing a root can carry a body across spaces. Use one root
//!   per registration.
//! - **References** `notelet:<path>@v<version>` are relative to their space
//!   ([`render`]); resolved in another space they name another note.
//! - **Moving notes** between spaces is `export --space a`, `import --space b`
//!   by hand; the revisions stay in the space the notes left, and only
//!   deleting that space removes them.
//!
//! The cache and the browser view are fixed (they know their space); the file
//! root and the reference are not.
//!
//! Not provided: device, session or connection-count management (the
//! principal is the token holder; where and how often it connects is outside
//! the model, and it would stop no mixing); what a holder of tokens of two
//! spaces does with what it read; secrecy from the operator or the host
//! (bodies are plain text in Postgres); row-level security.

mod auth;
mod config;
mod files;
mod local_cache;
mod pattern;
mod remote;
mod render;
mod resources;
mod server;
mod service;
mod transfer;
mod ui;
mod ui_login;
mod watch;
mod wire;
mod write_files;

use std::sync::Arc;

use clap::{Parser, Subcommand};
use notelet_core::{CoreError, NoteService, PgSpaces, SpaceName, SpaceService};

use crate::auth::{Access, Actor, Bound, CurrentSpace, Resolver};
use crate::config::{Config, DatabaseUrl, Mode, RemoteConfig, ServePlan};
use crate::local_cache::{DiskCache, LocalCache};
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

/// A space name on the command line, checked once by the core's parser.
fn parse_space(raw: &str) -> Result<SpaceName, String> {
    SpaceName::parse(raw).map_err(|e| e.to_string())
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve MCP over streamable HTTP (default).
    Serve,
    /// Serve MCP over stdio (one local client).
    Stdio,
    /// Apply migrations and exit.
    Migrate,
    /// Put the files under NOTELET_FILE_ROOT to a remote notelet as they
    /// change.
    Watch(watch::WatchArgs),
    /// Run `watch` as a systemd user service (Linux only).
    Service {
        #[command(subcommand)]
        cmd: service::ServiceCmd,
    },
    /// Import every regular file under DIR as a note of one space (operator bulk load).
    Import {
        /// Directory to walk recursively.
        dir: std::path::PathBuf,
        /// The space to import into; it must exist (`space create`).
        #[arg(long, value_parser = parse_space)]
        space: SpaceName,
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
        /// The space the token reaches, for the entry of a database store
        /// (`<space>/<actor>:<sha256>`). Without it the entry is the one of a
        /// remote store (`<actor>:<sha256>`).
        #[arg(long, value_parser = parse_space)]
        space: Option<SpaceName>,
    },
    /// Write every note (under --prefix) of one space to DIR as a file tree.
    Export {
        /// Destination directory (created as needed).
        dir: std::path::PathBuf,
        /// The space to export; it must exist.
        #[arg(long, value_parser = parse_space)]
        space: SpaceName,
        /// Only notes whose path starts with this.
        #[arg(long)]
        prefix: Option<String>,
    },
    /// Manage the spaces of the database (operator; not for a remote store).
    Space {
        #[command(subcommand)]
        cmd: SpaceCmd,
    },
}

/// `notelet-mcp space ...`: the operator's management of spaces. Spaces are
/// not managed through MCP, so an agent cannot make or remove one.
#[derive(Subcommand)]
enum SpaceCmd {
    /// List the spaces: id and name, ordered by name.
    List,
    /// Make a new, empty space. Then issue a token for it and list the token
    /// in NOTELET_TOKENS as `<space>/<actor>:<sha256>`, and restart `serve`.
    Create {
        #[arg(value_parser = parse_space)]
        name: SpaceName,
    },
    /// Change a space's name; its notes, revisions and history stay with it.
    /// Fix the token entries (and NOTELET_SPACE) to the new name and restart.
    Rename {
        #[arg(value_parser = parse_space)]
        old: SpaceName,
        #[arg(value_parser = parse_space)]
        new: SpaceName,
    },
    /// Delete a space with every note and revision in it. It cannot be undone,
    /// so nothing happens without --yes.
    Delete {
        #[arg(value_parser = parse_space)]
        name: SpaceName,
        /// Confirm: delete the space and everything in it.
        #[arg(long)]
        yes: bool,
    },
}

impl SpaceCmd {
    /// A destructive command that was not confirmed: the error that says
    /// nothing was done. Checked before the database is even opened.
    fn unconfirmed(&self) -> Option<anyhow::Error> {
        match self {
            Self::Delete { name, yes: false } => Some(anyhow::anyhow!(
                "nothing was deleted: deleting the space {name} removes all its notes and \
                 revisions and cannot be undone; run it again with --yes to do it"
            )),
            _ => None,
        }
    }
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

/// The line for NOTELET_TOKENS: `<space>/<actor>:<sha256>` for a database
/// store, `<actor>:<sha256>` (no space) for a remote one.
fn entry_line(actor: &str, space: Option<&SpaceName>, token: &str) -> String {
    let hex: String = auth::digest(token)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    match space {
        Some(space) => format!("{space}/{actor}:{hex}"),
        None => format!("{actor}:{hex}"),
    }
}

/// `notelet-mcp token <actor> [--space <name>]`: print the token for the
/// client and the line for the server's `NOTELET_TOKENS` (the token itself is
/// never stored).
fn print_token(actor: &str, space: Option<&SpaceName>) -> anyhow::Result<()> {
    anyhow::ensure!(
        auth::valid_actor(actor),
        "actor must match [A-Za-z0-9._-]{{1,64}}"
    );
    let token = new_token()?;
    println!("token (give to the client, keep secret): {token}");
    println!(
        "entry (add to NOTELET_TOKENS or NOTELET_TOKENS_FILE): {}",
        entry_line(actor, space, &token)
    );
    if space.is_none() {
        println!(
            "(this is the entry of a remote store; a database store needs the space in front, \
             `<space>/<actor>:<sha256>`: make the token with --space <name>)"
        );
    }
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
    if let Some(Cmd::Token { actor, space }) = &cli.cmd {
        return print_token(actor, space.as_ref());
    }
    if let Some(Cmd::Space { cmd }) = &cli.cmd {
        if let Some(refusal) = cmd.unconfirmed() {
            return Err(refusal);
        }
    }
    // `service` opens no store: it must answer in a shell that has no
    // configuration of one, and reads what it needs itself
    let cmd = match cli.cmd {
        Some(Cmd::Service { cmd }) => return service::command(cmd).await,
        cmd => cmd,
    };
    let (cfg, backend) = Config::from_env()?;

    match cmd.unwrap_or(Cmd::Serve) {
        Cmd::Stdio => {
            cfg.check_file_root()?;
            let writes = server::stdio_write_files(&cfg)?;
            let mut backend = backend;
            backend.read_local_cache_env()?;
            // the order of a start: the table's format was checked reading the
            // environment; what the plan needs is decided before anything connects
            let plan = backend.serve_plan(Mode::Stdio)?;
            let (bound, cache) = open_stdio(plan, &cfg.actor).await?;
            let root = cfg.file_root.map(files::FileRoot::new);
            let ran = server::run_stdio(bound, root, writes).await;
            close_cache(cache).await;
            ran
        }
        Cmd::Serve => {
            cfg.check_file_root()?;
            let plan = backend.serve_plan(Mode::Serve)?;
            let access = open_access(plan, &cfg.actor).await?;
            server::run_http(access, cfg).await
        }
        Cmd::Watch(args) => watch::command(args, cfg, backend).await,
        Cmd::Migrate => {
            let spaces = PgSpaces::connect(backend.database_url("migrate")?).await?;
            spaces.migrate().await?;
            tracing::info!("migrations applied");
            Ok(())
        }
        Cmd::Import {
            dir,
            space,
            prefix,
            dry_run,
        } => {
            let spaces = PgSpaces::connect(backend.database_url("import")?).await?;
            // A dry run only reads; it must not change the schema either.
            if !dry_run {
                spaces.migrate().await?;
            }
            let notes = open_space(&SpaceService::new(Arc::new(spaces)), &space).await?;
            let summary =
                transfer::import(&notes, &dir, prefix.as_deref(), dry_run, &cfg.actor).await?;
            println!("{summary}{}", if dry_run { " (dry run)" } else { "" });
            Ok(())
        }
        Cmd::Export { dir, space, prefix } => {
            let spaces = PgSpaces::connect(backend.database_url("export")?).await?;
            let notes = open_space(&SpaceService::new(Arc::new(spaces)), &space).await?;
            let summary = transfer::export(&notes, &dir, prefix.as_deref()).await?;
            println!("{summary}");
            Ok(())
        }
        Cmd::Space { cmd } => {
            let spaces = PgSpaces::connect(backend.database_url("space")?).await?;
            run_space(
                &cmd,
                &SpaceService::new(Arc::new(spaces)),
                &mut std::io::stdout(),
            )
            .await
        }
        Cmd::Token { .. } => unreachable!("handled before the database is opened"),
        Cmd::Service { .. } => anyhow::bail!("`service` is handled before a store is configured"),
    }
}

/// The notes of the space `name` of a database, for `import` and `export`.
/// A space that does not exist is an error that says how to make it; nothing
/// is created.
async fn open_space(spaces: &SpaceService, name: &SpaceName) -> anyhow::Result<NoteService> {
    match spaces.open(name).await {
        Ok(opened) => Ok(opened.notes),
        Err(CoreError::SpaceNotFound(_)) => anyhow::bail!(
            "the space {name} does not exist (create it with `notelet-mcp space create {name}`)"
        ),
        Err(e) => Err(explain(e)),
    }
}

/// A [`CoreError`] from an operator command, said so that the operator can act
/// on it. The one case that needs saying is a database that was never
/// migrated: the commands that only read or manage spaces (`space ...`,
/// `export`, `import --dry-run`) do not run the migrations themselves, so
/// they meet "relation "spaces" does not exist". The core error does not
/// carry the database's error code (`Storage` holds an opaque cause, and this
/// crate does not depend on sqlx to look at it), so the case is recognised by
/// the text Postgres gives for it, **here and nowhere else**; any other error
/// stays what it is, with its cause.
fn explain(e: CoreError) -> anyhow::Error {
    if matches!(e, CoreError::Storage(_))
        && e.chain()
            .to_string()
            .contains(r#"relation "spaces" does not exist"#)
    {
        return anyhow::anyhow!(
            "the database is not migrated (the table of spaces is missing): run \
             `notelet-mcp migrate`, or start `serve`, first"
        );
    }
    anyhow::Error::new(e)
}

/// Run one `space` command against `spaces`, writing its answer to `out`.
/// Every command reports what the operator has to do next, because the token
/// table is read at start-up and a running `serve` does not see the change.
async fn run_space(
    cmd: &SpaceCmd,
    spaces: &SpaceService,
    out: &mut impl std::io::Write,
) -> anyhow::Result<()> {
    if let Some(refusal) = cmd.unconfirmed() {
        return Err(refusal);
    }
    match cmd {
        SpaceCmd::List => {
            for space in spaces.list().await.map_err(explain)? {
                writeln!(out, "{}\t{}", space.id, space.name)?;
            }
        }
        SpaceCmd::Create { name } => {
            let space = spaces.create(name).await.map_err(explain)?;
            writeln!(out, "created space {} (id {})", space.name, space.id)?;
            writeln!(
                out,
                "next: `notelet-mcp token <actor> --space {name}`, add its entry to \
                 NOTELET_TOKENS, restart serve"
            )?;
        }
        SpaceCmd::Rename { old, new } => {
            let space = spaces.rename(old, new).await.map_err(explain)?;
            writeln!(
                out,
                "renamed space {old} to {} (id {})",
                space.name, space.id
            )?;
            writeln!(
                out,
                "next: write {} in the token entries (and in NOTELET_SPACE), restart serve; \
                 a running serve keeps the old name until then",
                space.name
            )?;
        }
        SpaceCmd::Delete { name, yes: _ } => {
            spaces.delete(name).await.map_err(explain)?;
            writeln!(out, "deleted space {name} with all its notes and revisions")?;
            writeln!(
                out,
                "next: remove its token entries, restart serve; until then a write to it \
                 answers SpaceNotFound"
            )?;
        }
    }
    Ok(())
}

/// Connect to the database and apply the migrations, in that order, before
/// any space name is looked up (the space `default` is made by the
/// migration). A failure here stops the start.
async fn open_database(url: &DatabaseUrl) -> anyhow::Result<SpaceService> {
    let pg = PgSpaces::connect(url.as_str()).await?;
    pg.migrate().await?;
    Ok(SpaceService::new(Arc::new(pg)))
}

/// The one space of a start without per-token spaces. A name that does not
/// exist stops the start and creates nothing.
async fn bind_fixed(
    spaces: &SpaceService,
    space: &SpaceName,
    actor: &str,
) -> anyhow::Result<Bound> {
    Bound::open(spaces, space, Actor::new(actor))
        .await
        .map_err(|e| match e {
            CoreError::SpaceNotFound(_) => anyhow::anyhow!(
                "NOTELET_SPACE names the space {space}, which does not exist \
                 (create it with `notelet-mcp space create {space}`, or fix the name)"
            ),
            other => anyhow::Error::new(other).context("opening NOTELET_SPACE"),
        })
}

/// What `serve` runs on: the store connected, migrated and its spaces
/// resolved (in that order), as an [`Access`] that both the `/mcp` and the
/// `/ui` door are built from. A remote is connected here, so an unreachable
/// one stops the start.
async fn open_access(plan: ServePlan, actor: &str) -> anyhow::Result<Access> {
    Ok(match plan {
        ServePlan::DatabaseFixed { url, space } => {
            let spaces = open_database(&url).await?;
            Access::Open(bind_fixed(&spaces, &space, actor).await?)
        }
        ServePlan::DatabaseTokens { url, tokens, login } => {
            let spaces = open_database(&url).await?;
            Access::Tokens {
                resolver: Arc::new(Resolver::open(tokens, &spaces).await?),
                login,
            }
        }
        ServePlan::Remote {
            remote,
            tokens,
            login,
        } => {
            tracing::info!("using a remote notelet as the store");
            let repo =
                Arc::new(RemoteNoteRepo::connect(&remote.url, remote.token.as_deref()).await?);
            // the remote is asked for its space on every call that shows it:
            // it can be restarted with the token in another space
            let space = CurrentSpace::Remote(repo.clone());
            let notes = NoteService::new(repo);
            if tokens.is_empty() {
                Access::Open(Bound::new(space, Actor::new(actor), notes))
            } else {
                Access::Tokens {
                    resolver: Arc::new(Resolver::over_remote(tokens, &space, &notes)),
                    login,
                }
            }
        }
    })
}

/// What `stdio` runs on: the one [`Bound`] of the process, and the local
/// cache when it is on (so that its end can be run, see [`close_cache`]).
async fn open_stdio(plan: ServePlan, actor: &str) -> anyhow::Result<(Bound, Option<LocalCache>)> {
    match plan {
        ServePlan::DatabaseFixed { url, space } => {
            let spaces = open_database(&url).await?;
            Ok((bind_fixed(&spaces, &space, actor).await?, None))
        }
        ServePlan::Remote { remote, .. } => open_stdio_remote(&remote, actor).await,
        ServePlan::DatabaseTokens { .. } => {
            anyhow::bail!("stdio has no credential, so no per-token spaces (a bug in the plan)")
        }
    }
}

/// The remote store of `stdio`: connected at once, except that a remote with
/// `NOTELET_LOCAL_CACHE=true` is wrapped in the [`local_cache`] instead and
/// nothing is awaited: the cache connects in the background (or in the first
/// call that needs the remote), and starts answering at once if it has a
/// snapshot. The space of the call is then the cache's
/// ([`CurrentSpace::Cached`]): the one the snapshot recorded until the first
/// connection says otherwise. `serve` never uses the cache, and the switch is
/// unused with a database.
async fn open_stdio_remote(
    r: &RemoteConfig,
    actor: &str,
) -> anyhow::Result<(Bound, Option<LocalCache>)> {
    if !r.cache {
        tracing::info!("using a remote notelet as the store");
        let repo = Arc::new(RemoteNoteRepo::connect(&r.url, r.token.as_deref()).await?);
        let space = CurrentSpace::Remote(repo.clone());
        return Ok((
            Bound::new(space, Actor::new(actor), NoteService::new(repo)),
            None,
        ));
    }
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
            Ok(remote.into_connected())
        }
    });
    tracing::info!("using a remote notelet as the store, behind a local cache");
    let bound = Bound::new(
        CurrentSpace::Cached(cache.clone()),
        Actor::new(actor),
        NoteService::new(Arc::new(cache.clone())),
    );
    Ok((bound, Some(cache)))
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
    use super::*;
    use notelet_core::MemorySpaces;

    use crate::auth::{digest, Grant, GrantedBy, TokenTable};
    use crate::config::DatabaseUrl;

    fn name(s: &str) -> SpaceName {
        SpaceName::parse(s).unwrap()
    }

    /// `initialize` must not wait for the remote: with the local cache on,
    /// `stdio` opens its store without awaiting the connect. Here the
    /// remote accepts connections and never answers; the plain remote would
    /// wait for it for 30 s.
    #[tokio::test]
    async fn the_local_cache_starts_without_waiting_for_the_remote() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let held = tokio::spawn(async move {
            let mut conns = Vec::new();
            while let Ok(c) = listener.accept().await {
                conns.push(c);
            }
        });
        let remote = RemoteConfig {
            url,
            token: None,
            cache: true,
            cache_dir: None,
        };
        let (_bound, cache) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::open_stdio_remote(&remote, "mcp"),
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
    fn the_entry_line_has_the_space_for_a_database_and_none_for_a_remote() {
        let hex: String = digest("tok").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            entry_line("alice", Some(&name("alpha")), "tok"),
            format!("alpha/alice:{hex}")
        );
        assert_eq!(entry_line("alice", None, "tok"), format!("alice:{hex}"));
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

    // --- start-up: the space of a database start ----------------------------

    /// A memory store with these spaces made.
    async fn store(names: &[&str]) -> SpaceService {
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        for n in names {
            spaces.create(&name(n)).await.unwrap();
        }
        spaces
    }

    #[tokio::test]
    async fn a_fixed_start_in_an_unknown_space_does_not_start_and_creates_nothing() {
        let spaces = store(&["alpha"]).await;
        let err = bind_fixed(&spaces, &name("gamma"), "mcp")
            .await
            .err()
            .expect("an unknown space must stop the start")
            .to_string();
        assert!(
            err.contains("NOTELET_SPACE")
                && err.contains("gamma")
                && err.contains("does not exist"),
            "{err}"
        );
        assert_eq!(
            spaces.list().await.unwrap().len(),
            1,
            "a mistyped name makes no space"
        );
        let bound = bind_fixed(&spaces, &name("alpha"), "mcp").await.unwrap();
        assert_eq!(bound.space().get().await.unwrap().name, name("alpha"));
        assert_eq!(bound.actor().as_str(), "mcp");
    }

    #[tokio::test]
    async fn a_token_start_with_an_unknown_space_does_not_start() {
        let spaces = store(&["alpha"]).await;
        let mut tokens = TokenTable::default();
        tokens.insert(
            digest("t"),
            Grant {
                space: name("gamma"),
                actor: Actor::new("alice"),
                by: GrantedBy::Entry {
                    source: "NOTELET_TOKENS",
                    n: 2,
                },
            },
        );
        let err = Resolver::open(tokens, &spaces)
            .await
            .err()
            .expect("an unknown space must stop the start")
            .to_string();
        assert!(
            err.contains("entry 2 of NOTELET_TOKENS")
                && err.contains("gamma")
                && err.contains("does not exist"),
            "{err}"
        );

        // the single NOTELET_TOKEN has no entry: the space is NOTELET_SPACE's,
        // and the refusal says so (the grant is built that way by the plan)
        let plan = crate::config::testing::database_plan(None, Some("legacy"), Some("gamma"));
        let crate::config::ServePlan::DatabaseTokens { tokens, .. } = plan else {
            panic!("expected per-token spaces")
        };
        let err = Resolver::open(tokens, &spaces)
            .await
            .err()
            .expect("an unknown space must stop the start")
            .to_string();
        assert!(
            err.contains("NOTELET_SPACE names the space gamma")
                && err.contains("fix NOTELET_SPACE")
                && !err.contains("entry"),
            "{err}"
        );
        assert_eq!(spaces.list().await.unwrap().len(), 1, "nothing was created");
    }

    // --- the space commands --------------------------------------------------

    async fn run(cmd: SpaceCmd, spaces: &SpaceService) -> anyhow::Result<String> {
        let mut out = Vec::new();
        run_space(&cmd, spaces, &mut out).await?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn space_commands_list_create_rename_delete() {
        let spaces = store(&[]).await;
        assert_eq!(run(SpaceCmd::List, &spaces).await.unwrap(), "");

        let out = run(SpaceCmd::Create { name: name("beta") }, &spaces)
            .await
            .unwrap();
        assert!(out.contains("created space beta"), "{out}");
        assert!(
            out.contains("restart"),
            "the steps that follow are named: {out}"
        );
        run(
            SpaceCmd::Create {
                name: name("alpha"),
            },
            &spaces,
        )
        .await
        .unwrap();
        // by name, with the ids the store gave
        let listed = run(SpaceCmd::List, &spaces).await.unwrap();
        let rows: Vec<Vec<&str>> = listed.lines().map(|l| l.split('\t').collect()).collect();
        assert_eq!(
            rows.iter().map(|r| r[1]).collect::<Vec<_>>(),
            ["alpha", "beta"]
        );
        assert_eq!(rows.iter().map(|r| r[0]).collect::<Vec<_>>(), ["2", "1"]);

        // a name that is taken
        let err = run(
            SpaceCmd::Create {
                name: name("alpha"),
            },
            &spaces,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("space exists"), "{err}");

        // rename keeps the id
        let out = run(
            SpaceCmd::Rename {
                old: name("beta"),
                new: name("gamma"),
            },
            &spaces,
        )
        .await
        .unwrap();
        assert!(out.contains("renamed space beta to gamma (id 1)"), "{out}");
        assert!(run(
            SpaceCmd::Rename {
                old: name("beta"),
                new: name("delta")
            },
            &spaces
        )
        .await
        .is_err());

        // delete needs --yes, and without it nothing happens
        let err = run(
            SpaceCmd::Delete {
                name: name("gamma"),
                yes: false,
            },
            &spaces,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("nothing was deleted") && err.contains("--yes"),
            "{err}"
        );
        assert_eq!(spaces.list().await.unwrap().len(), 2);
        let out = run(
            SpaceCmd::Delete {
                name: name("gamma"),
                yes: true,
            },
            &spaces,
        )
        .await
        .unwrap();
        assert!(out.contains("deleted space gamma"), "{out}");
        assert_eq!(spaces.list().await.unwrap().len(), 1);
        // and what is not there is an error
        assert!(run(
            SpaceCmd::Delete {
                name: name("gamma"),
                yes: true
            },
            &spaces
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn deleting_a_space_removes_its_notes() {
        let spaces = store(&["alpha"]).await;
        let notes = open_space(&spaces, &name("alpha")).await.unwrap();
        notes.put("n/a.md", "x", None, "t").await.unwrap();
        run(
            SpaceCmd::Delete {
                name: name("alpha"),
                yes: true,
            },
            &spaces,
        )
        .await
        .unwrap();
        // the bound service of the deleted space refuses writes
        assert!(matches!(
            notes.put("n/b.md", "y", None, "t").await,
            Err(CoreError::SpaceNotFound(_))
        ));
        spaces.create(&name("alpha")).await.unwrap();
        let fresh = open_space(&spaces, &name("alpha")).await.unwrap();
        assert!(
            fresh.get("n/a.md").await.is_err(),
            "a new space of that name is empty"
        );
    }

    #[tokio::test]
    async fn import_and_export_open_a_space_that_exists() {
        let spaces = store(&["alpha"]).await;
        assert!(open_space(&spaces, &name("alpha")).await.is_ok());
        let err = open_space(&spaces, &name("beta"))
            .await
            .err()
            .expect("no such space")
            .to_string();
        assert!(
            err.contains("does not exist") && err.contains("space create beta"),
            "{err}"
        );
        assert_eq!(spaces.list().await.unwrap().len(), 1, "nothing was created");
    }

    #[test]
    fn the_space_commands_parse_their_names_with_the_core_parser() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        let parse = |args: &[&str]| Cli::try_parse_from(args);
        assert!(parse(&["notelet-mcp", "space", "create", "alpha"]).is_ok());
        assert!(parse(&["notelet-mcp", "space", "create", "Alpha"]).is_err());
        assert!(parse(&["notelet-mcp", "space", "rename", "a", "b"]).is_ok());
        assert!(parse(&["notelet-mcp", "space", "delete", "a"]).is_ok());
        assert!(parse(&["notelet-mcp", "space", "delete", "a", "--yes"]).is_ok());
        // import and export name their space, and need it
        assert!(parse(&["notelet-mcp", "import", "d", "--space", "a"]).is_ok());
        assert!(parse(&["notelet-mcp", "import", "d"]).is_err());
        assert!(parse(&["notelet-mcp", "export", "d"]).is_err());
        assert!(parse(&["notelet-mcp", "export", "d", "--space", "a"]).is_ok());
        assert!(parse(&["notelet-mcp", "export", "d", "--space", "A_"]).is_err());
        assert!(parse(&["notelet-mcp", "token", "alice", "--space", "alpha"]).is_ok());
    }

    /// The space commands against a real Postgres, as the operator runs
    /// them. Skipped without `NOTELET_TEST_DATABASE_URL` (`just test-pg-local`
    /// sets it); it makes and removes its own spaces only.
    #[tokio::test]
    async fn space_cli_pg() {
        let Ok(url) = std::env::var("NOTELET_TEST_DATABASE_URL") else {
            eprintln!("space_cli_pg skipped: NOTELET_TEST_DATABASE_URL is not set");
            return;
        };
        let pg = PgSpaces::connect(&url).await.unwrap();
        pg.migrate().await.unwrap();
        let spaces = SpaceService::new(Arc::new(pg));
        let id = std::process::id();
        let (a, b) = (format!("cli-{id}-a"), format!("cli-{id}-b"));

        run(SpaceCmd::Create { name: name(&a) }, &spaces)
            .await
            .unwrap();
        let listed = run(SpaceCmd::List, &spaces).await.unwrap();
        assert!(
            listed.lines().any(|l| l.ends_with(&format!("\t{a}"))),
            "{listed}"
        );
        run(
            SpaceCmd::Rename {
                old: name(&a),
                new: name(&b),
            },
            &spaces,
        )
        .await
        .unwrap();
        let notes = open_space(&spaces, &name(&b)).await.unwrap();
        notes.put("n/a.md", "x", None, "t").await.unwrap();
        assert!(run(
            SpaceCmd::Delete {
                name: name(&b),
                yes: false
            },
            &spaces
        )
        .await
        .is_err());
        assert!(
            open_space(&spaces, &name(&b)).await.is_ok(),
            "not deleted without --yes"
        );
        run(
            SpaceCmd::Delete {
                name: name(&b),
                yes: true,
            },
            &spaces,
        )
        .await
        .unwrap();
        assert!(open_space(&spaces, &name(&b)).await.is_err());
        // a write into the space deleted under a bound service is SpaceNotFound
        assert!(matches!(
            notes.put("n/b.md", "y", None, "t").await,
            Err(CoreError::SpaceNotFound(_))
        ));
        // the default space the migration made is there
        let listed = run(SpaceCmd::List, &spaces).await.unwrap();
        assert!(listed.lines().any(|l| l.ends_with("\tdefault")), "{listed}");
    }

    /// A database that was never migrated is named as such, not shown as a
    /// raw storage error; other errors keep their cause. The error given to
    /// `explain` here is made by hand: its text is the one sqlx produces for
    /// the database's "relation does not exist" error, but the test does not
    /// get it from a real database, so a change in that text is not caught.
    #[test]
    fn an_unmigrated_database_is_explained_in_one_place() {
        let unmigrated = CoreError::Storage(Box::new(std::io::Error::other(
            r#"error returned from database: relation "spaces" does not exist"#,
        )));
        let text = explain(unmigrated).to_string();
        assert!(
            text.contains("not migrated") && text.contains("notelet-mcp migrate"),
            "{text}"
        );
        let other = CoreError::Storage(Box::new(std::io::Error::other("connection reset")));
        assert!(explain(other)
            .chain()
            .any(|c| c.to_string().contains("connection reset")));
        // a missing space is not a missing table
        let missing = CoreError::SpaceNotFound("alpha".into());
        assert_eq!(explain(missing).to_string(), "space not found: alpha");
    }

    /// The real start-up path of a database, up to the space: connect, migrate,
    /// then resolve `default`, which only the migration makes. Skipped without
    /// `NOTELET_TEST_DATABASE_URL`. (It does not start from an empty schema:
    /// this crate cannot make one without a database driver of its own, so it
    /// proves the path works. The order itself is held by `open_database`
    /// being the only way `serve` and `stdio` get a `SpaceService` of Postgres;
    /// `migrate`, `import`, `export` and `space` build one directly: `migrate`
    /// resolves no name, `import` migrates before it does (except `--dry-run`),
    /// and `export` and `space` look names up without migrating, by design, and
    /// say so if the database is not migrated, see `explain`.)
    #[tokio::test]
    async fn startup_pg() {
        let Ok(url) = std::env::var("NOTELET_TEST_DATABASE_URL") else {
            eprintln!("startup_pg skipped: NOTELET_TEST_DATABASE_URL is not set");
            return;
        };
        let spaces = open_database(&DatabaseUrl::for_test(&url)).await.unwrap();
        let fixed = bind_fixed(&spaces, &name("default"), "mcp").await.unwrap();
        assert_eq!(fixed.space().get().await.unwrap().name, name("default"));
        let mut tokens = TokenTable::default();
        tokens.insert(
            digest("startup-pg-token"),
            Grant::for_test(name("default"), Actor::new("t")),
        );
        let resolver = Resolver::open(tokens, &spaces).await.unwrap();
        let bound = resolver.resolve("startup-pg-token").unwrap();
        assert_eq!(bound.space().get().await.unwrap().name, name("default"));
    }

    #[test]
    fn delete_without_yes_is_refused_before_the_database_is_opened() {
        let cmd = SpaceCmd::Delete {
            name: name("alpha"),
            yes: false,
        };
        assert!(cmd.unconfirmed().is_some());
        let cmd = SpaceCmd::Delete {
            name: name("alpha"),
            yes: true,
        };
        assert!(cmd.unconfirmed().is_none());
        assert!(SpaceCmd::List.unconfirmed().is_none());
    }
}
