//! Credentials, and the one place that decides what a call reaches: which
//! space, which actor, which service.
//!
//! # The credential
//!
//! A credential is a bearer token. The operator keeps a [`TokenTable`]:
//! sha256 of each token -> what the token grants. With a database store a
//! grant is a [`Grant`], a space and the actor the token writes as (an entry
//! is `<space>/<actor>:<sha256>`, see [`crate::config`]); with a remote store
//! it is the actor alone, because the remote decides the space by the token
//! this process presents to it. A presented token is hashed and looked up;
//! a miss is `401`.
//!
//! The same table authenticates both doors: `Authorization: Bearer` on every
//! request under `/mcp`, and the HTTP Basic password (any user name) on the
//! read-only browser view under `/ui` (see [`crate::ui`]). `/healthz` stays
//! open so a platform health probe needs no secret.
//!
//! The token decides the space; a URL never does. Both doors may still *name*
//! a space in the URL, `/ui/s/<space>/...` and `/mcp/s/<space>` ([`McpUrl`]),
//! so that a page or a client registration says which space it is for. A
//! named space is a check, not a choice: it must be the space of the token,
//! and anything else (another space, a space that does not exist, a path
//! that names no one space) is the same `401` as an unknown token (`404`
//! without tokens, where there is nothing to keep secret). Nothing falls
//! back to the token's own space. `/mcp` without a space is the token's
//! space, as before.
//!
//! # A second way in to the view: a cookie
//!
//! A phone has no keyboard worth typing a token on, so the browser view has a
//! second way in next to Basic: a signed session cookie, handed out by
//! scanning a QR code that a screen already signed in with Basic shows
//! ([`crate::ui`]; the codec and its rules are [`crate::ui_login`]). It is a
//! second *entrance* to the same credential, not a second credential: a cookie
//! names a token by its digest, and every request that carries one is resolved
//! with [`Resolver::resolve_digest`] against the same table as a Basic
//! password, so it reaches the same space, actor and service and nothing else.
//! `/mcp` does not accept it.
//!
//! The cookie is signed with a **secret of its own** (`NOTELET_UI_SECRET`, see
//! [`crate::config`]), never with a digest: the table is allowed to be read by
//! an operator or a backup, and anyone who could read it could otherwise forge
//! a cookie. The secret rides in [`Access::Tokens`] as `login`; without one
//! the view has Basic only, and [`Access::Open`] cannot have one.
//!
//! **Revocation** follows from this: remove a token's line and restart, and
//! its cookies stop working at once (their digest is no longer in the table);
//! change the secret, and every cookie stops. A single phone cannot be ended
//! on its own, because the server keeps no session table.
//!
//! The table holds digests, never tokens, so the file or variable that lists
//! them can be read by an operator or a backup without exposing a working
//! credential. The lookup is a hash-map probe on the digest of the presented
//! token: how long it takes can at most reveal bytes of a digest, from which
//! the token cannot be recovered (the preimage of sha256), so no
//! constant-time comparison of the secret itself is needed.
//!
//! # One value per call: [`Bound`]
//!
//! Everything a call needs to know is one [`Bound`]: the space it reaches
//! ([`CurrentSpace`]: id and name), the [`Actor`] that is recorded as
//! `updated_by`, and the [`NoteService`] of that space. It is made in exactly
//! two kinds of place and used in one:
//!
//! - **made at start-up**, once, after the store is connected and migrated:
//!   a database's space *names* (from the token entries, or `NOTELET_SPACE`)
//!   are resolved to ids by [`notelet_core::SpaceService::open`] ([`Bound::open`],
//!   [`Resolver::open`]), a remote's space is what it answers to `space_current`
//!   ([`crate::remote`]), and the local cache answers from its snapshot
//!   ([`CurrentSpace::Cached`]). Nothing is made per request.
//! - **chosen per call** by [`Resolver::resolve`]: token -> `&Bound`. This is
//!   the one function that turns a credential into a space, an actor and a
//!   service (a caller that holds a token's digest instead of the token, the
//!   view's cookie, uses [`Resolver::resolve_digest`], which `resolve` ends
//!   with). Both middlewares, [`require_bearer`] for `/mcp` and the Basic
//!   gate of [`crate::ui`], call it and put the value they got in the request
//!   (`Extensions`); neither looks at the table, the entry or the space name
//!   itself.
//! - **used** by a handler through [`Binding::resolve`], which hands out the
//!   value of *this* call and nothing else. The server and the view hold no
//!   service of their own ([`crate::server::NoteletMcp`], [`crate::ui`]), so
//!   a handler that forgets to ask for the space has no service to call and
//!   does not compile.
//!
//! [`Binding`] is the two ways a process is bound. [`Binding::Fixed`] is one
//! `Bound` for every call: `stdio`, and a loopback `serve` without tokens.
//! [`Binding::PerRequest`] is `serve` with tokens: the value comes from the
//! request, put there by the middleware, and a request that carries none is
//! an error ([`Unresolved`]). There is no fallback, no default space and no
//! "else the fixed one": the actor and the space of a call are never guessed.
//!
//! Within one MCP session each call is resolved by that request's token, not
//! by the token that opened the session: a client may send a call with
//! another token over the same session id and reaches the space of that
//! token (and writes as its actor), as before for the actor.
//!
//! # What a token does not do
//!
//! A token reaches the notes of one space, as the actor its entry names. It
//! does not name the space to a tool (no tool takes one), and it should not be
//! moved between spaces. **To change a client's space, issue a new token and
//! list it for the other space; do not move an old one.** A new token is a
//! new identity everywhere: a client's local cache is keyed by the URL *and*
//! the token digest ([`crate::local_cache`]), so it starts empty.
//!
//! What happens if a token *is* moved anyway (the operator edits the table of
//! the notelet that holds the token, and restarts it) is bounded, not
//! prevented, for a process that uses that notelet as its store ([`crate::remote`]):
//!
//! - a call reaches the new space from the first request after the restart
//!   (the remote decides by the token), so writes and pass-through reads are
//!   never in the old space;
//! - [`CurrentSpace::Remote`] asks the remote on every `space_current` call and
//!   every browser-view request, so those answer the new space at once; the
//!   cost is one extra round trip per such call (not per note tool);
//! - the local cache ([`CurrentSpace::Cached`]) asks at the start of every
//!   poll pass and at every connect, and drops its mirror and its snapshot
//!   when the id differs. **Until the first successful probe after the
//!   restart, reads answered from the mirror, and `space_current`, still show
//!   the old space, and the answer of a write made meanwhile is placed in the
//!   mirror next to the old space's notes.** That is one poll interval after a
//!   successful pass, and up to the back-off ceiling (see
//!   [`crate::local_cache::Timing`]) when the restart made polls fail, since
//!   the check waits for the task's current sleep to end. A pass or a write
//!   that was in flight across the drop cannot put old notes into the emptied
//!   mirror. One limit remains (a remote that switches the space without
//!   failing a call): see "The space" in [`crate::local_cache`].
//!
//! Rotation: add a second line for the same actor (and space) with the new
//! token's digest, move the client over, remove the old line. Revocation:
//! remove the line and restart; the table is read once at start-up and is not
//! reloaded, which is also why a space created, renamed or deleted while the
//! process runs is picked up by restarting it (a renamed space keeps working
//! under the id it was resolved to, but the name the process shows is the old
//! one; a deleted space makes writes answer `SpaceNotFound`). Sharing one
//! token between clients makes them indistinguishable in `updated_by`; give
//! each client its own.
//!
//! There are no devices, no sessions and no connection limits. The principal
//! is the token holder; where it connects from and how many connections it
//! holds are outside the model. Tracking them would not keep any two sets of
//! notes apart (that is what spaces are for) and would break ordinary use,
//! such as several agent sessions on one token at once. Every token of one
//! space reaches every note of that space; nothing finer exists, and a
//! process that holds tokens of two spaces can read both (that is what holding
//! two keys means).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::{
    extract::Request,
    http::{header::AUTHORIZATION, Extensions, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use notelet_core::{CoreError, NoteService, Space, SpaceName, SpaceNotes, SpaceService};
use sha2::{Digest, Sha256};

use crate::local_cache::LocalCache;
use crate::remote::RemoteNoteRepo;
use crate::ui_login::UiLogin;

/// Who a token writes as: the `updated_by` of its writes. Cheap to clone;
/// part of a [`Bound`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor(Arc<str>);

impl Actor {
    /// Wrap a name. Callers validate with [`valid_actor`] first.
    pub fn new(name: &str) -> Self {
        Self(Arc::from(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An actor name is 1..=64 of `[A-Za-z0-9._-]`: safe to print in a log and
/// to write in an entry line (it holds no `:` and no `/`).
pub fn valid_actor(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Prefix of generated tokens (`notelet-mcp token`). A digest is bare hex, so
/// a token pasted where a digest belongs is recognisable and refused.
pub const TOKEN_PREFIX: &str = "nlt_";

/// sha256 of a token, the key of the table.
pub type TokenDigest = [u8; 32];

/// sha256 of a token.
pub fn digest(token: &str) -> TokenDigest {
    Sha256::digest(token.as_bytes()).into()
}

/// What an entry of a database store grants: the space the token reaches (a
/// name, checked once by [`SpaceName::parse`] where the entry is read; it is
/// resolved to an id at start-up, see [`Resolver::open`]) and the actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub space: SpaceName,
    pub actor: Actor,
    /// Where the space came from, decided where the grant is built, so that a
    /// refusal can say what to fix.
    pub by: GrantedBy,
}

/// Where the space of a [`Grant`] was written.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum GrantedBy {
    /// Entry `n` (from 1) of `NOTELET_TOKENS` or `NOTELET_TOKENS_FILE`
    /// (`source` names which).
    Entry { source: &'static str, n: usize },
    /// `NOTELET_SPACE`, for the single `NOTELET_TOKEN`, which has no entry.
    SpaceSetting,
}

impl std::fmt::Display for GrantedBy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Entry { source, n } => write!(f, "entry {n} of {source}"),
            Self::SpaceSetting => f.write_str("NOTELET_SPACE"),
        }
    }
}

#[cfg(test)]
impl Grant {
    /// A grant as the first entry of a test's token list.
    pub fn for_test(space: SpaceName, actor: Actor) -> Self {
        Self {
            space,
            actor,
            by: GrantedBy::Entry {
                source: "NOTELET_TOKENS",
                n: 1,
            },
        }
    }
}

/// Digest -> what the token grants (`V`: a [`Grant`] for a database store, an
/// [`Actor`] for a remote one). Built once at start-up (see
/// [`crate::config`]), then turned into a [`Resolver`].
#[derive(Clone)]
pub struct TokenTable<V>(HashMap<TokenDigest, V>);

impl<V> Default for TokenTable<V> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<V> std::fmt::Debug for TokenTable<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TokenTable({} entries)", self.0.len())
    }
}

impl<V> TokenTable<V> {
    /// Add an entry; `false` (and no change) when the digest is already
    /// present, because one token cannot be two identities.
    pub fn insert(&mut self, digest: TokenDigest, grant: V) -> bool {
        match self.0.entry(digest) {
            std::collections::hash_map::Entry::Occupied(_) => false,
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(grant);
                true
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether a digest is listed.
    pub fn contains(&self, digest: &TokenDigest) -> bool {
        self.0.contains_key(digest)
    }

    /// The grant of a presented token, if its digest is listed.
    #[cfg(test)]
    pub fn lookup(&self, presented: &str) -> Option<&V> {
        self.0.get(&digest(presented))
    }
}

/// The space a call is in, as `space_current` reports it.
///
/// What can change under a running process decides how it is told:
///
/// - **`Known`**: a database's space, resolved at start-up. The table is read
///   once and a rename is only picked up by a restart, so it cannot change
///   under the process; the name shown is the one resolved at start.
/// - **`Remote`**: the space of a token on another notelet. That notelet can be
///   restarted with the token listed for another space, and nothing in this
///   process is told (rmcp re-opens the expired session by itself), so the
///   remote is **asked every time** (one `space_current` round trip per call).
/// - **`Cached`**: the local cache of `stdio` over a remote. It starts without
///   waiting for the remote, answers from the snapshot it loaded (with no
///   snapshot it connects first), and re-checks the remote on its poll
///   ([`LocalCache::space`], [`crate::local_cache`]).
#[derive(Clone)]
pub enum CurrentSpace {
    /// Id and name, as the store reported them.
    Known(Space),
    /// Asked of the remote on every call.
    Remote(Arc<RemoteNoteRepo>),
    /// Whatever the local cache holds, or learns when it connects.
    Cached(LocalCache),
}

impl CurrentSpace {
    /// The space. For [`CurrentSpace::Remote`] this is a round trip; for
    /// [`CurrentSpace::Cached`] it may wait for the first connection.
    pub async fn get(&self) -> Result<Space, CoreError> {
        match self {
            Self::Known(space) => Ok(space.clone()),
            Self::Remote(remote) => remote.current_space().await,
            Self::Cached(cache) => cache.space().await,
        }
    }
}

/// Everything one call needs: the space it reaches, the actor it writes as,
/// and the service of that space. The value [`Resolver::resolve`] hands out
/// per credential and a handler gets through [`Binding::resolve`].
///
/// The three parts are chosen together and travel together, so a handler
/// cannot pair the actor of one token with the service of another space.
#[derive(Clone)]
pub struct Bound {
    space: CurrentSpace,
    actor: Actor,
    notes: NoteService,
}

impl Bound {
    /// Put the three together. Used where a store is opened (start-up); a
    /// handler never builds one.
    pub fn new(space: CurrentSpace, actor: Actor, notes: NoteService) -> Self {
        Self {
            space,
            actor,
            notes,
        }
    }

    /// The space called `name` of a database store, with its service.
    /// [`CoreError::SpaceNotFound`] if there is none: nothing is created.
    pub async fn open(
        spaces: &SpaceService,
        name: &SpaceName,
        actor: Actor,
    ) -> Result<Self, CoreError> {
        let SpaceNotes { space, notes } = spaces.open(name).await?;
        Ok(Self::new(CurrentSpace::Known(space), actor, notes))
    }

    /// The space of this call.
    pub fn space(&self) -> &CurrentSpace {
        &self.space
    }

    /// The actor recorded as `updated_by` by the writes of this call.
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The service of the notes of this call's space.
    pub fn notes(&self) -> &NoteService {
        &self.notes
    }
}

/// The request carried no [`Bound`] although the process is bound per
/// request: a handler was reached without going through the middleware that
/// resolves the token. It is a bug, never something to repair by guessing a
/// space.
#[derive(Debug)]
pub struct Unresolved;

impl std::fmt::Display for Unresolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the request carries no resolved space: it did not pass the token check")
    }
}

impl std::error::Error for Unresolved {}

/// How a process is bound to spaces. See the module doc.
#[derive(Clone)]
pub enum Binding {
    /// One [`Bound`] for every call: `stdio`, and a loopback `serve` without
    /// tokens.
    Fixed(Bound),
    /// `serve` with tokens: the [`Bound`] of a call is in its request, put
    /// there by [`require_bearer`] or the Basic gate of [`crate::ui`].
    /// Without it the call is refused ([`Unresolved`]); there is no fallback.
    PerRequest,
}

impl Binding {
    /// The [`Bound`] of this call. `requested` is the extensions of the HTTP
    /// request (`None` where there is none, as over `stdio`).
    pub fn resolve(&self, requested: Option<&Extensions>) -> Result<Bound, Unresolved> {
        match self {
            Self::Fixed(bound) => Ok(bound.clone()),
            Self::PerRequest => requested
                .and_then(|e| e.get::<Bound>())
                .cloned()
                .ok_or(Unresolved),
        }
    }
}

/// Credential -> [`Bound`], for every token of the table. Built once at
/// start-up from a table whose spaces exist; [`Resolver::resolve`] is the one
/// function that decides which space, actor and service a presented token
/// reaches.
#[derive(Clone)]
pub struct Resolver {
    bound: HashMap<TokenDigest, Bound>,
}

impl Resolver {
    /// A database store: open the space each entry names, once per space.
    /// An entry naming a space that does not exist stops the start
    /// ([`CoreError::SpaceNotFound`], with the name and what to do); nothing
    /// is created, so a mistyped name makes no space.
    pub async fn open(table: TokenTable<Grant>, spaces: &SpaceService) -> anyhow::Result<Self> {
        let mut opened: BTreeMap<SpaceName, SpaceNotes> = BTreeMap::new();
        let mut bound = HashMap::with_capacity(table.0.len());
        // in the order they were written, so that the first mistake is the one named
        let mut grants: Vec<(TokenDigest, Grant)> = table.0.into_iter().collect();
        grants.sort_by(|a, b| a.1.by.cmp(&b.1.by));
        for (digest, grant) in grants {
            if !opened.contains_key(&grant.space) {
                let notes = spaces.open(&grant.space).await.map_err(|e| match e {
                    CoreError::SpaceNotFound(_) => anyhow::anyhow!(
                        "{} names the space {}, which does not exist \
                         (create it with `notelet-mcp space create {}`, or fix {})",
                        grant.by,
                        grant.space,
                        grant.space,
                        match grant.by {
                            GrantedBy::Entry { .. } => "the entry",
                            GrantedBy::SpaceSetting => "NOTELET_SPACE",
                        }
                    ),
                    other => anyhow::Error::new(other)
                        .context(format!("opening the space named by {}", grant.by)),
                })?;
                opened.insert(grant.space.clone(), notes);
            }
            let SpaceNotes { space, notes } = opened[&grant.space].clone();
            bound.insert(
                digest,
                Bound::new(CurrentSpace::Known(space), grant.actor, notes),
            );
        }
        Ok(Self { bound })
    }

    /// A remote store: every token reaches the one space the remote gave this
    /// process, through the one remote service, as its own actor.
    pub fn over_remote(
        table: TokenTable<Actor>,
        space: &CurrentSpace,
        notes: &NoteService,
    ) -> Self {
        let bound = table
            .0
            .into_iter()
            .map(|(digest, actor)| (digest, Bound::new(space.clone(), actor, notes.clone())))
            .collect();
        Self { bound }
    }

    /// What a presented token reaches, or `None` when it is not listed. The
    /// one place a credential becomes a space, an actor and a service.
    pub fn resolve(&self, presented: &str) -> Option<&Bound> {
        self.resolve_digest(&digest(presented))
    }

    /// What a token reaches, given the digest of the token. The same lookup
    /// [`Resolver::resolve`] ends with, for a caller that holds a digest and
    /// not a token: the browser view's login code and session cookie name a
    /// token by its digest ([`crate::ui_login`]). A digest that is not in the
    /// table (a token that was removed) reaches nothing.
    pub fn resolve_digest(&self, digest: &TokenDigest) -> Option<&Bound> {
        self.bound.get(digest)
    }

    /// The number of tokens.
    pub fn len(&self) -> usize {
        self.bound.len()
    }

    /// A resolver over given values, for tests that build their own spaces.
    #[cfg(test)]
    pub fn from_bound(entries: impl IntoIterator<Item = (TokenDigest, Bound)>) -> Self {
        Self {
            bound: entries.into_iter().collect(),
        }
    }
}

/// How `serve` lets requests in: no credential on a loopback address, or the
/// tokens of a [`Resolver`]. It is built once from the configuration and
/// handed to both doors ([`crate::server`], [`crate::ui`]), which therefore
/// agree on who may call and what they reach.
#[derive(Clone)]
pub enum Access {
    /// No tokens (loopback binds only): every call is this [`Bound`].
    Open(Bound),
    /// Tokens: each call is the [`Bound`] of its token.
    Tokens {
        /// Token -> [`Bound`], for both doors.
        resolver: Arc<Resolver>,
        /// The signing secret and lifetimes of the browser view's second
        /// way in (a cookie, see the module doc), when the operator set a
        /// secret. `/mcp` never looks at it. [`Access::Open`] has no such
        /// field: with no credential there is nothing for a cookie to stand
        /// for.
        login: Option<UiLogin>,
    },
}

impl Access {
    /// The binding the handlers of this access use.
    pub fn binding(&self) -> Binding {
        match self {
            Self::Open(bound) => Binding::Fixed(bound.clone()),
            Self::Tokens { .. } => Binding::PerRequest,
        }
    }

    /// Whether requests must present a token.
    pub fn is_authenticated(&self) -> bool {
        matches!(self, Self::Tokens { .. })
    }
}

/// The token of `Authorization: Bearer <token>`.
pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

/// The password of `Authorization: Basic <base64(user:password)>`. The user
/// name is ignored: there are no users, only tokens.
pub fn basic_token(headers: &HeaderMap) -> Option<String> {
    let (scheme, encoded) = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))?;
    if !scheme.eq_ignore_ascii_case("Basic") {
        return None;
    }
    let raw = base64_decode(encoded.trim())?;
    let colon = raw.iter().position(|b| *b == b':')?;
    String::from_utf8(raw[colon + 1..].to_vec()).ok()
}

/// Standard-alphabet base64 with optional `=` padding; `None` on anything
/// else. Small enough not to be worth a dependency.
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let s = s.trim_end_matches('=').as_bytes();
    if s.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for chunk in s.chunks(4) {
        let mut acc = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            acc |= val(*c)? << (18 - 6 * i);
        }
        let bytes = acc.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

/// Which space a URL under `/mcp` names. `/mcp` itself names none (the token
/// decides alone); `/mcp/s/<space>` names one, and the token must reach that
/// very space. Read from the path the client sent, before any nesting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpUrl<'a> {
    /// `/mcp`, or a path under it that is not under `/mcp/s/`: the space of
    /// the token, as before the URL could name one.
    Plain,
    /// `/mcp/s/<segment>` (a trailing `/` allowed): the segment as written,
    /// not yet checked against anything (it may not even be a space name).
    Space(&'a str),
    /// `/mcp/s`, `/mcp/s/`, or a path below `/mcp/s/<segment>/`: names no one
    /// space, so it is refused like a space the token does not reach. It is
    /// never served as the token's space: that would be a fallback.
    Malformed,
}

impl<'a> McpUrl<'a> {
    /// Read the space of a request path (`/mcp...`).
    pub fn of(path: &'a str) -> Self {
        let Some(rest) = path.strip_prefix("/mcp/s") else {
            return Self::Plain;
        };
        let rest = match rest.strip_prefix('/') {
            Some(rest) => rest,
            // `/mcp/s` itself names nothing; `/mcp/sx` is another path
            None if rest.is_empty() => return Self::Malformed,
            None => return Self::Plain,
        };
        let segment = rest.strip_suffix('/').unwrap_or(rest);
        if segment.is_empty() || segment.contains('/') {
            Self::Malformed
        } else {
            Self::Space(segment)
        }
    }

    /// The URL of a request as its client sent it: axum's `OriginalUri` when
    /// the request went through a nested router (which strips the prefix
    /// from the URI), its own URI otherwise.
    pub fn of_request(req: &'a Request) -> Self {
        let path = req
            .extensions()
            .get::<axum::extract::OriginalUri>()
            .map(|o| o.0.path())
            .unwrap_or_else(|| req.uri().path());
        Self::of(path)
    }
}

/// The answer to every refused `/mcp` request with tokens: a missing or
/// unknown token, a URL naming a space the token does not reach (or a space
/// that does not exist), and a URL that names no one space. One answer, so
/// that nothing about a space is revealed, before authentication or after.
fn bearer_refused() -> Response {
    (StatusCode::UNAUTHORIZED, "missing or invalid bearer token").into_response()
}

/// axum middleware for `/mcp`: reject with 401 unless the bearer token is
/// listed; on a hit, put its [`Bound`] in the request extensions, where the
/// tool handlers read it ([`Binding::resolve`]).
///
/// When the URL names a space (`/mcp/s/<space>`, see [`McpUrl`]), the space
/// of the token must be that space: the URL selects nothing, it only says
/// which space the client was registered for, so a client that holds a token
/// of another space is refused instead of being served in that other space.
/// The refusal is the same `401` as an unknown token. The space is asked of
/// the token's [`Bound`] once per such request: free for a database, one
/// round trip for a remote store (`502` when the remote does not answer), so
/// that a token moved on the remote is refused at once. `/mcp` without a
/// space is unchanged and costs nothing more.
pub async fn require_bearer(resolver: Arc<Resolver>, mut req: Request, next: Next) -> Response {
    let Some(bound) = bearer_token(req.headers())
        .and_then(|t| resolver.resolve(t))
        .cloned()
    else {
        return bearer_refused();
    };
    match McpUrl::of_request(&req) {
        McpUrl::Plain => {}
        McpUrl::Malformed => return bearer_refused(),
        McpUrl::Space(segment) => match bound.space().get().await {
            Ok(space) if space.name.as_str() == segment => {}
            Ok(_) => return bearer_refused(),
            Err(e) => {
                tracing::error!(error = %e.chain(), "mcp request: the space of the token could not be read");
                return (StatusCode::BAD_GATEWAY, "the store did not answer").into_response();
            }
        },
    }
    req.extensions_mut().insert(bound);
    next.run(req).await
}

/// axum middleware for `/mcp` without tokens (a loopback `serve`, one fixed
/// space): a URL that names a space must name that one. There is no
/// credential and so nothing to keep secret: a URL naming another space, or
/// no one space, is `404`, after the same loopback `Host` check rmcp applies
/// (`403` otherwise), so that a page reached by DNS rebinding learns nothing
/// either. `/mcp` without a space is passed through untouched.
pub async fn require_fixed_space(bound: Bound, req: Request, next: Next) -> Response {
    let segment = match McpUrl::of_request(&req) {
        McpUrl::Plain => return next.run(req).await,
        McpUrl::Space(segment) => Some(segment),
        McpUrl::Malformed => None,
    };
    if !crate::ui::host_is_loopback(&req) {
        return (StatusCode::FORBIDDEN, "forbidden: host not allowed").into_response();
    }
    let space = match bound.space().get().await {
        Ok(space) => space,
        Err(e) => {
            tracing::error!(error = %e.chain(), "mcp request: the space could not be read");
            return (StatusCode::BAD_GATEWAY, "the store did not answer").into_response();
        }
    };
    if segment != Some(space.name.as_str()) {
        return (StatusCode::NOT_FOUND, "no such space").into_response();
    }
    next.run(req).await
}

/// Fixtures for the tests of this crate that need a bound space.
#[cfg(test)]
pub mod testing {
    use notelet_core::{MemoryNoteRepo, SpaceId};

    use super::*;

    /// A space called `name` (id 1) over a fresh memory store, written as
    /// `actor`. For tests that need one space and no space store.
    pub fn bound(name: &str, actor: &str) -> Bound {
        Bound::new(
            CurrentSpace::Known(Space {
                id: SpaceId::new(1),
                name: SpaceName::parse(name).unwrap(),
            }),
            Actor::new(actor),
            NoteService::new(Arc::new(MemoryNoteRepo::default())),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use notelet_core::MemorySpaces;

    fn headers(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(AUTHORIZATION, HeaderValue::from_str(v).unwrap());
        h
    }

    fn name(s: &str) -> SpaceName {
        SpaceName::parse(s).unwrap()
    }

    fn grant(space: &str, actor: &str) -> Grant {
        Grant::for_test(name(space), Actor::new(actor))
    }

    #[test]
    fn bearer_hits_and_misses() {
        let tok = |v: &str| bearer_token(&headers(v)).map(str::to_string);
        assert_eq!(tok("Bearer abc").as_deref(), Some("abc"));
        assert_eq!(tok("Bearer ").as_deref(), Some(""));
        assert_eq!(tok("bearer abc"), None);
        assert_eq!(tok("Basic abc"), None);
        assert_eq!(bearer_token(&HeaderMap::new()), None);
    }

    #[test]
    fn basic_takes_the_password_with_any_user() {
        let tok = |v: &str| basic_token(&headers(v));
        // "anyone:abc", "x:xyz", "abc" (no colon)
        assert_eq!(tok("Basic YW55b25lOmFiYw==").as_deref(), Some("abc"));
        assert_eq!(tok("basic YW55b25lOmFiYw").as_deref(), Some("abc"));
        assert_eq!(tok("Basic eDp4eXo=").as_deref(), Some("xyz"));
        assert_eq!(tok("Basic YWJj"), None);
        assert_eq!(tok("Bearer abc"), None);
        assert_eq!(tok("Basic !!!!"), None);
        assert_eq!(tok("Basic"), None);
        assert_eq!(basic_token(&HeaderMap::new()), None);
    }

    #[test]
    fn duplicate_digest_is_refused() {
        let mut t = TokenTable::default();
        assert!(t.insert(digest("abc"), grant("alpha", "alice")));
        assert!(!t.insert(digest("abc"), grant("beta", "carol")));
        assert_eq!(t.lookup("abc").unwrap().actor.as_str(), "alice");
        assert_eq!(t.len(), 1);
        assert!(t.contains(&digest("abc")));
        assert!(t.lookup("abd").is_none());
    }

    #[test]
    fn the_space_of_an_mcp_url() {
        use McpUrl::*;
        for (path, want) in [
            ("/mcp", Plain),
            ("/mcp/", Plain),
            ("/mcp/other", Plain),
            ("/mcp/sx", Plain),
            ("/mcp/s/alpha", Space("alpha")),
            ("/mcp/s/alpha/", Space("alpha")),
            ("/mcp/s/Not-A-Name", Space("Not-A-Name")),
            ("/mcp/s", Malformed),
            ("/mcp/s/", Malformed),
            ("/mcp/s//", Malformed),
            ("/mcp/s//alpha", Malformed),
            ("/mcp/s/alpha/x", Malformed),
            ("/mcp/s/alpha//", Malformed),
        ] {
            assert_eq!(McpUrl::of(path), want, "{path}");
        }
    }

    #[test]
    fn actor_names() {
        for ok in ["a", "mcp", "Alice.2_x-y", &"a".repeat(64)] {
            assert!(valid_actor(ok), "{ok}");
        }
        for bad in ["", "a b", "a:b", "é", "a/b", &"a".repeat(65)] {
            assert!(!valid_actor(bad), "{bad}");
        }
    }

    #[test]
    fn base64_round_trips_known_values() {
        assert_eq!(base64_decode("").unwrap(), b"");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        assert_eq!(base64_decode("Zm8=").unwrap(), b"fo");
        assert_eq!(base64_decode("Zm9v").unwrap(), b"foo");
        assert_eq!(base64_decode("Zm9vYmFy").unwrap(), b"foobar");
        assert!(base64_decode("Z").is_none());
    }

    /// Two spaces on the memory space store, one token each, and a third
    /// token of the first space under another actor.
    async fn two_spaces() -> (SpaceService, Resolver) {
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        spaces.create(&name("alpha")).await.unwrap();
        spaces.create(&name("beta")).await.unwrap();
        let mut table = TokenTable::default();
        table.insert(digest("token-a"), grant("alpha", "alice"));
        table.insert(digest("token-b"), grant("beta", "bob"));
        table.insert(digest("token-a2"), grant("alpha", "carol"));
        let resolver = Resolver::open(table, &spaces).await.unwrap();
        (spaces, resolver)
    }

    #[tokio::test]
    async fn a_token_resolves_to_its_space_actor_and_service() {
        let (_spaces, resolver) = two_spaces().await;
        let a = resolver.resolve("token-a").unwrap();
        let b = resolver.resolve("token-b").unwrap();
        let a2 = resolver.resolve("token-a2").unwrap();
        assert_eq!(a.space().get().await.unwrap().name, name("alpha"));
        assert_eq!(b.space().get().await.unwrap().name, name("beta"));
        assert_eq!(a.actor().as_str(), "alice");
        assert_eq!(a2.actor().as_str(), "carol");
        assert!(resolver.resolve("nobody").is_none());
        assert_eq!(resolver.len(), 3);

        // the two tokens of one space reach the same notes; the other space
        // does not see them
        a.notes()
            .put("n/x.md", "from a", None, "alice")
            .await
            .unwrap();
        assert_eq!(a2.notes().get("n/x.md").await.unwrap().body, "from a");
        assert!(matches!(
            b.notes().get("n/x.md").await,
            Err(CoreError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn an_entry_naming_a_missing_space_stops_the_start_and_creates_nothing() {
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        spaces.create(&name("alpha")).await.unwrap();
        let mut table = TokenTable::default();
        table.insert(digest("t1"), grant("alpha", "alice"));
        table.insert(digest("t2"), grant("gamma", "bob"));
        let err = Resolver::open(table, &spaces).await.err().unwrap();
        let text = err.to_string();
        assert!(
            text.contains("gamma") && text.contains("does not exist"),
            "{text}"
        );
        let listed: Vec<_> = spaces
            .list()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name.to_string())
            .collect();
        assert_eq!(listed, ["alpha"], "a mistyped name makes no space");
    }

    #[test]
    fn a_per_request_binding_without_a_resolved_value_is_an_error() {
        let fixed = Binding::Fixed(testing::bound("alpha", "me"));
        // fixed ignores the request, with or without one
        assert_eq!(fixed.resolve(None).unwrap().actor().as_str(), "me");
        assert_eq!(
            fixed
                .resolve(Some(&Extensions::new()))
                .unwrap()
                .actor()
                .as_str(),
            "me"
        );
        // per request has no fallback
        assert!(Binding::PerRequest.resolve(None).is_err());
        assert!(Binding::PerRequest
            .resolve(Some(&Extensions::new()))
            .is_err());
        let mut ext = Extensions::new();
        ext.insert(testing::bound("beta", "bob"));
        assert_eq!(
            Binding::PerRequest
                .resolve(Some(&ext))
                .unwrap()
                .actor()
                .as_str(),
            "bob"
        );
    }

    #[test]
    fn open_access_is_fixed_and_tokens_are_per_request() {
        let open = Access::Open(testing::bound("alpha", "me"));
        assert!(matches!(open.binding(), Binding::Fixed(_)));
        assert!(!open.is_authenticated());
        let tokens = Access::Tokens {
            resolver: Arc::new(Resolver::from_bound([])),
            login: None,
        };
        assert!(matches!(tokens.binding(), Binding::PerRequest));
        assert!(tokens.is_authenticated());
    }

    #[tokio::test]
    async fn a_digest_resolves_like_its_token() {
        let (_spaces, resolver) = two_spaces().await;
        let hit = resolver.resolve_digest(&digest("token-b")).unwrap();
        assert_eq!(hit.actor().as_str(), "bob");
        assert!(resolver.resolve_digest(&digest("nobody")).is_none());
        assert_eq!(
            resolver.resolve("token-b").unwrap().actor(),
            resolver.resolve_digest(&digest("token-b")).unwrap().actor()
        );
    }
}
