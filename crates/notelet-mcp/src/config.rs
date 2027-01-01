//! Environment configuration. Every value has one source; nothing is read
//! from a file except the tokens and the browser view's signing secret, and
//! only when the operator points at one.
//!
//! | variable | meaning | default |
//! |---|---|---|
//! | `NOTELET_DATABASE_URL` (or `DATABASE_URL`) | Postgres connection string | required, unless `NOTELET_REMOTE_URL` is set |
//! | `NOTELET_REMOTE_URL` | MCP endpoint of another notelet (`http(s)://host/mcp`): `serve` and `stdio` use it as their store instead of Postgres (see [`crate::remote`]), and `watch`, which needs it, sends to it (see [`crate::watch`]). `service install` needs it and writes it to the unit | none |
//! | `NOTELET_REMOTE_TOKEN` | bearer token presented to the remote; it selects the actor the remote records **and the space** the remote reaches for this process. `service install` never writes it: it refuses a token given only here, and the unit unsets it | none |
//! | `NOTELET_REMOTE_TOKEN_FILE` | read that token from this file instead (wins over `NOTELET_REMOTE_TOKEN`; trailing newline stripped). `service install` writes the path to the unit when set (it must be absolute), else the unit unsets it | none |
//! | `NOTELET_LOCAL_CACHE` | `true` switches on the local cache of `stdio` with a remote store (see [`crate::local_cache`]): reads come from a local copy kept current by polling, and the copy is kept on disk under `$XDG_CACHE_HOME/notelet/<key>/` (else `$HOME/.cache`, on macOS `$HOME/Library/Caches`), `<key>` made from the remote URL **and the digest of the remote token** ([`cache_dir`]). Read only by `stdio` with `NOTELET_REMOTE_URL`, as a boolean: unset or empty is `false`, anything but `true` or `false` stops that start. No other command reads it | `false` |
//! | `NOTELET_TOKENS` | credentials, one per client, separated by whitespace. With a **database** store an entry is `<space>/<actor>:<sha256 hex of the token>`: the space the token reaches (`[a-z0-9][a-z0-9-]{0,31}`, it must exist) and the actor written to `updated_by`. With a **remote** store an entry is `<actor>:<sha256 hex>`: the remote decides the space, so a space in an entry stops the start | none |
//! | `NOTELET_TOKENS_FILE` | read the entries from this file instead (wins over `NOTELET_TOKENS`); same format | none |
//! | `NOTELET_TOKEN` | one bearer token, written as `NOTELET_ACTOR`; joins the table above. With a database store it reaches the space `NOTELET_SPACE` names, so it needs that variable | none |
//! | `NOTELET_TOKEN_FILE` | read that token from this file instead (trailing newline stripped) | none |
//! | `NOTELET_SPACE` | database store only: the space every call reaches when the process has no per-token spaces, i.e. `stdio`, a loopback `serve` without tokens, and the single `NOTELET_TOKEN`. **Required there**: there is no default space, so an unset variable stops the start. `stdio` always needs it, whatever `NOTELET_TOKENS` holds (it has no credential, so the entries are not used). A `serve` that has entries in `NOTELET_TOKENS` and no single `NOTELET_TOKEN` refuses it (each entry names its space, so nothing would use it). With a remote store setting it stops the start: the remote decides the space | none |
//! | `NOTELET_UI_SECRET` | the key that signs the browser view's login codes and session cookies (see "The browser view's secret" below): at least 64 hex digits (32 bytes). Setting it switches on the QR-code login of `/ui`; unset, the view takes HTTP Basic only. Needs a token to be configured (without any, the start is refused: there is no credential for a cookie to stand for) | none |
//! | `NOTELET_UI_SECRET_FILE` | read the secret from this file instead (wins over `NOTELET_UI_SECRET`; trailing newline stripped) | none |
//! | `NOTELET_UI_SESSION_DAYS` | days a session cookie lasts from a login or an extension; a whole number, at least 1. Read only when a secret is set | `7` |
//! | `NOTELET_UI_SESSION_MAX_DAYS` | days after the first login at which a session ends whatever its use (the absolute limit); a whole number, at least `NOTELET_UI_SESSION_DAYS`. Read only when a secret is set | `30` |
//! | `NOTELET_BIND` | `host:port` for `serve` | `127.0.0.1:8490` |
//! | `NOTELET_ACTOR` | (same name rule as actors, checked at startup) `updated_by` for `NOTELET_TOKEN`, and for writes with no credential (`stdio`, `import`, a loopback `serve` without tokens) | `mcp` |
//! | `NOTELET_FILE_ROOT` | an existing directory (checked by `serve`, `stdio` and `watch` only) that `to_file` / `from_file` / `note_restore` names are relative to; setting it switches on local mode for `stdio`, and for a loopback `serve` that has a token (see [`crate::files`] and [`crate::server`]). `watch` needs it: it sends the files under it (see [`crate::watch`]). It should be outside any repository checkout, since note bodies are private. Give an absolute path: the value is used as-is (`~` and `$HOME` are not expanded; a relative path is taken against the working directory of the process). Files under it do not record their space: **one root per client registration**. `service install` needs it, absolute, and writes it to the unit | none: no file access |
//! | `NOTELET_WRITE_FILES` | note path patterns, separated by whitespace, in the form `watch --include` takes: in local mode a `note_put` or `note_append` on a matching path also writes the file of that name under the file root (see [`crate::write_files`]). Read only by `serve` and `stdio`; a pattern that is not one stops the start. `stdio` without `NOTELET_FILE_ROOT` stops the start; a `serve` that is not in local mode logs that it has no effect; a `serve` in local mode whose tokens reach more than one space stops the start (one root and one process for each space) | none: no file is written |
//! | `XDG_STATE_HOME` | where `watch` keeps its record (see [`crate::watch::state`]). `service install` writes it to the unit when set, else the unit unsets it | `$HOME/.local/state` |
//! | `RUST_LOG` | log filter, read in `main` (`rmcp` is held at `info`, `sqlx` at `warn`, unless named). `service install` writes it to the unit when set, else the unit unsets it | `info` |
//!
//! The unit of `service install` always unsets `DATABASE_URL`,
//! `NOTELET_DATABASE_URL` and `NOTELET_SPACE` as well (see [`crate::service`]).
//!
//! # The store decides what a token may carry
//!
//! The store is one of two [`Backend`]s, and the type of each carries what the
//! space can be:
//!
//! - **`Backend::Database`**: a database has spaces, so every way in must name
//!   one, and there is no default. A token entry is `<space>/<actor>:<sha256>`;
//!   an entry with no space stops the start. `NOTELET_SPACE` names the space of
//!   a start without per-token spaces. [`Backend::serve_plan`] turns what was
//!   set into a [`ServePlan`], or refuses: no tokens and no `NOTELET_SPACE`,
//!   `NOTELET_TOKEN` without `NOTELET_SPACE`, or entries together with a
//!   `NOTELET_SPACE` that nothing would use. Names are parsed here, once, by
//!   [`notelet_core::SpaceName::parse`]; whether a space *exists* is decided
//!   later, after the database is connected and migrated, by opening it
//!   ([`crate::auth::Resolver::open`], [`crate::auth::Bound::open`]), because
//!   the space `default` is made by the migration. So the start-up order is:
//!   check the format of the table and `NOTELET_SPACE`, connect, migrate,
//!   resolve the names. A name that does not exist stops the start and creates
//!   nothing.
//! - **`Backend::Remote`**: another notelet behind this process. It decides
//!   the space by the token this process presents to it, so a local entry
//!   cannot choose one: an entry is `<actor>:<sha256>`, and an entry with a
//!   space, or a `NOTELET_SPACE`, stops the start (the process could not keep
//!   such a promise). Which space it is, is learned when the process
//!   connects ([`crate::remote`]).
//!
//! `migrate`, `import`, `export` and `space` need the database and fail with
//! an error naming the variable to unset when the store is remote; `import`
//! and `export` take the space as `--space`, not from the environment.
//!
//! # Tokens
//!
//! The token table is the union of `NOTELET_TOKENS[_FILE]` and the single
//! `NOTELET_TOKEN[_FILE]`. Lines starting with `#` are comments in the
//! list, whether it comes from the file or from the variable, and a leading
//! UTF-8 BOM is ignored. Startup fails on a malformed entry (the actor
//! must match `[A-Za-z0-9._-]{1,64}`, the digest is exactly 64 hex digits)
//! and on a digest listed twice, since one token cannot be two identities;
//! the same actor on several entries is fine and is how a token is rotated
//! (see [`crate::auth`]). An error names the entry's position and the rule
//! it broke, never its text. `notelet-mcp token <actor>` makes a token and
//! the actor half of its entry line; prefix it with `<space>/` for a database.
//!
//! With `NOTELET_REMOTE_URL` set there is no database: startup fails if a
//! database URL is set as well (two stores is a mistake, not a preference),
//! and only `serve`, `stdio` and `watch` run. A global `DATABASE_URL` counts as a
//! database URL, so it makes a remote start refuse; `NOTELET_DATABASE_URL=`
//! set to empty takes precedence over it and masks it (empty is unset). The
//! remote token variables are read only when `NOTELET_REMOTE_URL` is set.
//! `NOTELET_REMOTE_TOKEN[_FILE]` is separate from `NOTELET_TOKEN[_FILE]`: the
//! first is the credential this process presents upstream, the second is one
//! it accepts from its clients.
//!
//! A non-loopback bind with an empty table is refused at startup: a hosted
//! instance must never be reachable without `Authorization: Bearer`.
//!
//! # The browser view's secret
//!
//! `NOTELET_UI_SECRET[_FILE]` is the key of the QR-code login of `/ui` (see
//! [`crate::ui`] and [`crate::ui_login`]). It is not a token and not derived
//! from one: the token table holds digests that may be read, and a key made
//! from a digest could be forged by whoever read it. Make one with
//!
//! ```text
//! openssl rand -hex 32
//! ```
//!
//! and keep it in a file named by `NOTELET_UI_SECRET_FILE`, like the tokens
//! file, so that it is not in the process environment of a shared host.
//!
//! **Changing the secret signs everyone out**: every session cookie and every
//! login code made with the old one stops working at once. To end the access
//! of one token instead, remove its line and restart. Without a secret the
//! view has HTTP Basic only.
//!
//! The values are checked when the environment is read, and a bad one stops
//! the start: a secret that is not hex or is shorter than 32 bytes, a session
//! lifetime of 0 days or one that is not a whole number, a maximum shorter
//! than the lifetime, and a secret with no token configured. An error names
//! the variable and the rule, never the value.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use notelet_core::SpaceName;
use sha2::{Digest, Sha256};

use crate::auth::{
    digest, valid_actor, Actor, Grant, GrantedBy, TokenDigest, TokenTable, TOKEN_PREFIX,
};
use crate::ui_login::{SessionPolicy, UiLogin, UiSecret};

/// `NOTELET_UI_SESSION_DAYS` when unset.
const DEFAULT_SESSION_DAYS: u32 = 7;

/// `NOTELET_UI_SESSION_MAX_DAYS` when unset.
const DEFAULT_SESSION_MAX_DAYS: u32 = 30;

/// A database connection string. It is secret, so it never shows in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct DatabaseUrl(String);

impl DatabaseUrl {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A URL from a test's environment (the one place a test makes one).
    #[cfg(test)]
    pub fn for_test(url: &str) -> Self {
        Self(url.to_string())
    }
}

impl std::fmt::Debug for DatabaseUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DatabaseUrl(<set>)")
    }
}

/// Where the notes live, and with it what the space of a call can be.
#[derive(Debug, Clone)]
pub enum Backend {
    /// Postgres. Every way in must name a space (see the module doc).
    Database(DatabaseConfig),
    /// Another notelet, reached over MCP. It decides the space; nothing here
    /// can name one.
    Remote {
        remote: RemoteConfig,
        /// The tokens this process accepts from its clients: `<actor>:<sha256>`.
        clients: TokenTable<Actor>,
        /// The browser view's QR-code login, when `NOTELET_UI_SECRET` is set.
        login: Option<UiLogin>,
    },
}

/// A Postgres store and the space decisions that go with it.
#[derive(Debug, Clone)]
pub struct DatabaseConfig {
    url: DatabaseUrl,
    /// `NOTELET_TOKENS[_FILE]`: each token reaches the space its entry names.
    entries: TokenTable<Grant>,
    /// `NOTELET_TOKEN[_FILE]` and the actor it writes as; it reaches `space`.
    single: Option<(TokenDigest, Actor)>,
    /// `NOTELET_SPACE`, parsed.
    space: Option<SpaceName>,
    /// The browser view's QR-code login, when `NOTELET_UI_SECRET` is set.
    login: Option<UiLogin>,
}

/// The remote notelet of [`Backend::Remote`].
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteConfig {
    pub url: String,
    /// Bearer token for the remote; `None` for a remote without tokens.
    pub token: Option<String>,
    /// `NOTELET_LOCAL_CACHE=true`: `stdio` wraps the remote in the
    /// [`crate::local_cache`]. Set only by [`Backend::read_local_cache_env`],
    /// which only `stdio` calls.
    pub cache: bool,
    /// Where the cache keeps its snapshot ([`cache_dir`]); `None` when the
    /// cache is off or no home directory could be found (the cache then
    /// lives in memory only).
    pub cache_dir: Option<PathBuf>,
}

impl RemoteConfig {
    /// [`Backend::read_local_cache_env`] with the environment passed in.
    fn set_local_cache(
        &mut self,
        switch: Option<&str>,
        xdg_cache_home: Option<&str>,
        home: Option<&str>,
        macos: bool,
    ) -> anyhow::Result<()> {
        self.cache = match switch.filter(|v| !v.is_empty()) {
            Some(v) => v
                .parse::<bool>()
                .with_context(|| "NOTELET_LOCAL_CACHE must be true or false")?,
            None => false,
        };
        self.cache_dir = if self.cache {
            cache_dir(
                &self.url,
                self.token.as_deref(),
                xdg_cache_home,
                home,
                macos,
            )
        } else {
            None
        };
        Ok(())
    }
}

impl std::fmt::Debug for RemoteConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteConfig")
            .field("url", &"<set>")
            .field("token", &self.token.as_ref().map(|_| "<set>"))
            .field("cache", &self.cache)
            .field("cache_dir", &self.cache_dir.as_ref().map(|_| "<set>"))
            .finish()
    }
}

/// Which command is starting the store. They differ in where the space of a
/// call comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `serve`: tokens (if any) decide the space of each call.
    Serve,
    /// `stdio`: one local client, no credential, one space.
    Stdio,
}

/// What `serve` / `stdio` runs, decided from the configuration alone, before
/// anything is connected. Each variant is a start that is allowed; every
/// other combination is an error of [`Backend::serve_plan`].
#[derive(Debug)]
pub enum ServePlan {
    /// A database, every call in one space: `stdio`, or a loopback `serve`
    /// without tokens.
    DatabaseFixed { url: DatabaseUrl, space: SpaceName },
    /// A database, each token in the space its entry names.
    DatabaseTokens {
        url: DatabaseUrl,
        tokens: TokenTable<Grant>,
        /// The browser view's QR-code login (`None` without a secret).
        login: Option<UiLogin>,
    },
    /// Another notelet: its space is learned on connect. `tokens` are this
    /// process's own clients (empty on a loopback `serve` without tokens, and
    /// not used by `stdio`).
    Remote {
        remote: RemoteConfig,
        tokens: TokenTable<Actor>,
        /// The browser view's QR-code login (`None` without a secret; never
        /// `Some` when `tokens` is empty).
        login: Option<UiLogin>,
    },
}

impl Backend {
    /// Switch the local cache on for a remote backend when
    /// `NOTELET_LOCAL_CACHE` says so, and resolve its directory. Only
    /// `stdio` calls this; every other command never reads the variable, so
    /// whatever it holds cannot stop them. Unset or empty is `false`; any
    /// other value must be `true` or `false` (the value is not echoed). With
    /// a database backend the variable is not read at all.
    pub fn read_local_cache_env(&mut self) -> anyhow::Result<()> {
        if let Self::Remote { remote, .. } = self {
            let switch = std::env::var("NOTELET_LOCAL_CACHE").ok();
            remote.set_local_cache(
                switch.as_deref(),
                std::env::var("XDG_CACHE_HOME").ok().as_deref(),
                std::env::var("HOME").ok().as_deref(),
                cfg!(target_os = "macos"),
            )?;
        }
        Ok(())
    }

    /// The connection string, for the commands that need the database
    /// (`migrate`, `import`, `export`, `space`). `command` names the caller
    /// in the error when the backend is remote.
    pub fn database_url(&self, command: &str) -> anyhow::Result<&str> {
        match self {
            Self::Database(db) => Ok(db.url.as_str()),
            Self::Remote { .. } => anyhow::bail!(
                "`{command}` needs the database, but NOTELET_REMOTE_URL is set \
                 (unset it and set NOTELET_DATABASE_URL; only `serve`, `stdio` and \
                 `watch` can use a remote)"
            ),
        }
    }

    /// Whether any token is configured (so `serve` must authenticate).
    pub fn has_tokens(&self) -> bool {
        match self {
            Self::Database(db) => !db.entries.is_empty() || db.single.is_some(),
            Self::Remote { clients, .. } => !clients.is_empty(),
        }
    }

    /// What `serve` or `stdio` runs, or why it must not start. Pure: no
    /// connection is made and no space is looked up.
    ///
    /// - A database without per-token spaces needs `NOTELET_SPACE`: `stdio`
    ///   always (it has no credential), `serve` when no token is configured.
    /// - A database `serve` with tokens takes each entry's space; the single
    ///   `NOTELET_TOKEN` takes `NOTELET_SPACE` and so needs it.
    /// - `NOTELET_SPACE` next to entries and no single token would be
    ///   ignored, which is a setting that looks like a default and is not one:
    ///   refused.
    /// - A remote needs nothing: its space is the remote's. (`NOTELET_SPACE`
    ///   and a space in an entry were refused when the environment was read.)
    pub fn serve_plan(self, mode: Mode) -> anyhow::Result<ServePlan> {
        match self {
            Self::Remote {
                remote,
                clients,
                login,
            } => Ok(ServePlan::Remote {
                remote,
                tokens: clients,
                login,
            }),
            Self::Database(db) => db.serve_plan(mode),
        }
    }
}

impl DatabaseConfig {
    fn serve_plan(self, mode: Mode) -> anyhow::Result<ServePlan> {
        let Self {
            url,
            mut entries,
            single,
            space,
            login,
        } = self;
        let tokenless = entries.is_empty() && single.is_none();
        if mode == Mode::Stdio || tokenless {
            let space = space.ok_or_else(|| {
                anyhow::anyhow!(
                    "NOTELET_SPACE is required with a database when the start has no \
                     per-token spaces (`stdio`, and `serve` without tokens): it names the \
                     space every call reaches, and there is no default space"
                )
            })?;
            return Ok(ServePlan::DatabaseFixed { url, space });
        }
        match (single, space) {
            (Some((digest, actor)), Some(space)) => {
                anyhow::ensure!(
                    entries.insert(
                        digest,
                        Grant {
                            space,
                            actor,
                            by: GrantedBy::SpaceSetting
                        }
                    ),
                    "NOTELET_TOKEN is also listed in NOTELET_TOKENS (one token, two entries)"
                );
            }
            (Some(_), None) => anyhow::bail!(
                "NOTELET_TOKEN needs NOTELET_SPACE: with a database each token reaches the \
                 space it is listed for, and the single token has no entry (or list it in \
                 NOTELET_TOKENS as <space>/<actor>:<sha256 hex>)"
            ),
            (None, Some(_)) => anyhow::bail!(
                "NOTELET_SPACE is set, but every entry of NOTELET_TOKENS names its own space \
                 and nothing would use it: unset it"
            ),
            (None, None) => {}
        }
        Ok(ServePlan::DatabaseTokens {
            url,
            tokens: entries,
            login,
        })
    }
}

/// The directory of the cache of `remote_url` as presented with `token`:
/// `<base>/notelet/<key>` with `<key>` the first 16 hex digits of the sha256
/// of the URL and the sha256 of the token (nothing for a remote without
/// one), so the host name never appears in a path and **the same URL with
/// another token is another directory**. A token reaches one space, so the
/// directory is the cache of one space; moving a client to another space by
/// giving it another token therefore starts from an empty cache, and a token
/// that is *kept* while the operator re-lists it for another space is caught
/// by the snapshot's space id (see [`crate::local_cache`]). `<base>` is
/// `xdg_cache_home` when it is an absolute path, else `<home>/Library/Caches`
/// on macOS or `<home>/.cache`; `None` when neither is available. It is a
/// pure function of its arguments: the caller reads the environment.
pub fn cache_dir(
    remote_url: &str,
    token: Option<&str>,
    xdg_cache_home: Option<&str>,
    home: Option<&str>,
    macos: bool,
) -> Option<PathBuf> {
    let absolute = |v: &&str| !v.is_empty() && std::path::Path::new(v).is_absolute();
    let base = match xdg_cache_home.filter(absolute) {
        Some(xdg) => PathBuf::from(xdg),
        None => {
            let home = PathBuf::from(home.filter(absolute)?);
            if macos {
                home.join("Library").join("Caches")
            } else {
                home.join(".cache")
            }
        }
    };
    let mut keyed = Sha256::new();
    keyed.update(Sha256::digest(remote_url.as_bytes()));
    if let Some(token) = token {
        keyed.update(digest(token));
    }
    let key: String = keyed
        .finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(base.join("notelet").join(key))
}

/// The raw values of the environment, before any decision. Reading them is
/// [`Config::from_env`]; deciding is [`resolve_backend`], which is pure.
#[derive(Default)]
struct Raw {
    database_url: Option<String>,
    remote_url: Option<String>,
    remote_token: Option<String>,
    /// `NOTELET_TOKENS[_FILE]`: the variable that named the text, and the text.
    entries: Option<(&'static str, String)>,
    single_token: Option<String>,
    space: Option<String>,
    /// `NOTELET_ACTOR`, already validated.
    actor: String,
    ui: UiRaw,
}

/// The raw values of the browser view's login (`NOTELET_UI_*`).
#[derive(Default)]
struct UiRaw {
    /// `NOTELET_UI_SECRET[_FILE]`, hex.
    secret: Option<String>,
    /// `NOTELET_UI_SESSION_DAYS`.
    session_days: Option<String>,
    /// `NOTELET_UI_SESSION_MAX_DAYS`.
    session_max_days: Option<String>,
}

/// Decide the browser view's login from its raw values. `None` without a
/// secret (the view takes Basic only, and the lifetimes are not looked at).
/// With one, every rule of [`UiSecret::from_hex`] and [`SessionPolicy::new`]
/// holds or the start stops, and so does a secret with no token to stand for
/// (`has_tokens`): without a credential there is nothing for a cookie to
/// vouch for. No error shows a value.
fn resolve_ui_login(raw: UiRaw, has_tokens: bool) -> anyhow::Result<Option<UiLogin>> {
    let Some(secret) = raw.secret.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    anyhow::ensure!(
        has_tokens,
        "NOTELET_UI_SECRET is set, but no token is configured: the browser login needs \
         a token to stand for (set NOTELET_TOKENS, NOTELET_TOKENS_FILE or NOTELET_TOKEN, \
         or unset NOTELET_UI_SECRET)"
    );
    let secret =
        UiSecret::from_hex(&secret).map_err(|e| anyhow::anyhow!("NOTELET_UI_SECRET {e}"))?;
    let days = ui_days(
        "NOTELET_UI_SESSION_DAYS",
        raw.session_days,
        DEFAULT_SESSION_DAYS,
    )?;
    let max_days = ui_days(
        "NOTELET_UI_SESSION_MAX_DAYS",
        raw.session_max_days,
        DEFAULT_SESSION_MAX_DAYS,
    )?;
    let policy = SessionPolicy::new(days, max_days).map_err(|e| {
        anyhow::anyhow!("NOTELET_UI_SESSION_DAYS and NOTELET_UI_SESSION_MAX_DAYS: {e}")
    })?;
    Ok(Some(UiLogin::new(secret, policy)))
}

/// A number of days from `var`: unset or empty is `default`, anything else
/// must be a whole number (the value is not echoed).
fn ui_days(var: &str, raw: Option<String>, default: u32) -> anyhow::Result<u32> {
    match raw.filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some(v) => v
            .parse::<u32>()
            .map_err(|_| anyhow::anyhow!("{var} must be a whole number of days")),
    }
}

/// Choose the backend from the raw values. Empty strings count as unset.
fn resolve_backend(raw: Raw) -> anyhow::Result<Backend> {
    let database_url = raw.database_url.filter(|v| !v.is_empty());
    let remote_url = raw.remote_url.filter(|v| !v.is_empty());
    let space = raw.space.filter(|v| !v.is_empty());
    let single = raw.single_token.filter(|t| !t.is_empty());
    match (database_url, remote_url) {
        (Some(_), Some(_)) => anyhow::bail!(
            "NOTELET_REMOTE_URL and NOTELET_DATABASE_URL (or DATABASE_URL) are both set: \
             choose one store"
        ),
        (Some(url), None) => {
            let space = space
                .map(|s| {
                    SpaceName::parse(&s).map_err(|_| {
                        anyhow::anyhow!("NOTELET_SPACE must match [a-z0-9][a-z0-9-]{{0,31}}")
                    })
                })
                .transpose()?;
            let mut entries = TokenTable::default();
            if let Some((source, text)) = &raw.entries {
                parse_database_entries(text, source, &mut entries)?;
            }
            let single = match single {
                Some(token) => {
                    let d = digest(&token);
                    anyhow::ensure!(
                        !entries.contains(&d),
                        "NOTELET_TOKEN is also listed in NOTELET_TOKENS (one token, two entries)"
                    );
                    Some((d, Actor::new(&raw.actor)))
                }
                None => None,
            };
            let login = resolve_ui_login(raw.ui, !entries.is_empty() || single.is_some())?;
            Ok(Backend::Database(DatabaseConfig {
                url: DatabaseUrl(url),
                entries,
                single,
                space,
                login,
            }))
        }
        (None, Some(url)) => {
            anyhow::ensure!(
                url.starts_with("http://") || url.starts_with("https://"),
                "NOTELET_REMOTE_URL must start with http:// or https://"
            );
            anyhow::ensure!(
                space.is_none(),
                "NOTELET_SPACE is set, but NOTELET_REMOTE_URL is too: the remote notelet \
                 decides the space by the token this process presents to it, so a local \
                 setting could not be kept (unset NOTELET_SPACE)"
            );
            let mut clients = TokenTable::default();
            if let Some((source, text)) = &raw.entries {
                parse_remote_entries(text, source, &mut clients)?;
            }
            if let Some(token) = single {
                anyhow::ensure!(
                    clients.insert(digest(&token), Actor::new(&raw.actor)),
                    "NOTELET_TOKEN is also listed in NOTELET_TOKENS (one token, two entries)"
                );
            }
            let login = resolve_ui_login(raw.ui, !clients.is_empty())?;
            Ok(Backend::Remote {
                remote: RemoteConfig {
                    url,
                    token: raw.remote_token.filter(|t| !t.is_empty()),
                    cache: false,
                    cache_dir: None,
                },
                clients,
                login,
            })
        }
        (None, None) => anyhow::bail!(
            "NOTELET_DATABASE_URL (or DATABASE_URL) is required \
             (or NOTELET_REMOTE_URL for `serve`, `stdio` and `watch`)"
        ),
    }
}

/// A token from `file_var` (trailing newline stripped; wins) or else `var`.
fn token_from_env(file_var: &str, var: &str) -> anyhow::Result<Option<String>> {
    Ok(match std::env::var(file_var) {
        Ok(path) if !path.is_empty() => {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {file_var} {path}"))?;
            Some(raw.trim_end_matches(['\n', '\r']).to_string())
        }
        _ => std::env::var(var).ok(),
    }
    .filter(|t| !t.is_empty()))
}

/// Resolved configuration that does not depend on the store.
#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    /// The actor for writes that carry no credential: `stdio`, `import`, a
    /// tokenless loopback `serve`; also the actor of `NOTELET_TOKEN`.
    pub actor: String,
    /// `NOTELET_FILE_ROOT`: the directory of local mode's file names, if set.
    pub file_root: Option<PathBuf>,
    /// `NOTELET_WRITE_FILES` as it is; `serve` and `stdio` check it
    /// ([`crate::write_files::startup`]).
    pub write_files: Option<OsString>,
}

impl Config {
    /// Fail unless `NOTELET_FILE_ROOT`, when set, names an existing
    /// directory (a typo must not quietly turn the feature off or point it
    /// somewhere else). Called for `serve`, `stdio` and `watch` only; the
    /// value is not echoed.
    pub fn check_file_root(&self) -> anyhow::Result<()> {
        if let Some(root) = &self.file_root {
            anyhow::ensure!(
                root.is_dir(),
                "NOTELET_FILE_ROOT must be an existing directory"
            );
        }
        Ok(())
    }

    /// Default bind address: loopback, so a bare `serve` is never exposed.
    pub const DEFAULT_BIND: &'static str = "127.0.0.1:8490";

    /// Read the environment. Fails on neither a database URL nor a remote
    /// URL, on both, a malformed bind address or `NOTELET_SPACE`, an
    /// unreadable token file, a malformed or duplicated token entry (for a
    /// database an entry without a space, for a remote an entry with one), a
    /// `NOTELET_SPACE` next to a remote, an exposed bind without any
    /// token, or a bad `NOTELET_UI_*` value (see "The browser view's
    /// secret" above). Whether a *start* has the space it needs is
    /// [`Backend::serve_plan`], and whether a space exists is decided later,
    /// against the connected database.
    pub fn from_env() -> anyhow::Result<(Self, Backend)> {
        let database_url = std::env::var("NOTELET_DATABASE_URL")
            .or_else(|_| std::env::var("DATABASE_URL"))
            .ok();
        let remote_url = std::env::var("NOTELET_REMOTE_URL")
            .ok()
            .filter(|u| !u.is_empty());
        // the remote token (and its file) is read only for a remote start, so
        // a stale file cannot fail a database-backed one
        let remote_token = if remote_url.is_some() {
            token_from_env("NOTELET_REMOTE_TOKEN_FILE", "NOTELET_REMOTE_TOKEN")?
        } else {
            None
        };
        let actor = fallback_actor(std::env::var("NOTELET_ACTOR").ok())?;
        let entries = match std::env::var("NOTELET_TOKENS_FILE") {
            Ok(path) if !path.is_empty() => Some((
                "NOTELET_TOKENS_FILE",
                std::fs::read_to_string(&path)
                    .with_context(|| format!("reading NOTELET_TOKENS_FILE {path}"))?,
            )),
            _ => std::env::var("NOTELET_TOKENS")
                .ok()
                .map(|v| ("NOTELET_TOKENS", v)),
        };
        let backend = resolve_backend(Raw {
            database_url,
            remote_url,
            remote_token,
            entries,
            single_token: token_from_env("NOTELET_TOKEN_FILE", "NOTELET_TOKEN")?,
            space: std::env::var("NOTELET_SPACE").ok(),
            actor: actor.clone(),
            ui: UiRaw {
                secret: token_from_env("NOTELET_UI_SECRET_FILE", "NOTELET_UI_SECRET")?,
                session_days: std::env::var("NOTELET_UI_SESSION_DAYS").ok(),
                session_max_days: std::env::var("NOTELET_UI_SESSION_MAX_DAYS").ok(),
            },
        })?;

        let file_root = resolve_file_root(std::env::var("NOTELET_FILE_ROOT").ok());

        let write_files = std::env::var_os(crate::write_files::SETTING);

        let bind_raw = std::env::var("NOTELET_BIND").unwrap_or_else(|_| Self::DEFAULT_BIND.into());
        let bind: SocketAddr = bind_raw
            .parse()
            .with_context(|| format!("NOTELET_BIND {bind_raw:?} is not host:port"))?;

        if !bind.ip().is_loopback() && !backend.has_tokens() {
            anyhow::bail!(
                "refusing to bind non-loopback address {bind} without a token \
                 (set NOTELET_TOKENS, NOTELET_TOKENS_FILE or NOTELET_TOKEN, \
                 or bind a loopback address)"
            );
        }

        Ok((
            Self {
                bind,
                actor,
                file_root,
                write_files,
            },
            backend,
        ))
    }
}

/// `NOTELET_FILE_ROOT`: unset or empty is no file access; any other value is
/// used as-is (`~` and `$HOME` are not expanded, so give an absolute path; a
/// relative one is taken against the working directory of the process). Whether the
/// directory exists is checked by [`Config::check_file_root`], which only
/// `serve`, `stdio` and `watch` call, so a stale value does not stop `migrate`,
/// `import`, `export` or `space`.
fn resolve_file_root(raw: Option<String>) -> Option<PathBuf> {
    raw.filter(|r| !r.is_empty()).map(PathBuf::from)
}

/// `NOTELET_ACTOR`: unset or empty is `mcp`; anything else must be a valid
/// actor name, since it is written to `updated_by` like a token's actor.
fn fallback_actor(raw: Option<String>) -> anyhow::Result<String> {
    let actor = raw
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "mcp".into());
    anyhow::ensure!(
        valid_actor(&actor),
        "NOTELET_ACTOR must match [A-Za-z0-9._-]{{1,64}}"
    );
    Ok(actor)
}

/// The entries of a token list: whitespace-separated, a line whose first
/// non-blank character is `#` is a comment, a leading BOM is ignored.
fn entry_texts(text: &str) -> impl Iterator<Item = &str> {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .flat_map(str::split_whitespace)
}

/// One entry split into `head` (`<space>/<actor>` or `<actor>`) and its
/// digest. `source` and `n` (from 1) name the entry in errors, which give the
/// rule it broke and never its text. `shape` is the expected form.
fn split_entry<'a>(
    entry: &'a str,
    source: &str,
    n: usize,
    shape: &str,
) -> anyhow::Result<(&'a str, TokenDigest)> {
    let (head, hex) = entry
        .split_once(':')
        .with_context(|| format!("{source} entry {n}: expected {shape}"))?;
    if hex.starts_with(TOKEN_PREFIX) {
        anyhow::bail!(
            "{source} entry {n}: this is a token, put its sha256 here (see `notelet-mcp token`)"
        );
    }
    let digest = parse_digest(hex)
        .with_context(|| format!("{source} entry {n}: digest must be 64 hex digits"))?;
    Ok((head, digest))
}

fn checked_actor(actor: &str, source: &str, n: usize) -> anyhow::Result<Actor> {
    if !valid_actor(actor) {
        anyhow::bail!("{source} entry {n}: actor must match [A-Za-z0-9._-]{{1,64}}");
    }
    Ok(Actor::new(actor))
}

/// Parse whitespace-separated `<space>/<actor>:<sha256 hex>` entries of a
/// **database** store into `table`. An entry with no space is an error: a
/// database has spaces, and a token that names none would reach whichever one
/// the process fell back to.
fn parse_database_entries(
    text: &str,
    source: &'static str,
    table: &mut TokenTable<Grant>,
) -> anyhow::Result<()> {
    const SHAPE: &str = "<space>/<actor>:<sha256 hex>";
    for (i, entry) in entry_texts(text).enumerate() {
        let n = i + 1;
        let (head, digest) = split_entry(entry, source, n, SHAPE)?;
        let Some((space, actor)) = head.split_once('/') else {
            anyhow::bail!(
                "{source} entry {n}: expected {SHAPE}: a database store needs the space \
                 each token reaches (0.8 entries, `<actor>:<sha256>`, carry none)"
            );
        };
        let space = SpaceName::parse(space).map_err(|_| {
            anyhow::anyhow!("{source} entry {n}: space must match [a-z0-9][a-z0-9-]{{0,31}}")
        })?;
        let actor = checked_actor(actor, source, n)?;
        let by = GrantedBy::Entry { source, n };
        if !table.insert(digest, Grant { space, actor, by }) {
            anyhow::bail!("{source} entry {n}: digest already listed");
        }
    }
    Ok(())
}

/// Parse whitespace-separated `<actor>:<sha256 hex>` entries of a **remote**
/// store into `table`. A space in an entry is an error: the remote decides
/// the space, and this process cannot keep a promise it did not make.
fn parse_remote_entries(
    text: &str,
    source: &str,
    table: &mut TokenTable<Actor>,
) -> anyhow::Result<()> {
    const SHAPE: &str = "<actor>:<sha256 hex>";
    for (i, entry) in entry_texts(text).enumerate() {
        let n = i + 1;
        let (head, digest) = split_entry(entry, source, n, SHAPE)?;
        if head.contains('/') {
            anyhow::bail!(
                "{source} entry {n}: expected {SHAPE}: with a remote store the remote \
                 decides the space, so an entry cannot name one"
            );
        }
        let actor = checked_actor(head, source, n)?;
        if !table.insert(digest, actor) {
            anyhow::bail!("{source} entry {n}: digest already listed");
        }
    }
    Ok(())
}

/// Exactly 64 hex digits, either case, to 32 bytes.
fn parse_digest(hex: &str) -> Option<[u8; 32]> {
    let b = hex.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let nibble = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = [0u8; 32];
    for (o, pair) in out.iter_mut().zip(b.chunks(2)) {
        *o = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(out)
}

/// Plans for the tests of other modules, built through the same functions the
/// binary uses.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// The plan of a database `serve` with these token entries (the text of
    /// `NOTELET_TOKENS`), single `NOTELET_TOKEN` and `NOTELET_SPACE`.
    pub fn database_plan(
        entries: Option<&str>,
        single: Option<&str>,
        space: Option<&str>,
    ) -> ServePlan {
        resolve_backend(Raw {
            database_url: Some("pg://throwaway".into()),
            entries: entries.map(|t| ("NOTELET_TOKENS", t.to_string())),
            single_token: single.map(str::to_string),
            space: space.map(str::to_string),
            actor: "mcp".into(),
            ..Raw::default()
        })
        .and_then(|b| b.serve_plan(Mode::Serve))
        .expect("a start that is allowed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_of(token: &str) -> String {
        digest(token).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn name(s: &str) -> SpaceName {
        SpaceName::parse(s).unwrap()
    }

    fn some(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    fn db_table(text: &str) -> anyhow::Result<TokenTable<Grant>> {
        let mut t = TokenTable::default();
        parse_database_entries(text, "T", &mut t)?;
        Ok(t)
    }

    fn remote_table(text: &str) -> anyhow::Result<TokenTable<Actor>> {
        let mut t = TokenTable::default();
        parse_remote_entries(text, "T", &mut t)?;
        Ok(t)
    }

    /// Raw values of a database start with these token entries.
    fn db_raw(entries: Option<&str>, single: Option<&str>, space: Option<&str>) -> Raw {
        Raw {
            database_url: some("pg://x"),
            entries: entries.map(|t| ("NOTELET_TOKENS", t.to_string())),
            single_token: single.map(str::to_string),
            space: space.map(str::to_string),
            actor: "mcp".into(),
            ..Raw::default()
        }
    }

    /// Raw values of a remote start.
    fn remote_raw(entries: Option<&str>, space: Option<&str>) -> Raw {
        Raw {
            remote_url: some("http://h/mcp"),
            entries: entries.map(|t| ("NOTELET_TOKENS", t.to_string())),
            space: space.map(str::to_string),
            actor: "mcp".into(),
            ..Raw::default()
        }
    }

    #[test]
    fn database_entries_carry_a_space_and_skip_comments() {
        let text = format!(
            "# clients\nalpha/alice:{}  beta/bob:{}\n\n   # indented comment\nalpha/carol:{}\n",
            hex_of("a"),
            hex_of("b").to_uppercase(),
            hex_of("c")
        );
        let t = db_table(&text).unwrap();
        assert_eq!(t.len(), 3);
        let g = t.lookup("a").unwrap();
        assert_eq!((g.space.as_str(), g.actor.as_str()), ("alpha", "alice"));
        let g = t.lookup("b").unwrap();
        assert_eq!((g.space.as_str(), g.actor.as_str()), ("beta", "bob"));
        let g = t.lookup("c").unwrap();
        assert_eq!((g.space.as_str(), g.actor.as_str()), ("alpha", "carol"));
        // each grant knows which entry it came from (counting from 1)
        assert_eq!(
            t.lookup("a").unwrap().by,
            GrantedBy::Entry { source: "T", n: 1 }
        );
        assert_eq!(g.by, GrantedBy::Entry { source: "T", n: 3 });
        assert!(t.lookup("d").is_none());
        assert!(db_table("").unwrap().is_empty());
        assert!(db_table("# only a comment\n").unwrap().is_empty());
    }

    #[test]
    fn one_actor_on_several_entries_is_rotation() {
        let t = db_table(&format!(
            "alpha/alice:{} alpha/alice:{}",
            hex_of("old"),
            hex_of("new")
        ))
        .unwrap();
        assert_eq!(t.lookup("old").unwrap().actor.as_str(), "alice");
        assert_eq!(t.lookup("new").unwrap().actor.as_str(), "alice");
    }

    #[test]
    fn malformed_database_entries_name_their_position() {
        let good = hex_of("a");
        for (text, pos) in [
            ("nocolon".to_string(), 1),
            (format!("alpha/alice:{good} alpha/bad actor:{good}"), 2),
            (format!("alpha/alice:{good} alpha/b@d:{good}"), 2),
            (format!("alpha/:{good}"), 1),
            (format!(":{good}"), 1),
            ("alpha/alice:abcd".to_string(), 1),
            (format!("alpha/alice:{}zz", &good[..62]), 1),
            (format!("alpha/{}:{good}", "a".repeat(65)), 1),
            // a space that is not a space name
            (format!("Alpha/alice:{good}"), 1),
            (format!("-alpha/alice:{good}"), 1),
            (format!("/alice:{good}"), 1),
            (format!("{}/alice:{good}", "a".repeat(33)), 1),
            // a second slash is not part of an actor
            (format!("alpha/a/b:{good}"), 1),
        ] {
            let err = db_table(&text).unwrap_err().to_string();
            assert!(err.contains(&format!("entry {pos}")), "{text}: {err}");
            assert!(!err.contains(&good), "digest echoed: {err}");
        }
    }

    #[test]
    fn a_database_entry_without_a_space_stops_the_start() {
        let good = hex_of("a");
        // the 0.8 shape, in the table and as the whole configuration
        let err = db_table(&format!("alice:{good}")).unwrap_err().to_string();
        assert!(
            err.contains("entry 1") && err.contains("needs the space"),
            "{err}"
        );
        let err = resolve_backend(db_raw(Some(&format!("alice:{good}")), None, Some("alpha")))
            .unwrap_err()
            .to_string();
        assert!(err.contains("needs the space"), "{err}");
        assert!(!err.contains(&good));
    }

    #[test]
    fn a_remote_entry_with_a_space_stops_the_start() {
        let good = hex_of("a");
        let err = remote_table(&format!("alpha/alice:{good}"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("entry 1") && err.contains("remote decides the space"),
            "{err}"
        );
        let err = resolve_backend(remote_raw(Some(&format!("alpha/alice:{good}")), None))
            .unwrap_err()
            .to_string();
        assert!(err.contains("remote decides the space"), "{err}");
        // and the plain shape is the one that works
        let t = remote_table(&format!("alice:{good} bob:{}", hex_of("b"))).unwrap();
        assert_eq!(t.lookup("a").unwrap().as_str(), "alice");
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn a_remote_with_a_space_setting_stops_the_start() {
        let err = resolve_backend(remote_raw(None, Some("alpha")))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("NOTELET_SPACE") && err.contains("remote"),
            "{err}"
        );
        // empty is unset, as everywhere
        assert!(resolve_backend(remote_raw(None, Some(""))).is_ok());
    }

    #[test]
    fn the_space_setting_is_checked_once_where_it_is_read() {
        for bad in ["Alpha", "-a", "a b", "a/b", &"a".repeat(33)] {
            let err = resolve_backend(db_raw(None, None, Some(bad)))
                .unwrap_err()
                .to_string();
            assert!(err.contains("NOTELET_SPACE"), "{err}");
            assert!(!err.contains(bad), "the value is not echoed: {err}");
        }
        assert!(resolve_backend(db_raw(None, None, Some("alpha"))).is_ok());
    }

    #[test]
    fn a_database_without_tokens_needs_a_space_to_serve_or_stdio() {
        for mode in [Mode::Serve, Mode::Stdio] {
            let backend = resolve_backend(db_raw(None, None, None)).unwrap();
            let err = backend.serve_plan(mode).unwrap_err().to_string();
            assert!(
                err.contains("NOTELET_SPACE is required") && err.contains("no default"),
                "{mode:?}: {err}"
            );
            let plan = resolve_backend(db_raw(None, None, Some("alpha")))
                .unwrap()
                .serve_plan(mode)
                .unwrap();
            assert!(
                matches!(&plan, ServePlan::DatabaseFixed { space, .. } if space.as_str() == "alpha"),
                "{plan:?}"
            );
        }
    }

    #[test]
    fn a_database_serve_with_entries_takes_each_entrys_space() {
        let text = format!("alpha/alice:{} beta/bob:{}", hex_of("a"), hex_of("b"));
        let plan = resolve_backend(db_raw(Some(&text), None, None))
            .unwrap()
            .serve_plan(Mode::Serve)
            .unwrap();
        let ServePlan::DatabaseTokens { tokens, .. } = plan else {
            panic!("expected per-token spaces")
        };
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens.lookup("b").unwrap().space.as_str(), "beta");
        // `stdio` has no credential: it needs NOTELET_SPACE whatever the table says
        let err = resolve_backend(db_raw(Some(&text), None, None))
            .unwrap()
            .serve_plan(Mode::Stdio)
            .unwrap_err()
            .to_string();
        assert!(err.contains("NOTELET_SPACE is required"), "{err}");
        let plan = resolve_backend(db_raw(Some(&text), None, Some("alpha")))
            .unwrap()
            .serve_plan(Mode::Stdio)
            .unwrap();
        assert!(matches!(plan, ServePlan::DatabaseFixed { .. }));
    }

    #[test]
    fn the_single_token_goes_with_the_space_setting() {
        // NOTELET_TOKEN alone: no space to reach
        let err = resolve_backend(db_raw(None, Some("legacy"), None))
            .unwrap()
            .serve_plan(Mode::Serve)
            .unwrap_err()
            .to_string();
        assert!(err.contains("NOTELET_TOKEN needs NOTELET_SPACE"), "{err}");
        // with it: one entry in that space, written as the fallback actor
        let plan = resolve_backend(db_raw(None, Some("legacy"), Some("alpha")))
            .unwrap()
            .serve_plan(Mode::Serve)
            .unwrap();
        let ServePlan::DatabaseTokens { tokens, .. } = plan else {
            panic!("expected per-token spaces")
        };
        let g = tokens.lookup("legacy").unwrap();
        assert_eq!((g.space.as_str(), g.actor.as_str()), ("alpha", "mcp"));
        // its space is NOTELET_SPACE's, and it says so (it has no entry)
        assert_eq!(g.by, GrantedBy::SpaceSetting);
        // next to entries, it is one more
        let text = format!("beta/bob:{}", hex_of("b"));
        let plan = resolve_backend(db_raw(Some(&text), Some("legacy"), Some("alpha")))
            .unwrap()
            .serve_plan(Mode::Serve)
            .unwrap();
        let ServePlan::DatabaseTokens { tokens, .. } = plan else {
            panic!("expected per-token spaces")
        };
        assert_eq!(tokens.len(), 2);
        // the same token also listed: refused where the environment is read
        let text = format!("alpha/alice:{}", hex_of("legacy"));
        let err = resolve_backend(db_raw(Some(&text), Some("legacy"), Some("alpha")))
            .unwrap_err()
            .to_string();
        assert!(err.contains("also listed"), "{err}");
    }

    #[test]
    fn a_space_setting_that_nothing_would_use_is_refused() {
        let text = format!("beta/bob:{}", hex_of("b"));
        let err = resolve_backend(db_raw(Some(&text), None, Some("alpha")))
            .unwrap()
            .serve_plan(Mode::Serve)
            .unwrap_err()
            .to_string();
        assert!(err.contains("nothing would use it"), "{err}");
    }

    #[test]
    fn a_remote_plan_carries_no_space() {
        let text = format!("alice:{}", hex_of("a"));
        for mode in [Mode::Serve, Mode::Stdio] {
            let plan = resolve_backend(remote_raw(Some(&text), None))
                .unwrap()
                .serve_plan(mode)
                .unwrap();
            let ServePlan::Remote { tokens, .. } = plan else {
                panic!("expected a remote plan")
            };
            assert_eq!(tokens.len(), 1);
        }
    }

    fn ui(secret: Option<&str>, days: Option<&str>, max: Option<&str>) -> UiRaw {
        UiRaw {
            secret: secret.map(str::to_string),
            session_days: days.map(str::to_string),
            session_max_days: max.map(str::to_string),
        }
    }

    /// 32 bytes of hex, a throwaway.
    fn hex_secret() -> String {
        "5a".repeat(32)
    }

    fn db_with_ui(ui: UiRaw) -> anyhow::Result<Backend> {
        let text = format!("alpha/alice:{}", hex_of("a"));
        resolve_backend(Raw {
            ui,
            ..db_raw(Some(&text), None, None)
        })
    }

    // R8
    #[test]
    fn the_ui_login_values_are_checked_where_the_environment_is_read() {
        let secret = hex_secret();
        let cases: [(UiRaw, &str); 8] = [
            // a session of 0 days
            (
                ui(Some(&secret), Some("0"), None),
                "NOTELET_UI_SESSION_DAYS",
            ),
            // a maximum shorter than the lifetime (the default lifetime is 7)
            (
                ui(Some(&secret), None, Some("6")),
                "NOTELET_UI_SESSION_MAX_DAYS",
            ),
            (
                ui(Some(&secret), Some("10"), Some("9")),
                "NOTELET_UI_SESSION_MAX_DAYS",
            ),
            // not a whole number
            (
                ui(Some(&secret), Some("x"), None),
                "NOTELET_UI_SESSION_DAYS",
            ),
            (
                ui(Some(&secret), None, Some("-3")),
                "NOTELET_UI_SESSION_MAX_DAYS",
            ),
            // a secret that is too short, or not hex
            (ui(Some(&"5a".repeat(31)), None, None), "NOTELET_UI_SECRET"),
            (ui(Some(&"zz".repeat(32)), None, None), "NOTELET_UI_SECRET"),
            (ui(Some(&"5".repeat(65)), None, None), "NOTELET_UI_SECRET"),
        ];
        for (raw, var) in cases {
            let shown = format!("{:?}", (&raw.secret, &raw.session_days));
            let err = db_with_ui(raw).unwrap_err().to_string();
            assert!(err.contains(var), "{shown}: {err}");
            assert!(!err.contains("5a5a") && !err.contains("zzzz"), "{err}");
        }
        // the defaults, and an explicit pair
        for raw in [
            ui(Some(&secret), None, None),
            ui(Some(&secret), Some(""), Some("")),
            ui(Some(&secret), Some("1"), Some("1")),
            ui(Some(&secret), Some("14"), Some("60")),
        ] {
            assert!(db_with_ui(raw).is_ok());
        }
    }

    #[test]
    fn without_a_secret_the_ui_values_are_not_read() {
        for raw in [
            ui(None, None, None),
            ui(Some(""), Some("0"), Some("junk")),
            ui(None, Some("0"), Some("junk")),
        ] {
            let backend = db_with_ui(raw).unwrap();
            let plan = backend.serve_plan(Mode::Serve).unwrap();
            let ServePlan::DatabaseTokens { login, .. } = plan else {
                panic!("expected per-token spaces")
            };
            assert!(login.is_none());
        }
    }

    // R15
    #[test]
    fn a_secret_with_no_token_stops_the_start() {
        let secret = hex_secret();
        let databases = [
            Raw {
                ui: ui(Some(&secret), None, None),
                ..db_raw(None, None, Some("alpha"))
            },
            Raw {
                ui: ui(Some(&secret), None, None),
                ..remote_raw(None, None)
            },
        ];
        for raw in databases {
            let err = resolve_backend(raw).unwrap_err().to_string();
            assert!(err.contains("NOTELET_UI_SECRET"), "{err}");
            assert!(err.contains("no token"), "{err}");
            assert!(!err.contains(&secret), "{err}");
        }
    }

    // R15: with tokens the plan carries the login, for both stores.
    #[test]
    fn with_tokens_the_plan_carries_the_login() {
        let secret = hex_secret();
        let plan = db_with_ui(ui(Some(&secret), None, None))
            .unwrap()
            .serve_plan(Mode::Serve)
            .unwrap();
        let ServePlan::DatabaseTokens { login, .. } = plan else {
            panic!("expected per-token spaces")
        };
        assert!(login.is_some());
        // the single token counts as a token
        let plan = resolve_backend(Raw {
            ui: ui(Some(&secret), None, None),
            ..db_raw(None, Some("legacy"), Some("alpha"))
        })
        .unwrap()
        .serve_plan(Mode::Serve)
        .unwrap();
        let ServePlan::DatabaseTokens { login, .. } = plan else {
            panic!("expected per-token spaces")
        };
        assert!(login.is_some());
        let text = format!("alice:{}", hex_of("a"));
        let plan = resolve_backend(Raw {
            ui: ui(Some(&secret), None, None),
            ..remote_raw(Some(&text), None)
        })
        .unwrap()
        .serve_plan(Mode::Serve)
        .unwrap();
        let ServePlan::Remote { login, .. } = plan else {
            panic!("expected a remote plan")
        };
        assert!(login.is_some());
        // the secret is not in Debug
        assert!(!format!("{login:?}").contains("5a5a"));
    }

    #[test]
    fn has_tokens_counts_entries_and_the_single_token() {
        let text = format!("alpha/alice:{}", hex_of("a"));
        assert!(!resolve_backend(db_raw(None, None, Some("a")))
            .unwrap()
            .has_tokens());
        assert!(resolve_backend(db_raw(Some(&text), None, None))
            .unwrap()
            .has_tokens());
        assert!(resolve_backend(db_raw(None, Some("t"), Some("a")))
            .unwrap()
            .has_tokens());
        assert!(!resolve_backend(remote_raw(None, None))
            .unwrap()
            .has_tokens());
        let text = format!("alice:{}", hex_of("a"));
        assert!(resolve_backend(remote_raw(Some(&text), None))
            .unwrap()
            .has_tokens());
    }

    #[test]
    fn fallback_actor_is_validated() {
        assert_eq!(fallback_actor(None).unwrap(), "mcp");
        assert_eq!(fallback_actor(Some(String::new())).unwrap(), "mcp");
        assert_eq!(fallback_actor(Some("dev.1".into())).unwrap(), "dev.1");
        for bad in ["a b", "a:b", "é", &"a".repeat(65)] {
            let err = fallback_actor(Some(bad.into())).unwrap_err().to_string();
            assert!(err.contains("NOTELET_ACTOR"), "{err}");
            assert!(!err.contains(bad));
        }
    }

    #[test]
    fn file_root_is_explicit_and_checked_only_when_serving() {
        assert_eq!(resolve_file_root(None), None);
        assert_eq!(resolve_file_root(Some(String::new())), None);
        // reading a stale value does not fail: migrate / import / export never check it
        let stale = resolve_file_root(Some("/no/such/directory/for/notelet".into()));
        assert_eq!(stale, Some(PathBuf::from("/no/such/directory/for/notelet")));
        let cfg = |root: Option<PathBuf>| Config {
            bind: Config::DEFAULT_BIND.parse().unwrap(),
            actor: "mcp".into(),
            file_root: root,
            write_files: None,
        };
        assert!(cfg(None).check_file_root().is_ok());
        assert!(cfg(Some(env!("CARGO_MANIFEST_DIR").into()))
            .check_file_root()
            .is_ok());
        let err = cfg(stale).check_file_root().unwrap_err().to_string();
        assert!(err.contains("NOTELET_FILE_ROOT"), "{err}");
        assert!(!err.contains("/no/such"), "the value is not echoed: {err}");
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert!(cfg(Some(file.into())).check_file_root().is_err());
    }

    fn raw_stores(database: Option<&str>, remote: Option<&str>, token: Option<&str>) -> Raw {
        Raw {
            database_url: database.map(str::to_string),
            remote_url: remote.map(str::to_string),
            remote_token: token.map(str::to_string),
            actor: "mcp".into(),
            ..Raw::default()
        }
    }

    #[test]
    fn remote_and_database_together_refuse_to_start() {
        let err = resolve_backend(raw_stores(
            Some("pg://x"),
            Some("http://127.0.0.1:1/mcp"),
            None,
        ))
        .unwrap_err()
        .to_string();
        assert!(err.contains("both set"), "{err}");
        assert!(
            !err.contains("pg://x") && !err.contains("127.0.0.1"),
            "{err}"
        );
    }

    #[test]
    fn remote_alone_needs_no_database_url() {
        let b = resolve_backend(raw_stores(
            None,
            Some("http://127.0.0.1:1/mcp"),
            Some("s3cr3t-value"),
        ))
        .unwrap();
        let Backend::Remote { remote: r, .. } = b else {
            panic!("expected remote")
        };
        assert_eq!(r.url, "http://127.0.0.1:1/mcp");
        assert_eq!(r.token.as_deref(), Some("s3cr3t-value"));
        // the token and url never show in Debug
        let dbg = format!("{r:?}");
        assert!(
            !dbg.contains("s3cr3t-value") && !dbg.contains("127.0.0.1"),
            "{dbg}"
        );
        // empty values are unset
        let b = resolve_backend(raw_stores(Some(""), Some("http://h/mcp"), Some(""))).unwrap();
        assert!(matches!(
            b,
            Backend::Remote {
                remote: RemoteConfig { token: None, .. },
                ..
            }
        ));
    }

    #[test]
    fn a_store_is_required_and_a_remote_url_must_be_http() {
        let err = resolve_backend(raw_stores(None, None, None))
            .unwrap_err()
            .to_string();
        assert!(err.contains("NOTELET_DATABASE_URL"), "{err}");
        assert!(resolve_backend(raw_stores(None, Some("ftp://h"), None)).is_err());
        let b = resolve_backend(raw_stores(Some("pg://x"), None, None)).unwrap();
        assert_eq!(b.database_url("migrate").unwrap(), "pg://x");
        // the database URL never shows in Debug
        assert!(!format!("{b:?}").contains("pg://x"));
    }

    #[test]
    fn the_local_cache_switch_is_a_bool_read_only_for_a_remote() {
        let remote = || match resolve_backend(raw_stores(None, Some("http://h/mcp"), Some("tok")))
            .unwrap()
        {
            Backend::Remote { remote, .. } => remote,
            Backend::Database(_) => panic!("expected remote"),
        };
        // off by default: a resolved backend never carries the switch
        let mut r = remote();
        assert!(!r.cache && r.cache_dir.is_none());
        for off in [None, Some(""), Some("false")] {
            r.set_local_cache(off, Some("/x"), None, false).unwrap();
            assert!(!r.cache && r.cache_dir.is_none());
        }
        // on: the directory is resolved too
        r.set_local_cache(Some("true"), Some("/x"), None, false)
            .unwrap();
        assert!(r.cache && r.cache_dir.is_some());
        // anything else is refused, naming the variable
        for bad in ["1", "0", "yes", "TRUE"] {
            let err = remote()
                .set_local_cache(Some(bad), Some("/x"), None, false)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("NOTELET_LOCAL_CACHE") && !err.contains(bad),
                "{err}"
            );
        }
        // a database backend never reads it, so it cannot fail there
        let mut db = resolve_backend(raw_stores(Some("pg://x"), None, None)).unwrap();
        db.read_local_cache_env().unwrap();
        assert_eq!(db.database_url("x").unwrap(), "pg://x");
    }

    #[test]
    fn cache_dir_is_keyed_by_the_url_and_follows_xdg_then_home() {
        let url = "http://127.0.0.1:9/mcp";
        let key = cache_dir(url, Some("tok-a"), Some("/x"), None, false).unwrap();
        let name = key.file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(name.len(), 16);
        assert!(name.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(key, PathBuf::from("/x/notelet").join(&name));
        assert!(!key.to_string_lossy().contains("127.0.0.1"));
        assert!(!key.to_string_lossy().contains("tok-a"));
        // another url, another directory
        assert_ne!(
            cache_dir("http://h/mcp", Some("tok-a"), Some("/x"), None, false),
            Some(key.clone())
        );
        // fallbacks: $HOME/.cache, and ~/Library/Caches on macOS
        let linux = cache_dir(url, Some("tok-a"), None, Some("/home/u"), false).unwrap();
        assert_eq!(linux, PathBuf::from("/home/u/.cache/notelet").join(&name));
        let mac = cache_dir(url, Some("tok-a"), None, Some("/Users/u"), true).unwrap();
        assert_eq!(
            mac,
            PathBuf::from("/Users/u/Library/Caches/notelet").join(&name)
        );
        // a relative or empty XDG_CACHE_HOME is ignored (the spec of XDG)
        for bad in ["", "rel/dir"] {
            let d = cache_dir(url, Some("tok-a"), Some(bad), Some("/home/u"), false).unwrap();
            assert_eq!(d, linux);
        }
        // nothing to build on
        assert_eq!(cache_dir(url, Some("tok-a"), None, None, false), None);
        assert_eq!(
            cache_dir(url, Some("tok-a"), None, Some("rel"), false),
            None
        );
    }

    #[test]
    fn cache_dir_differs_by_the_token_digest() {
        let url = "http://h/mcp";
        let dir = |t: Option<&str>| cache_dir(url, t, Some("/x"), None, false).unwrap();
        // the same url and token: the same directory (it is a cache of that connection)
        assert_eq!(dir(Some("tok-a")), dir(Some("tok-a")));
        // the same url, another token (another space, possibly): another directory
        assert_ne!(dir(Some("tok-a")), dir(Some("tok-b")));
        // no token at all is a key of its own
        assert_ne!(dir(None), dir(Some("tok-a")));
        assert_ne!(dir(None), dir(Some("")));
    }

    #[test]
    fn database_commands_fail_clearly_on_a_remote() {
        let remote = resolve_backend(raw_stores(None, Some("http://h/mcp"), None)).unwrap();
        for cmd in ["migrate", "import", "export", "space"] {
            let err = remote.database_url(cmd).unwrap_err().to_string();
            assert!(
                err.contains(cmd) && err.contains("NOTELET_REMOTE_URL"),
                "{err}"
            );
        }
        let db = resolve_backend(raw_stores(Some("pg://x"), None, None)).unwrap();
        assert_eq!(db.database_url("import").unwrap(), "pg://x");
    }

    #[test]
    fn leading_bom_is_ignored() {
        let t = db_table(&format!("\u{feff}# c\nalpha/alice:{}", hex_of("a"))).unwrap();
        assert_eq!(t.lookup("a").unwrap().actor.as_str(), "alice");
        let t = db_table(&format!("\u{feff}alpha/alice:{}", hex_of("a"))).unwrap();
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn a_pasted_token_is_refused_without_echo() {
        let tok = format!("{TOKEN_PREFIX}{}", "ab".repeat(32));
        for err in [
            db_table(&format!("alpha/alice:{tok}")).unwrap_err(),
            remote_table(&format!("alice:{tok}")).unwrap_err(),
        ] {
            let err = err.to_string();
            assert!(
                err.contains("entry 1") && err.contains("this is a token"),
                "{err}"
            );
            assert!(!err.contains(&tok));
        }
    }

    #[test]
    fn duplicate_digest_is_an_error_even_for_one_actor() {
        let h = hex_of("a");
        let err = db_table(&format!("alpha/alice:{h} beta/bob:{h}"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("entry 2") && err.contains("already listed"),
            "{err}"
        );
        assert!(db_table(&format!("alpha/alice:{h} alpha/alice:{}", h.to_uppercase())).is_err());
        assert!(remote_table(&format!("alice:{h} alice:{h}")).is_err());
    }

    #[test]
    fn a_database_url_is_not_shown_in_a_plan() {
        let plan = resolve_backend(db_raw(None, None, Some("alpha")))
            .unwrap()
            .serve_plan(Mode::Stdio)
            .unwrap();
        assert!(!format!("{plan:?}").contains("pg://x"));
        let ServePlan::DatabaseFixed { url, space } = plan else {
            panic!("expected a fixed space")
        };
        assert_eq!(url.as_str(), "pg://x");
        assert_eq!(space, name("alpha"));
    }
}
