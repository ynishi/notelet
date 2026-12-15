//! A read-only browser view of the store, served by `serve` next to `/mcp`.
//!
//! It is a projection for a human reading notes, not part of the model: it
//! calls the same [`NoteService`] methods the tools do (`get`, `list`,
//! `search`), has no route that writes, and adds nothing to the store.
//!
//! # One space per URL
//!
//! Every URL of the view carries the space right after the `/ui` prefix,
//! `/ui/s/<space>/...`, and every page shows the space's name in its heading.
//! The view reaches exactly one space per request, the space of the token
//! that authenticated it ([`crate::auth::Resolver::resolve`]); it holds no
//! service of its own, so a handler can only use the [`Scope`] the request
//! carries. Every link a page renders stays inside the space (`href`s are
//! built from the one `base` of the request, and relative links in a note
//! resolve against `/ui/s/<space>/note/...`).
//!
//! | route (GET) | shows |
//! |---|---|
//! | `/ui/s/<space>/` | the top-level prefixes (`projects/`, `tasks/`, `lists/` and any other that exists), top-level notes, a search form |
//! | `/ui/s/<space>/tree/{prefix}` | one page (100) of `list(prefix)`: path, size in bytes, updated_at; the prefixes directly below; `?cursor=` for the next page |
//! | `/ui/s/<space>/note/{path}` | the note's body, with version, updated_at and size, and the whole-note reference `notelet:<path>@v<version>`. A path whose last segment has no `.`, or whose extension is `md` / `markdown` / `mdx` (ASCII case-insensitive), is rendered from Markdown (see [`crate::render`]) with, per heading, an `id`, a `¶` link and the section reference (below); any other note is shown as code: one `<pre class="code">` with a numbered line per source line (`id="L<n>"`, line numbers drawn by CSS) and no section references |
//! | `/ui/s/<space>/search?q=&prefix=` | up to three groups, in order. **Prefix match**: note paths whose part after `prefix` starts with `q` (ASCII case-insensitive), each cut to its minimal match (the path up to the end of the segment holding the end of the match, with the trailing `/` when that is not the whole path), so `alc/x.md` and `alc/y.md` give one row `alc/`. **Path match**: paths whose part after `prefix` contains `q` but does not start with it (matching is on the part of the path after `prefix`, which is added back to each row), cut the same way at the first occurrence (`projects/alc/journal.md` gives `projects/alc/`). A cut ending in `/` links to the tree page, a whole path to the note page; rows are deduplicated and sorted. Both come from a bounded scan of `list(prefix)` that shares [`SCAN_PAGES`] with the prefix scan (the truncation notice is shown when it stops early), and only on the first page: a `cursor` page shows only the third group. **Notes**: `search(q, prefix)` hits (path or body) with snippets and the `next` link. An empty group is not shown; `No match.` appears only when all three are empty. A leading `/` of `prefix` is stripped before any use. An empty `q` with a non-empty `prefix` answers `303 See Other` to the tree page of `<prefix>` (an invalid prefix gets the error page); both empty shows only the form |
//! | `/ui/s/<space>/phone` | only with a login secret (below), and only for a request that came in with HTTP Basic: a page with a QR code and, as text, the URL it holds, `https://<Host>/ui/login?code=<code>`, to sign a phone in |
//! | `/ui/login?code=` | only with a login secret: exchanges a login code for a session cookie and answers `303 See Other` to `/ui/s/<space>/` (below) |
//!
//! # Access
//!
//! When tokens are configured, every `/ui` request needs credentials, in one
//! of two forms: HTTP Basic with any listed token as the password (any user
//! name; the same table as `/mcp`, see [`crate::auth`]), or, when the operator
//! set a login secret (`NOTELET_UI_SECRET`, see [`crate::config`]), a signed
//! session cookie (below). **Which token was used decides the space**: the
//! token resolves to its space ([`crate::auth::Resolver::resolve`] for a
//! password, [`crate::auth::Resolver::resolve_digest`] for the digest a cookie
//! names, the same lookup the `/mcp` door ends with), and the URL's space must
//! be that space. Otherwise the answer is `401` with
//! `WWW-Authenticate: Basic realm="notelet/<space>", charset="UTF-8"`, `<space>`
//! being the space the URL names (just `realm="notelet"` when the URL names
//! none, or a string that is not a space name). Because the realm follows the
//! URL, a browser that remembers the credentials of one space asks again for
//! another, so changing the space changes the credentials.
//!
//! The space of a request is asked once, by the gate. For a database it is the
//! one resolved at start-up. When this process uses another notelet as its
//! store, that notelet can be restarted with the token in another space, so
//! the space is asked of it on every request (one extra round trip, and a
//! `502` if it does not answer), and a token that was moved is refused for the
//! old URL and redirected for the old scheme at once.
//!
//! **Nothing about a space's existence is revealed before authentication.**
//! A URL naming a space that does not exist, a URL naming a space the token
//! does not reach, and a wrong or missing token all get the same `401` with
//! the same realm for the same URL; only a valid token for that very space
//! gets a page.
//!
//! The URLs of earlier versions, which have no space segment (`/ui/`,
//! `/ui/tree/..`, `/ui/note/..`, `/ui/search`), still work: after
//! authentication the answer is `303 See Other` to the same page, with its
//! query string, in the space of that token (`/ui/note/a/b.md?x=1` becomes
//! `/ui/s/<space>/note/a/b.md?x=1`). Links already written keep working, and
//! the redirect needs the token, so it says nothing to someone without one.
//!
//! Without tokens (loopback binds only, see [`crate::config`]) there is no
//! credential and one fixed space: the view accepts only a loopback `Host`
//! (see [`loopback_host`]) and answers `403` to anything else, the same guard
//! against DNS rebinding that `/mcp` gets from rmcp's `allowed_hosts`. A URL
//! naming another space is `404` there (there is no secret to protect), and
//! the old URLs redirect to the fixed space.
//!
//! # Signing a phone in
//!
//! Without a login secret nothing in this section exists: `/ui/s/<space>/phone`
//! and `/ui/login` are `404`, a cookie is not looked at, and Basic is asked
//! for as above. (Access without tokens cannot have a secret: see
//! [`crate::auth::Access`].) With one, the rules of [`crate::ui_login`] apply:
//!
//! 1. A screen that is signed in with **Basic** opens `/ui/s/<space>/phone`.
//!    It shows a login code for the token it used, as a QR code and as the
//!    URL in text. The URL is `https://<Host>/ui/login?code=...`: the scheme is
//!    always `https`, because the cookie is `Secure` and a browser keeps such a
//!    cookie only from an https page (a hosted instance is behind a TLS
//!    proxy; a loopback `http` bind cannot be signed in this way). A request
//!    that came in with a **cookie** gets `401` here: if a session could issue
//!    codes it could renew itself without end and the absolute lifetime would
//!    mean nothing.
//! 2. The phone opens the URL. `/ui/login` needs no credentials, only a code
//!    that is genuine, not expired and for a token that is still listed. It
//!    answers `303 See Other` to `/ui/s/<space>/` (a URL without the code) with
//!    a `Set-Cookie`, or `401` with the same Basic challenge as everywhere in
//!    this view. **Both answers carry `Referrer-Policy: no-referrer` and
//!    `Cache-Control: no-store`**, so the URL with the code is not passed on
//!    or kept.
//! 3. The cookie is `__Secure-notelet-ui`, `Path=/ui/s/<space>`, `HttpOnly`,
//!    `Secure`, `SameSite=Lax` and a `Max-Age` ([`session_cookie`] is the one
//!    place its attributes are written). The name says by itself that the
//!    browser must refuse it over http; the path keeps it to one space (so
//!    `__Host-`, which needs `Path=/`, cannot be used). `Lax`, not `Strict`: a
//!    `Strict` cookie is not sent on the request that follows a redirect from
//!    another site, which is how a link from a chat reaches the page. If the
//!    view ever gets a route that writes, this is to be revisited.
//!
//! The order in the gate is fixed. **If a request has an `Authorization`
//! header it is decided by Basic alone** (a cookie next to a wrong password
//! does not help); without one, by the cookie: signature and time
//! ([`crate::ui_login::UiLogin::verify_session`]), then the token must still
//! be listed, then the URL's space must be the token's, and only a request that
//! passed all three can get a fresh `Set-Cookie` (a session in its second half
//! is extended with the response, never past the absolute limit, and not on a
//! `401` that a handler gives, such as `/phone` asked by a session). When the
//! request carries several cookies of that name, the first that passes the
//! first two checks is used, so a stale or planted one does not shut out a
//! good one. **Every
//! refusal, whatever the reason, is the same `401` as a bad password**, with
//! the same realm, and carries no `Set-Cookie`, so an answer does not say
//! whether a cookie was forged, expired, for a removed token or for another
//! space.
//!
//! The time comes from a clock that the router is built with (the system
//! clock in the server); this is the only place the login reads it.
//!
//! References: so a reader can tell an agent which part of which version they
//! mean, the note page shows `notelet:<path>@v<version>` at the top and, next
//! to each heading, `notelet:<path>@v<version>#L<first>-L<last> "<heading
//! line>"` as a `<code class="ref">` with `user-select: all` (one click
//! selects it). Lines are 1-based lines of the body as `note_get` returns it;
//! a section runs from its heading to the line before the next heading of the
//! same or a higher level (see [`crate::render::note_markdown`]). An agent
//! resolves one with `note_get`; when the version has moved on it uses
//! `note_history` for a version a `note_put` or `note_delete` replaced (a
//! version moved on only by `note_append` is not in history, but appends only
//! add lines at the end, so the range holds as given and the last section may
//! now run longer; see `notelet://guides/onboarding`). It is plain text: no script,
//! and the policy below is unchanged.
//!
//! Pages are plain HTML with inline CSS: no script, no external asset, a
//! `Content-Security-Policy` that forbids both, and `Cache-Control:
//! no-store` so note bodies are not kept in a browser or proxy cache. The prefixes shown on `/ui/`
//! and above a listing come from a bounded scan of `list` (at most
//! [`SCAN_PAGES`] pages of 1000 paths); past that the page says the list may
//! be incomplete.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::{
    extract::{rejection::QueryRejection, FromRequestParts, Path, Query, Request, State},
    http::{
        header::{self, InvalidHeaderValue},
        request::Parts,
        HeaderMap, HeaderValue, Method, StatusCode, Uri,
    },
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
    routing::get,
    Router,
};
use notelet_core::domain::validate_prefix;
use notelet_core::{CoreError, ListHint, NoteService, Space, SpaceName};
use serde::Deserialize;

use crate::auth::{basic_token, digest, Access, Binding, Bound, Resolver, TokenDigest};
use crate::render::{
    escape, is_markdown_path, note_code, note_markdown, note_ref, qr_svg, query_value, QrError,
};
use crate::ui_login::{IssuedSession, Renewal, UiLogin, UnixTime};

/// The name of the session cookie. `__Secure-` makes a browser refuse to
/// store it unless it is set over https with `Secure`.
const SESSION_COOKIE: &str = "__Secure-notelet-ui";

/// Where the router reads the time from: the system clock in the server, a
/// value in a test.
pub(crate) type Clock = Arc<dyn Fn() -> UnixTime + Send + Sync>;

/// The system clock.
fn system_clock() -> UnixTime {
    UnixTime::from_secs(chrono::Utc::now().timestamp())
}

/// Prefixes always offered on `/ui/`, whether or not anything is under them
/// yet (the path convention from `notelet_core`).
const CONVENTIONAL: [&str; 3] = ["projects/", "tasks/", "lists/"];

/// Upper bound on `list` pages read to find the prefixes below a prefix.
pub const SCAN_PAGES: usize = 5;

/// Rows on one listing page.
const PAGE: u32 = 100;

/// The state of the routes: how a request is bound to a space, and nothing
/// else. There is no service here on purpose: a handler gets its notes only
/// from the [`Scope`] of its request, so a handler that forgets to ask for
/// the space has nothing to call.
#[derive(Clone)]
struct Ui {
    binding: Binding,
    /// What `/phone` and `/ui/login` need: present only when the access has
    /// tokens and a login secret.
    door: Option<Door>,
}

/// The browser login of an [`Access::Tokens`] that has a secret: the codec
/// and policy, the table to look a digest up in, and the clock.
#[derive(Clone)]
struct Door {
    login: UiLogin,
    resolver: Arc<Resolver>,
    clock: Clock,
}

/// How the gate let this request in, and with which token. Put on the request
/// next to the [`Bound`] (only when the access has tokens); the one handler
/// that cares is [`phone`].
#[derive(Clone)]
enum Authenticated {
    /// HTTP Basic with the listed token whose digest this is.
    Basic { digest: TokenDigest },
    /// A session cookie for the token whose digest this is; `started_at` is
    /// the first login it descends from.
    Session {
        digest: TokenDigest,
        started_at: UnixTime,
    },
}

impl Authenticated {
    /// The digest of the token the request came in with, either way.
    fn digest(&self) -> &TokenDigest {
        match self {
            Self::Basic { digest } | Self::Session { digest, .. } => digest,
        }
    }
}

/// What one request of the view may use: the name of its space, the base of
/// every link it renders (`/ui/s/<space>`), and the service of that space.
/// It is extracted from the request ([`FromRequestParts`]) out of the
/// [`crate::auth::Bound`] the gate resolved, so it is the same value the
/// `/mcp` door would hand the same token.
struct Scope {
    name: String,
    base: String,
    notes: NoteService,
}

/// The space of this request as the gate read it, on the request for
/// [`Scope`].
#[derive(Clone)]
struct ViewSpace(Space);

impl FromRequestParts<Ui> for Scope {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, ui: &Ui) -> Result<Self, Self::Rejection> {
        let internal = |what: &str| {
            tracing::error!("ui request: {what}");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
        };
        let bound = ui
            .binding
            .resolve(Some(&parts.extensions))
            .map_err(|_| internal("no resolved space on the request"))?;
        // the space the gate asked for this request (asked once, not again here)
        let ViewSpace(space) = parts
            .extensions
            .get::<ViewSpace>()
            .cloned()
            .ok_or_else(|| internal("the gate left no space on the request"))?;
        let name = space.name.to_string();
        Ok(Self {
            base: format!("/ui/s/{name}"),
            name,
            notes: bound.notes().clone(),
        })
    }
}

/// The `/ui` routes, with the gate in front: Basic auth (or a session cookie,
/// when `access` has a login secret) that resolves the token to its space when
/// `access` has tokens, a loopback-`Host` check when it has none. Merge it into
/// the HTTP router; it owns its full paths. Reads the system clock.
pub fn router(access: Access) -> Router {
    router_with_clock(access, Arc::new(system_clock))
}

/// [`router`] with the clock it reads given, so that a test can fix and move
/// the time.
pub(crate) fn router_with_clock(access: Access, clock: Clock) -> Router {
    let door = match &access {
        Access::Tokens {
            resolver,
            login: Some(login),
        } => Some(Door {
            login: login.clone(),
            resolver: Arc::clone(resolver),
            clock,
        }),
        _ => None,
    };
    let gate_door = door.clone();
    Router::new()
        .route("/ui/s/{space}", get(index))
        .route("/ui/s/{space}/", get(index))
        .route("/ui/s/{space}/tree/{*prefix}", get(tree))
        .route("/ui/s/{space}/note/{*path}", get(note))
        .route("/ui/s/{space}/search", get(search))
        .route("/ui/s/{space}/phone", get(phone))
        .route("/ui/login", get(login))
        // the URLs of earlier versions: the gate answers them with a
        // redirect, so these handlers are not reached
        .route("/ui", get(moved))
        .route("/ui/", get(moved))
        .route("/ui/tree/{*prefix}", get(moved))
        .route("/ui/note/{*path}", get(moved))
        .route("/ui/search", get(moved))
        .with_state(Ui {
            binding: access.binding(),
            door,
        })
        .layer(axum::middleware::from_fn(
            move |req: Request, next: Next| {
                let access = access.clone();
                let door = gate_door.clone();
                async move { gate(access, door, req, next).await }
            },
        ))
}

/// A URL without a space segment. The gate redirects it after
/// authentication; this is only the answer if a request ever got past the
/// gate unredirected.
async fn moved() -> Response {
    (
        StatusCode::NOT_FOUND,
        "moved: URLs carry a space (/ui/s/<space>/...)",
    )
        .into_response()
}

/// Which page a request asks for: one in a space, one of the old URLs, or the
/// login.
enum Target {
    /// `/ui/s/<space>...`: the segment as written in the URL (not yet
    /// checked against anything).
    Scoped(String),
    /// `/ui/login`: the one URL that is not behind a credential, because the
    /// code in its query is the credential.
    Login,
    /// `/ui`, `/ui/`, `/ui/tree/..`, `/ui/note/..`, `/ui/search`.
    Legacy,
}

impl Target {
    fn of(uri: &Uri) -> Self {
        if uri.path() == "/ui/login" {
            return Self::Login;
        }
        match uri.path().strip_prefix("/ui/s/") {
            Some(rest) => Self::Scoped(rest.split('/').next().unwrap_or_default().to_string()),
            None => Self::Legacy,
        }
    }
}

/// How a request that needs a token got in, as decided by [`enter`].
struct Entered {
    bound: Bound,
    how: Authenticated,
    /// A fresh cookie to set with the response, if the session is to be
    /// extended. Set only after the request has passed every check.
    reissue: Option<IssuedSession>,
}

/// Credentials of a request to an access with tokens, in the order the module
/// doc gives: **an `Authorization` header decides alone** (Basic, or nothing
/// if it is not a listed token's); without one, a session cookie, if the
/// access has a login ([`Door`]). `None` is a refusal whatever the reason; the
/// reason is only logged. The token of a cookie must still be in the table.
fn enter(resolver: &Resolver, door: Option<&Door>, headers: &HeaderMap) -> Option<Entered> {
    if headers.contains_key(header::AUTHORIZATION) {
        let d = digest(&basic_token(headers)?);
        let bound = resolver.resolve_digest(&d)?.clone();
        return Some(Entered {
            bound,
            how: Authenticated::Basic { digest: d },
            reissue: None,
        });
    }
    let door = door?;
    let now = (door.clock)();
    // a browser can send several cookies of this name (one per matching
    // path, or one a sibling domain set): the first that passes is used, so
    // a stale or planted one ahead of it does not lock the phone out
    let (session, bound) = cookie_values(headers, SESSION_COOKIE).find_map(|cookie| {
        let session = match door.login.verify_session(cookie, now) {
            Ok(session) => session,
            Err(reason) => {
                tracing::debug!(%reason, "ui request: the session cookie was refused");
                return None;
            }
        };
        let Some(bound) = resolver.resolve_digest(&session.digest) else {
            tracing::debug!("ui request: the session names a token that is no longer listed");
            return None;
        };
        Some((session, bound))
    })?;
    Some(Entered {
        bound: bound.clone(),
        how: Authenticated::Session {
            digest: session.digest,
            started_at: session.started_at,
        },
        reissue: match session.renewal {
            Renewal::Keep => None,
            Renewal::Reissue(issued) => Some(issued),
        },
    })
}

/// Every value of the cookie called `name`, in the order of the `Cookie`
/// header(s).
fn cookie_values<'a>(headers: &'a HeaderMap, name: &'a str) -> impl Iterator<Item = &'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        // `to_str` fails on bytes outside visible ASCII. Every cookie this
        // view sets is hex and `.`, so such a header line holds none of ours:
        // it is skipped like a cookie that is not there (the request gets the
        // same 401), and does not hide the other `Cookie` lines.
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(move |(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// The one door of the view. In order: (0) `/ui/login` goes to its handler
/// without credentials when the access has a login, and is `404` when it has
/// none; (1) without tokens, only a loopback `Host`; with tokens, a Basic
/// password or a session cookie ([`enter`]) that resolves to a
/// [`crate::auth::Bound`] (else `401`); (2) an old URL is redirected to the
/// same page in that space; (3) the URL's space must be the space of the token
/// (else the same `401` as a bad token, so that nothing says whether the space
/// exists), and the resolved value goes on the request for the handlers,
/// together with how the request got in ([`Authenticated`]). Only a request
/// that passed (3) gets a fresh cookie when its session is extended.
async fn gate(access: Access, door: Option<Door>, mut req: Request, next: Next) -> Response {
    let target = Target::of(req.uri());
    if matches!(target, Target::Login) {
        // the code in the query is the credential; the handler checks it
        return match door {
            Some(_) => next.run(req).await,
            None => (StatusCode::NOT_FOUND, "not found").into_response(),
        };
    }
    let (bound, entered) = match &access {
        Access::Open(bound) => {
            if !host_is_loopback(&req) {
                return (StatusCode::FORBIDDEN, "forbidden: host not allowed").into_response();
            }
            (bound.clone(), None)
        }
        Access::Tokens { resolver, .. } => match enter(resolver, door.as_ref(), req.headers()) {
            Some(entered) => (entered.bound.clone(), Some(entered)),
            None => return unauthorized(&target),
        },
    };
    // The space is asked here, once per request, and left on the request: a
    // space that is held (a database's) costs nothing, one on another notelet
    // costs one round trip (see `CurrentSpace::Remote`), and it stays true
    // when that notelet is restarted with the token in another space.
    let space = match bound.space().get().await {
        Ok(space) => space,
        Err(e) => {
            tracing::error!(error = %e.chain(), "ui request: the space of the view could not be read");
            return (StatusCode::BAD_GATEWAY, "the store did not answer").into_response();
        }
    };
    let name = space.name.to_string();
    match &target {
        Target::Legacy if matches!(*req.method(), Method::GET | Method::HEAD) => {
            moved_to(req.uri(), &name)
        }
        // not a read: the router answers it (the view has no write route)
        Target::Legacy => next.run(req).await,
        Target::Scoped(seg) if *seg == name => {
            req.extensions_mut().insert(ViewSpace(space));
            req.extensions_mut().insert(bound);
            let mut reissue = None;
            if let Some(entered) = entered {
                req.extensions_mut().insert(entered.how);
                reissue = entered.reissue;
            }
            let mut response = next.run(req).await;
            // a handler's refusal (`/phone` asked by a session) is a 401 like
            // any other, so it carries no `Set-Cookie` either
            if let Some(issued) = reissue.filter(|_| response.status() != StatusCode::UNAUTHORIZED)
            {
                extend_session(&mut response, &format!("/ui/s/{name}"), &issued);
            }
            response
        }
        // a space the token does not reach, or none at all: as a bad token
        Target::Scoped(_) if access.is_authenticated() => unauthorized(&target),
        // no credential here, so nothing to keep secret
        Target::Scoped(_) => (StatusCode::NOT_FOUND, "no such space").into_response(),
        // answered before anything was resolved
        Target::Login => unauthorized(&target),
    }
}

/// The `Set-Cookie` of a session: `__Secure-notelet-ui`, limited to the space
/// of `base` (`/ui/s/<space>`), `HttpOnly` (no script reads it), `Secure`
/// (https only), `SameSite=Lax` (sent when a link from another site brings the
/// browser here, not on a form post from there; see the module doc) and a
/// `Max-Age`. The one place these attributes are written.
///
/// `Err` when the text is not a valid header value. It cannot be for a value
/// the codec made and a space name, so it is a bug if it happens: `/ui/login`
/// answers it with `500` (no cookie, no redirect), and an extension
/// ([`extend_session`]) logs it and sends the response without a `Set-Cookie`.
fn session_cookie(base: &str, issued: &IssuedSession) -> Result<HeaderValue, InvalidHeaderValue> {
    HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}={}; Path={base}; Max-Age={}; HttpOnly; Secure; SameSite=Lax",
        issued.value,
        issued.max_age.as_secs()
    ))
}

/// Add the `Set-Cookie` of an extended session to `response`. If the cookie
/// cannot be made the response goes out as it is (the session simply is not
/// extended this time) and the failure is logged.
fn extend_session(response: &mut Response, base: &str, issued: &IssuedSession) {
    match session_cookie(base, issued) {
        Ok(cookie) => {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
        Err(e) => tracing::error!(error = %e, "ui request: the session cookie could not be made"),
    }
}

/// `Referrer-Policy: no-referrer` and `Cache-Control: no-store` on the answer
/// to `/ui/login`, whatever it is: the URL carries a login code, which must
/// not be passed on in a `Referer` or kept by a cache.
fn no_leak(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `303 See Other` to the same page in `space`, query string kept. `uri` is
/// an old URL (no space segment).
fn moved_to(uri: &Uri, space: &str) -> Response {
    let rest = match uri.path().strip_prefix("/ui").unwrap_or_default() {
        "" => "/",
        rest => rest,
    };
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    Redirect::to(&format!("/ui/s/{space}{rest}{query}")).into_response()
}

/// `401` with the Basic challenge. The realm names the space the URL asks
/// for, so a browser keeps the credentials of one space apart from another's;
/// it is built from the URL alone (and only when it is a well-formed space
/// name), never from whether the space exists.
fn unauthorized(target: &Target) -> Response {
    let realm = match target {
        Target::Scoped(seg) if SpaceName::parse(seg).is_ok() => format!("notelet/{seg}"),
        _ => "notelet".to_string(),
    };
    let challenge = format!(r#"Basic realm="{realm}", charset="UTF-8""#);
    match HeaderValue::from_str(&challenge) {
        Ok(challenge) => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, challenge)],
            "authentication required",
        )
            .into_response(),
        // the realm is `[a-z0-9/-]` by construction; this cannot happen
        Err(_) => (StatusCode::UNAUTHORIZED, "authentication required").into_response(),
    }
}

/// Whether the request's `Host` (or, when there is no `Host` header as with
/// HTTP/2, the request URI's authority) is loopback.
pub(crate) fn host_is_loopback(req: &Request) -> bool {
    let host = match req.headers().get(header::HOST) {
        Some(v) => v.to_str().ok(),
        None => req.uri().authority().map(|a| a.as_str()),
    };
    host.is_some_and(loopback_host)
}

/// `true` when a `Host` value names this machine: `localhost`, `127.0.0.1`
/// or `::1` (bare or as `[::1]`), with or without a numeric `:port`.
/// Matching is case-insensitive, as rmcp's `allowed_hosts` check is (it
/// lowercases before comparing), so `LOCALHOST:8080` is accepted. Anything
/// else, including other `127.0.0.0/8` addresses, a malformed port or
/// trailing junk, is rejected.
pub(crate) fn loopback_host(value: &str) -> bool {
    fn port_ok(p: &str) -> bool {
        !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit())
    }
    if let Some(rest) = value.strip_prefix('[') {
        // brackets are only for an IPv6 literal
        let Some((inner, after)) = rest.split_once(']') else {
            return false;
        };
        let port_fine = after.is_empty() || after.strip_prefix(':').is_some_and(port_ok);
        return port_fine && inner == "::1";
    }
    let host = if value == "::1" {
        value
    } else {
        match value.split_once(':') {
            None => value,
            Some((h, p)) if port_ok(p) => h,
            Some(_) => return false,
        }
    };
    ["localhost", "127.0.0.1", "::1"]
        .iter()
        .any(|ok| host.eq_ignore_ascii_case(ok))
}

// --- handlers ---------------------------------------------------------------

/// `Host` of the request (or the URI's authority when there is no header), if
/// it is a plain `host[:port]` made of characters a hostname or address has.
/// It goes into the URL of the QR code, so nothing else is accepted.
fn request_host(req: &Request) -> Option<String> {
    let host = match req.headers().get(header::HOST) {
        Some(v) => v.to_str().ok(),
        None => req.uri().authority().map(|a| a.as_str()),
    }?;
    let plain = !host.is_empty()
        && host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    plain.then(|| host.to_string())
}

/// `/ui/s/<space>/phone`: a login code for the token this request came in
/// with, as a QR code and as text. Only for Basic: a session must not be able
/// to make a new login (and with it a new `started_at`). `404` when the
/// access has no login secret.
async fn phone(State(ui): State<Ui>, scope: Scope, req: Request) -> Response {
    let Some(door) = &ui.door else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    // a request with no `Authenticated` has no credential (the gate sets one
    // for every request of an access with tokens): refused like any other
    let Some(how) = req.extensions().get::<Authenticated>() else {
        return unauthorized(&Target::Scoped(scope.name.clone()));
    };
    match how {
        Authenticated::Basic { .. } => {}
        Authenticated::Session { started_at, .. } => {
            tracing::debug!(
                started_at = started_at.as_secs(),
                "ui request: a session asked for a login code"
            );
            return unauthorized(&Target::Scoped(scope.name.clone()));
        }
    }
    let Some(host) = request_host(&req) else {
        return (StatusCode::BAD_REQUEST, "the request has no usable Host").into_response();
    };
    let code = door.login.issue_code(how.digest(), (door.clock)());
    let url = format!("https://{host}/ui/login?code={}", query_value(&code));
    phone_page(&scope, &url, qr_svg(&url))
}

/// The page of [`phone`]. When the QR code could not be made the page is
/// `500` (with `Cache-Control: no-store`, as every page): it says nothing
/// about scanning and does not show the URL, because an operator who sees an
/// error should fix it, not copy a code by hand.
fn phone_page(scope: &Scope, url: &str, qr: Result<String, QrError>) -> Response {
    let svg = match qr {
        Ok(svg) => svg,
        Err(e) => {
            tracing::error!(error = %e, "ui request: the QR code could not be made");
            let body = format!(
                "<p>{}</p><h1>500</h1><p>internal error</p>",
                home_link(scope)
            );
            let mut response = page(scope, "error", &body);
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            return response;
        }
    };
    let body = format!(
        r#"{home}<h1>Sign in on a phone · {space}</h1><p>Scan this code with the phone. It signs the phone in to this space, and stops working after a few minutes: reload this page for a new one.</p><div class="qr">{svg}</div><p class="meta">or open this address on the phone:</p><p><code class="ref">{url}</code></p>"#,
        home = home_link(scope),
        space = escape(&scope.name),
        url = escape(url),
    );
    page(scope, "phone", &body)
}

#[derive(Debug, Default, Deserialize)]
struct LoginQuery {
    code: Option<String>,
}

/// `/ui/login?code=`: the code in exchange for a session cookie. Every answer
/// carries [`no_leak`]'s headers.
async fn login(State(ui): State<Ui>, query: Result<Query<LoginQuery>, QueryRejection>) -> Response {
    no_leak(exchange_code(&ui, query).await)
}

async fn exchange_code(ui: &Ui, query: Result<Query<LoginQuery>, QueryRejection>) -> Response {
    let Some(door) = &ui.door else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let Some(code) = query.ok().and_then(|Query(q)| q.code) else {
        return unauthorized(&Target::Login);
    };
    let now = (door.clock)();
    let verified = match door.login.verify_code(&code, now) {
        Ok(verified) => verified,
        Err(reason) => {
            tracing::debug!(%reason, "ui login: the code was refused");
            return unauthorized(&Target::Login);
        }
    };
    let Some(bound) = door.resolver.resolve_digest(&verified.digest) else {
        tracing::debug!("ui login: the code names a token that is no longer listed");
        return unauthorized(&Target::Login);
    };
    let space = match bound.space().get().await {
        Ok(space) => space,
        Err(e) => {
            tracing::error!(error = %e.chain(), "ui login: the space could not be read");
            return (StatusCode::BAD_GATEWAY, "the store did not answer").into_response();
        }
    };
    let base = format!("/ui/s/{}", space.name);
    let issued = door.login.start_session(&verified.digest, now);
    signed_in(&base, &issued)
}

/// The answer to a good code: `303 See Other` to `<base>/` with the session
/// cookie. If the cookie cannot be made there is no redirect to a page that
/// would ask for a password: it is `500` and nothing is set.
fn signed_in(base: &str, issued: &IssuedSession) -> Response {
    match session_cookie(base, issued) {
        Ok(cookie) => {
            let mut response = Redirect::to(&format!("{base}/")).into_response();
            response.headers_mut().append(header::SET_COOKIE, cookie);
            response
        }
        Err(e) => {
            tracing::error!(error = %e, "ui login: the session cookie could not be made");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
        }
    }
}

async fn index(scope: Scope) -> Response {
    let scan = match children(&scope.notes, "").await {
        Ok(s) => s,
        Err(e) => return error_page(&scope, e),
    };
    let mut prefixes: BTreeSet<String> = CONVENTIONAL.iter().map(|p| p.to_string()).collect();
    prefixes.extend(scan.prefixes);
    let mut body = format!("<h1>notelet · {}</h1>", escape(&scope.name));
    body.push_str(&search_form(&scope, "", ""));
    body.push_str("<h2>Prefixes</h2><ul>");
    for p in &prefixes {
        body.push_str(&format!(
            r#"<li><a href="{base}/tree/{0}">{0}</a></li>"#,
            escape(p),
            base = scope.base,
        ));
    }
    body.push_str("</ul>");
    if !scan.notes.is_empty() {
        body.push_str("<h2>Top-level notes</h2><ul>");
        for n in &scan.notes {
            body.push_str(&format!(
                r#"<li><a href="{base}/note/{0}">{0}</a></li>"#,
                escape(n),
                base = scope.base,
            ));
        }
        body.push_str("</ul>");
    }
    if scan.truncated {
        body.push_str(TRUNCATED);
    }
    page(&scope, "notelet", &body)
}

#[derive(Debug, Default, Deserialize)]
struct TreeQuery {
    cursor: Option<String>,
}

async fn tree(
    scope: Scope,
    Path((_space, prefix)): Path<(String, String)>,
    Query(q): Query<TreeQuery>,
) -> Response {
    let cursor = q.cursor.filter(|c| !c.is_empty());
    // The tree has its own "Below" listing and wants no hint: Skip builds no
    // probe, so a local store runs no lookup. Over a remote store the remote
    // may still look; its answer is ignored.
    let listing = match scope
        .notes
        .list(Some(&prefix), &[], Some(PAGE), cursor, ListHint::Skip)
        .await
    {
        Ok(l) => l.into_parts().0,
        Err(e) => return error_page(&scope, e),
    };
    let scan = match children(&scope.notes, &prefix).await {
        Ok(s) => s,
        Err(e) => return error_page(&scope, e),
    };
    let mut body = format!("{}<h1>{}</h1>", crumbs(&scope, &prefix), escape(&prefix));
    body.push_str(&search_form(&scope, "", &prefix));
    if !scan.prefixes.is_empty() {
        body.push_str("<h2>Below</h2><ul>");
        for p in &scan.prefixes {
            body.push_str(&format!(
                r#"<li><a href="{base}/tree/{0}">{0}</a></li>"#,
                escape(p),
                base = scope.base,
            ));
        }
        body.push_str("</ul>");
        if scan.truncated {
            body.push_str(TRUNCATED);
        }
    }
    if listing.items.is_empty() {
        body.push_str("<p>No notes under this prefix.</p>");
    } else {
        body.push_str(
            r#"<table><thead><tr><th>path</th><th class="n">bytes</th><th>updated_at</th></tr></thead><tbody>"#,
        );
        for m in &listing.items {
            body.push_str(&format!(
                r#"<tr><td><a href="{base}/note/{0}">{0}</a></td><td class="n">{1}</td><td>{2}</td></tr>"#,
                escape(m.path.as_str()),
                m.size,
                m.updated_at.format("%Y-%m-%d %H:%M:%S UTC"),
                base = scope.base,
            ));
        }
        body.push_str("</tbody></table>");
    }
    if let Some(next) = &listing.next_cursor {
        body.push_str(&format!(
            r#"<p><a href="{}/tree/{}?cursor={}">next</a></p>"#,
            scope.base,
            escape(&prefix),
            escape(&query_value(next)),
        ));
    }
    page(&scope, &prefix, &body)
}

async fn note(scope: Scope, Path((_space, path)): Path<(String, String)>) -> Response {
    let n = match scope.notes.get(&path).await {
        Ok(n) => n,
        Err(e) => return error_page(&scope, e),
    };
    let path = n.path.as_str();
    let body = format!(
        r#"{crumbs}<h1>{path}</h1><p class="meta">version {version} · {updated} · {size} bytes · by {by}</p><p class="meta"><code class="ref">{whole}</code></p><article>{html}</article>"#,
        crumbs = crumbs(&scope, path),
        path = escape(path),
        version = n.version,
        updated = n.updated_at.format("%Y-%m-%d %H:%M:%S UTC"),
        size = n.body.len(),
        by = escape(&n.updated_by),
        whole = escape(&note_ref(path, n.version)),
        html = if is_markdown_path(path) {
            note_markdown(&n.body, path, n.version)
        } else {
            note_code(&n.body, path)
        },
    );
    page(&scope, path, &body)
}

#[derive(Debug, Default, Deserialize)]
struct SearchQuery {
    q: Option<String>,
    prefix: Option<String>,
    cursor: Option<String>,
}

async fn search(scope: Scope, Query(sq): Query<SearchQuery>) -> Response {
    let text = sq.q.unwrap_or_default();
    let prefix = sq
        .prefix
        .unwrap_or_default()
        .trim_start_matches('/')
        .to_string();
    let q = text.trim();
    if q.is_empty() {
        if prefix.is_empty() {
            let mut body = format!("{}<h1>Search</h1>", home_link(&scope));
            body.push_str(&search_form(&scope, &text, &prefix));
            return page(&scope, "search", &body);
        }
        if let Err(e) = validate_prefix(&prefix) {
            return error_page(&scope, e);
        }
        return Redirect::to(&format!("{}/tree/{prefix}", scope.base)).into_response();
    }
    let cursor = sq.cursor.filter(|c| !c.is_empty());
    let mut body = format!("{}<h1>Search</h1>", home_link(&scope));
    body.push_str(&search_form(&scope, q, &prefix));
    let mut shown = false;
    if cursor.is_none() {
        let (starts, contains, truncated) = match path_matches(&scope.notes, &prefix, q).await {
            Ok(m) => m,
            Err(e) => return error_page(&scope, e),
        };
        for (title, rows) in [("Prefix match", &starts), ("Path match", &contains)] {
            if rows.is_empty() {
                continue;
            }
            shown = true;
            body.push_str(&format!("<h2>{title}</h2><ul>"));
            for cut in rows {
                let kind = if cut.ends_with('/') { "tree" } else { "note" };
                body.push_str(&format!(
                    r#"<li><a href="{base}/{kind}/{0}">{0}</a></li>"#,
                    escape(cut),
                    base = scope.base,
                ));
            }
            body.push_str("</ul>");
        }
        if truncated {
            body.push_str(TRUNCATED);
        }
    }
    let hits = match scope
        .notes
        .search(q, Some(&prefix), Some(PAGE), cursor)
        .await
    {
        Ok(h) => h,
        Err(e) => return error_page(&scope, e),
    };
    if !hits.items.is_empty() {
        shown = true;
        body.push_str(r#"<h2>Notes</h2><ul class="hits">"#);
        for h in &hits.items {
            body.push_str(&format!(
                r#"<li><a href="{base}/note/{0}">{0}</a> <span class="meta">{1}</span><pre>{2}</pre></li>"#,
                escape(h.path.as_str()),
                h.updated_at.format("%Y-%m-%d %H:%M:%S UTC"),
                escape(&h.snippet),
                base = scope.base,
            ));
        }
        body.push_str("</ul>");
    }
    if !shown {
        body.push_str("<p>No match.</p>");
    }
    if let Some(next) = &hits.next_cursor {
        body.push_str(&format!(
            r#"<p><a href="{}/search?q={}&amp;prefix={}&amp;cursor={}">next</a></p>"#,
            scope.base,
            escape(&query_value(q)),
            escape(&query_value(&prefix)),
            escape(&query_value(next)),
        ));
    }
    page(&scope, "search", &body)
}

// --- helpers ----------------------------------------------------------------

const TRUNCATED: &str =
    r#"<p class="meta">Only the first paths were scanned; this list may be incomplete.</p>"#;

/// What sits directly below `prefix`: deeper prefixes (ending in `/`) and
/// notes at this level.
struct Children {
    prefixes: BTreeSet<String>,
    notes: Vec<String>,
    truncated: bool,
}

/// Scan up to [`SCAN_PAGES`] pages of `list(prefix)` and group the paths by
/// their next segment. Grouping is done here rather than by cursor tricks
/// because the store's ordering follows the database collation.
async fn children(svc: &NoteService, prefix: &str) -> Result<Children, CoreError> {
    let mut out = Children {
        prefixes: BTreeSet::new(),
        notes: Vec::new(),
        truncated: false,
    };
    let mut cursor = None;
    for _ in 0..SCAN_PAGES {
        let page = svc
            .list(Some(prefix), &[], Some(1000), cursor, ListHint::Skip)
            .await?
            .into_parts()
            .0;
        for m in &page.items {
            let rest = &m.path.as_str()[prefix.len()..];
            match rest.find('/') {
                Some(i) => {
                    out.prefixes.insert(format!("{prefix}{}", &rest[..=i]));
                }
                None => out.notes.push(m.path.as_str().to_string()),
            }
        }
        match page.next_cursor {
            Some(c) => cursor = Some(c),
            None => return Ok(out),
        }
    }
    out.truncated = true;
    Ok(out)
}

/// The minimal match of `q` in `path`: `path` cut at the end of the segment
/// that holds the end of the first (ASCII case-insensitive) occurrence of
/// `q`, keeping the trailing `/` when the cut is not the whole path. `None`
/// when `q` does not occur. Paths are ASCII, so byte offsets agree between
/// the path and its lowercase form.
fn minimal_match(path: &str, q: &str) -> Option<(String, bool)> {
    let lower = path.to_ascii_lowercase();
    let at = lower.find(&q.to_ascii_lowercase())?;
    let last = at + q.len() - 1;
    let end = match path[last..].find('/') {
        Some(i) => last + i + 1,
        None => path.len(),
    };
    Some((path[..end].to_string(), at == 0))
}

/// Scan up to [`SCAN_PAGES`] pages of `list(prefix)` and return the minimal
/// matches of `q` that start the part of a path after `prefix`, those that only occur inside one, and
/// whether the scan stopped early.
async fn path_matches(
    svc: &NoteService,
    prefix: &str,
    q: &str,
) -> Result<(BTreeSet<String>, BTreeSet<String>, bool), CoreError> {
    let mut starts = BTreeSet::new();
    let mut contains = BTreeSet::new();
    let mut cursor = None;
    for _ in 0..SCAN_PAGES {
        let page = svc
            .list(Some(prefix), &[], Some(1000), cursor, ListHint::Skip)
            .await?
            .into_parts()
            .0;
        for m in &page.items {
            let rest = m
                .path
                .as_str()
                .strip_prefix(prefix)
                .unwrap_or(m.path.as_str());
            let head = &m.path.as_str()[..m.path.as_str().len() - rest.len()];
            match minimal_match(rest, q) {
                Some((cut, true)) => {
                    starts.insert(format!("{head}{cut}"));
                }
                Some((cut, false)) => {
                    contains.insert(format!("{head}{cut}"));
                }
                None => {}
            }
        }
        match page.next_cursor {
            Some(c) => cursor = Some(c),
            None => return Ok((starts, contains, false)),
        }
    }
    Ok((starts, contains, true))
}

/// The link to the top of the space: `notelet · <space>`.
fn home_link(scope: &Scope) -> String {
    format!(
        r#"<a href="{}/">notelet · {}</a>"#,
        scope.base,
        escape(&scope.name)
    )
}

/// Links to the top of the space and to every `/`-terminated ancestor of
/// `path`. Each link shows only its own segment (`notelet · alpha / tasks /
/// x`), the href is the full prefix, inside the space.
fn crumbs(scope: &Scope, path: &str) -> String {
    let mut out = format!("<nav>{}", home_link(scope));
    let mut end = 0;
    while let Some(i) = path[end..].find('/') {
        let start = end;
        end += i + 1;
        if end == path.len() {
            break;
        }
        let href = escape(&path[..end]);
        let label = escape(&path[start..end - 1]);
        out.push_str(&format!(
            r#" / <a href="{}/tree/{href}">{label}</a>"#,
            scope.base
        ));
    }
    out.push_str("</nav>");
    out
}

fn search_form(scope: &Scope, q: &str, prefix: &str) -> String {
    format!(
        r#"<form action="{}/search" method="get"><input type="search" name="q" value="{}" placeholder="search paths and bodies"> <input type="text" name="prefix" value="{}" placeholder="prefix"> <button type="submit">search</button></form>"#,
        scope.base,
        escape(q),
        escape(prefix),
    )
}

fn error_page(scope: &Scope, e: CoreError) -> Response {
    let (status, msg) = match &e {
        CoreError::NotFound(_) => (StatusCode::NOT_FOUND, e.to_string()),
        CoreError::InvalidPath(_) | CoreError::InvalidFilter(_) | CoreError::InvalidTail(_) => {
            (StatusCode::BAD_REQUEST, e.to_string())
        }
        _ => {
            tracing::error!(error = %e.chain(), "ui request failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
        }
    };
    let body = format!(
        r#"<p>{}</p><h1>{}</h1><p>{}</p>"#,
        home_link(scope),
        status.as_u16(),
        escape(&msg)
    );
    let mut r = page(scope, "error", &body);
    *r.status_mut() = status;
    r
}

const CSS: &str = "body{font:15px/1.55 system-ui,sans-serif;max-width:60rem;margin:0 auto;padding:1rem;color:#1d1d1f;background:#fff}\
a{color:#0b57d0}nav{margin-bottom:.5rem}nav,.meta{color:#666;font-size:.9em}\
table{border-collapse:collapse;width:100%}td,th{padding:.25rem .5rem;border-bottom:1px solid #ddd;text-align:left}.n{text-align:right}\
pre{background:#f5f5f5;padding:.5rem;overflow-x:auto;white-space:pre-wrap}code{background:#f5f5f5}.ref{-webkit-user-select:all;user-select:all;font-size:.8rem;font-weight:normal}a.anchor{text-decoration:none;font-size:.8em}\
article{border-top:1px solid #ddd;padding-top:.5rem}ul.hits{list-style:none;padding:0}form{margin:.5rem 0}\
.qr svg{width:16rem;max-width:100%;height:auto;background:#fff}\
pre.code{counter-reset:ln;white-space:pre}pre.code span{counter-increment:ln}pre.code span::before{content:counter(ln);display:inline-block;width:3em;margin-right:1em;text-align:right;color:#888;-webkit-user-select:none;user-select:none}\
@media (prefers-color-scheme:dark){body{color:#e6e6e6;background:#151515}a{color:#8ab4f8}pre,code{background:#222}td,th,article{border-color:#333}}";

/// Wrap a fragment in a page. `title` is escaped here; the space's name is
/// in the tab title as well as in the heading.
fn page(scope: &Scope, title: &str, body: &str) -> Response {
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><title>{} · notelet · {}</title><style>{CSS}</style></head><body>{body}</body></html>"#,
        escape(title),
        escape(&scope.name),
    );
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(
                    "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
                ),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        html,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::auth::{digest, testing, Actor, Bound, CurrentSpace, Resolver, TokenTable};
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use notelet_core::{MemoryNoteRepo, MemorySpaces, Space, SpaceId, SpaceService};
    use tower::ServiceExt;

    // "anyone:secret" and "anyone:wrong"
    const GOOD: &str = "Basic YW55b25lOnNlY3JldA==";
    const BAD: &str = "Basic YW55b25lOndyb25n";

    /// The view of one space `alpha` over `svc`, with no tokens (a loopback
    /// `serve` without tokens).
    fn open_router(svc: Arc<NoteService>) -> Router {
        let bound = Bound::new(
            CurrentSpace::Known(Space {
                id: SpaceId::new(1),
                name: SpaceName::parse("alpha").unwrap(),
            }),
            Actor::new("t"),
            (*svc).clone(),
        );
        router(Access::Open(bound))
    }

    /// `alpha`, with two notes, behind one token (`secret`) or none.
    async fn app(token: Option<&str>) -> Router {
        let bound = testing::bound("alpha", "tester");
        let svc = bound.notes().clone();
        svc.put("n/a.md", "# Title\n\nsome **bold** needle\n", None, "t")
            .await
            .unwrap();
        svc.put("projects/x/b.md", "other", None, "t")
            .await
            .unwrap();
        match token {
            Some(t) => router(Access::Tokens {
                resolver: Arc::new(Resolver::from_bound([(digest(t), bound)])),
                login: None,
            }),
            None => router(Access::Open(bound)),
        }
    }

    /// One request, as the page of the *old* URL scheme was addressed: a
    /// `/ui/...` URI is sent as `/ui/s/alpha/...` and the `/ui/s/alpha/`
    /// the page links to is read back as `/ui/`, so the assertions about a
    /// page's content do not repeat the space. What the space segment itself
    /// does is tested with [`call_raw`].
    async fn call(app: Router, uri: &str, auth: Option<&str>) -> (StatusCode, String, Response) {
        let uri = uri.replacen("/ui", "/ui/s/alpha", 1);
        let (status, text, resp) = call_raw(app, &uri, auth).await;
        (status, text.replace("/ui/s/alpha/", "/ui/"), resp)
    }

    /// One request exactly as given.
    async fn call_raw(
        app: Router,
        uri: &str,
        auth: Option<&str>,
    ) -> (StatusCode, String, Response) {
        let mut req = HttpRequest::builder()
            .uri(uri)
            .header(header::HOST, "localhost:8490");
        if let Some(a) = auth {
            req = req.header(header::AUTHORIZATION, a);
        }
        let resp = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        let (parts, body) = resp.into_parts();
        let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        (status, text, Response::from_parts(parts, Body::empty()))
    }

    fn realm(r: &Response) -> String {
        r.headers()[header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn note_requires_basic_with_the_token() {
        let (s, _, r) = call(app(Some("secret")).await, "/ui/note/n/a.md", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert!(r.headers()[header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap()
            .starts_with(r#"Basic realm="notelet/alpha""#));

        let (s, _, _) = call(app(Some("secret")).await, "/ui/note/n/a.md", Some(BAD)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);

        let (s, body, r) = call(app(Some("secret")).await, "/ui/note/n/a.md", Some(GOOD)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains(r#"<h1 id="title">Title "#), "{body}");
        assert!(body.contains("<strong>bold</strong>"), "{body}");
        assert!(body.contains("version 1"), "{body}");
        assert!(r.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("default-src 'none'"));
    }

    #[tokio::test]
    async fn tree_lists_paths_and_child_prefixes() {
        let (s, body, _) = call(app(Some("secret")).await, "/ui/tree/n/", Some(GOOD)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains(r#"href="/ui/note/n/a.md""#), "{body}");

        let (_, body, _) = call(app(None).await, "/ui/tree/projects/", None).await;
        assert!(body.contains(r#"href="/ui/tree/projects/x/""#), "{body}");
        assert!(body.contains("projects/x/b.md"), "{body}");
    }

    #[tokio::test]
    async fn search_shows_hits_and_empty_query_shows_form() {
        let (s, body, _) = call(app(Some("secret")).await, "/ui/search?q=NEEDLE", Some(GOOD)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains(r#"href="/ui/note/n/a.md""#), "{body}");
        assert!(body.contains("needle"), "{body}");

        let (s, body, _) = call(app(Some("secret")).await, "/ui/search?q=", Some(GOOD)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains(r#"action="/ui/search""#), "{body}");
        assert!(!body.contains("/ui/note/"), "{body}");
    }

    #[tokio::test]
    async fn index_lists_conventional_and_existing_prefixes() {
        let (s, body, _) = call(app(None).await, "/ui/", None).await;
        assert_eq!(s, StatusCode::OK);
        for p in ["projects/", "tasks/", "lists/", "n/"] {
            assert!(
                body.contains(&format!(r#"href="/ui/tree/{p}""#)),
                "{p}: {body}"
            );
        }
    }

    #[tokio::test]
    async fn open_without_token_and_missing_note_is_404() {
        let (s, _, _) = call(app(None).await, "/ui/note/n/a.md", None).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, _) = call(app(None).await, "/ui/note/n/missing.md", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn unknown_methods_are_not_routes() {
        let req = HttpRequest::builder()
            .method("POST")
            .uri("/ui/s/alpha/note/n/a.md")
            .header(header::HOST, "localhost")
            .body(Body::empty())
            .unwrap();
        let resp = app(None).await.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    async fn with_host(app: Router, host: Option<&str>) -> StatusCode {
        let mut req = HttpRequest::builder().uri("/ui/s/alpha/");
        if let Some(h) = host {
            req = req.header(header::HOST, h);
        }
        app.oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[test]
    fn loopback_host_accepts_only_this_machine() {
        for ok in [
            "localhost",
            "localhost:8080",
            "LOCALHOST",
            "LocalHost:1",
            "127.0.0.1",
            "127.0.0.1:8490",
            "[::1]",
            "[::1]:8490",
            "::1",
        ] {
            assert!(loopback_host(ok), "{ok}");
        }
        for bad in [
            "",
            "evil.example",
            "evil.example:8080",
            "localhost.example",
            "example.localhost",
            "127.0.0.2",
            "0.0.0.0",
            "localhost:",
            "localhost:80x",
            "localhost:8080:1",
            "[::1",
            "[::1]x",
            "[::1]:",
            "[::2]:8490",
            "::1:8490",
            "[localhost]",
            "[127.0.0.1]",
        ] {
            assert!(!loopback_host(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn without_token_only_loopback_host_is_served() {
        assert_eq!(
            with_host(app(None).await, Some("localhost:8080")).await,
            StatusCode::OK
        );
        assert_eq!(
            with_host(app(None).await, Some("[::1]:8490")).await,
            StatusCode::OK
        );
        assert_eq!(
            with_host(app(None).await, Some("evil.example")).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            with_host(app(None).await, None).await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn with_token_host_is_not_checked() {
        let req = HttpRequest::builder()
            .uri("/ui/s/alpha/")
            .header(header::HOST, "notes.example.com")
            .header(header::AUTHORIZATION, GOOD)
            .body(Body::empty())
            .unwrap();
        let resp = app(Some("secret")).await.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn pages_are_not_cached() {
        for uri in ["/ui/", "/ui/note/n/a.md", "/ui/note/n/missing.md"] {
            let (_, _, r) = call(app(None).await, uri, None).await;
            assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store", "{uri}");
        }
    }

    #[tokio::test]
    async fn raw_html_in_a_note_is_shown_escaped() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        svc.put(
            "n/x.md",
            "before\n\n<script>alert(1)</script>\n\ninline <script>alert(2)</script> end\n",
            None,
            "t",
        )
        .await
        .unwrap();
        let (s, body, _) = call(open_router(svc), "/ui/note/n/x.md", None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("&lt;script&gt;alert(1)"), "{body}");
        assert!(body.contains("&lt;script&gt;alert(2)"), "{body}");
        assert!(!body.contains("<script"), "{body}");
    }

    #[tokio::test]
    async fn non_markdown_note_is_shown_as_code() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        svc.put("n/s.sh", "# not a heading\necho <b>\n", None, "t")
            .await
            .unwrap();
        let (s, body, _) = call(open_router(svc), "/ui/note/n/s.sh", None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains(r#"<pre class="code">"#), "{body}");
        assert!(
            body.contains(r#"<span id="L2">echo &lt;b&gt;</span>"#),
            "{body}"
        );
        assert!(!body.contains("<h1>not a heading"), "{body}");
    }

    #[tokio::test]
    async fn note_page_shows_references_with_the_version() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        svc.put("n/r.md", "# A\none\n## B\ntwo\n", None, "t")
            .await
            .unwrap();
        svc.put("n/r.md", "# A\none\n## B\ntwo\nthree\n", Some(1), "t")
            .await
            .unwrap();
        let (s, body, r) = call(open_router(svc), "/ui/note/n/r.md", None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            body.contains(r#"<code class="ref">notelet:n/r.md@v2</code>"#),
            "{body}"
        );
        assert!(
            body.contains(r###"<code class="ref">notelet:n/r.md@v2#L1-L5 "# A"</code>"###),
            "{body}"
        );
        assert!(
            body.contains(r###"<code class="ref">notelet:n/r.md@v2#L3-L5 "## B"</code>"###),
            "{body}"
        );
        assert!(body.contains("user-select:all"), "{body}");
        assert!(!body.contains("<script"), "{body}");
        assert_eq!(
            r.headers()[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
        );
    }

    #[tokio::test]
    async fn heading_with_raw_html_stays_escaped() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        svc.put("n/h.md", "## <script>alert(1)</script> \"q\"\n", None, "t")
            .await
            .unwrap();
        let (_, body, _) = call(open_router(svc), "/ui/note/n/h.md", None).await;
        assert!(body.contains("&lt;script&gt;alert(1)"), "{body}");
        assert!(!body.contains("<script"), "{body}");
    }

    #[tokio::test]
    async fn search_snippet_is_escaped() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        svc.put("n/s.md", "if a <b> needle </b> c\n", None, "t")
            .await
            .unwrap();
        let (s, body, _) = call(open_router(svc), "/ui/search?q=needle", None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains(r#"href="/ui/note/n/s.md""#), "{body}");
        assert!(body.contains("&lt;b&gt;"), "{body}");
        assert!(!body.contains("<b>"), "{body}");
    }

    /// The `cursor=` value of the `next` link, still percent-encoded, with
    /// the HTML escaping undone.
    fn next_href(body: &str) -> Option<String> {
        let end = body.find(r#"">next</a>"#)?;
        let start = body[..end].rfind("href=\"")? + "href=\"".len();
        Some(body[start..end].replace("&amp;", "&"))
    }

    fn note_links(body: &str) -> Vec<String> {
        body.split(r#"<a href="/ui/note/"#)
            .skip(1)
            .filter_map(|s| s.split('"').next().map(str::to_string))
            .collect()
    }

    #[tokio::test]
    async fn tree_next_cursor_returns_the_following_page() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        let total = PAGE as usize + 5;
        for i in 0..total {
            svc.put(&format!("p/{i:04}.md"), "x", None, "t")
                .await
                .unwrap();
        }
        let app = open_router(svc);

        let (s, body, _) = call(app.clone(), "/ui/tree/p/", None).await;
        assert_eq!(s, StatusCode::OK);
        let first = note_links(&body);
        assert_eq!(first.len(), PAGE as usize, "{body}");
        let next = next_href(&body).expect("first page has a next link");
        assert!(next.starts_with("/ui/tree/p/?cursor="), "{next}");

        let (s, body, _) = call(app, &next, None).await;
        assert_eq!(s, StatusCode::OK);
        let second = note_links(&body);
        assert_eq!(second.len(), total - PAGE as usize, "{body}");
        assert!(next_href(&body).is_none(), "{body}");

        let mut all: Vec<String> = first.into_iter().chain(second).collect();
        let expected: Vec<String> = (0..total).map(|i| format!("p/{i:04}.md")).collect();
        all.sort();
        assert_eq!(all, expected);
    }

    async fn paths_app(paths: &[&str]) -> Router {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        for p in paths {
            svc.put(p, "body", None, "t").await.unwrap();
        }
        open_router(svc)
    }

    #[tokio::test]
    async fn search_prefix_group_is_deduplicated() {
        let app = paths_app(&["alc/x.md", "alc/y.md", "alcove/z.md", "alc.md"]).await;
        let (s, body, _) = call(app, "/ui/search?q=alc", None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("<h2>Prefix match</h2>"), "{body}");
        assert_eq!(body.matches(r#"href="/ui/tree/alc/""#).count(), 1, "{body}");
        assert!(body.contains(r#"href="/ui/tree/alcove/""#), "{body}");
        assert!(body.contains(r#"<li><a href="/ui/note/alc.md">"#), "{body}");
        assert!(!body.contains("<h2>Path match</h2>"), "{body}");
    }

    #[tokio::test]
    async fn search_path_group_cuts_to_segment_or_note() {
        let app = paths_app(&["projects/alc/journal.md", "note/some/alc.md"]).await;
        let (_, body, _) = call(app, "/ui/search?q=alc", None).await;
        assert!(body.contains("<h2>Path match</h2>"), "{body}");
        assert!(!body.contains("<h2>Prefix match</h2>"), "{body}");
        assert!(
            body.contains(r#"<li><a href="/ui/tree/projects/alc/">projects/alc/</a></li>"#),
            "{body}"
        );
        assert!(
            body.contains(r#"<li><a href="/ui/note/note/some/alc.md">note/some/alc.md</a></li>"#),
            "{body}"
        );
    }

    #[tokio::test]
    async fn search_path_groups_are_case_insensitive() {
        let app = paths_app(&["alc/x.md", "projects/alc/j.md"]).await;
        let (_, body, _) = call(app, "/ui/search?q=Alc", None).await;
        assert!(body.contains(r#"href="/ui/tree/alc/""#), "{body}");
        assert!(body.contains(r#"href="/ui/tree/projects/alc/""#), "{body}");
    }

    #[tokio::test]
    async fn search_path_groups_absent_on_cursor_page() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        for i in 0..(PAGE as usize + 5) {
            svc.put(&format!("alc/{i:04}.md"), "x", None, "t")
                .await
                .unwrap();
        }
        let app = open_router(svc);
        let (_, body, _) = call(app.clone(), "/ui/search?q=alc", None).await;
        assert!(body.contains("<h2>Prefix match</h2>"), "{body}");
        let next = next_href(&body).expect("first page has a next link");
        assert!(next.contains("cursor="), "{next}");
        let (_, body, _) = call(app, &next, None).await;
        assert!(body.contains("<h2>Notes</h2>"), "{body}");
        assert!(!body.contains("<h2>Prefix match</h2>"), "{body}");
        assert!(!body.contains("<h2>Path match</h2>"), "{body}");
    }

    #[tokio::test]
    async fn search_next_link_carries_the_stripped_prefix() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        for i in 0..(PAGE as usize + 5) {
            svc.put(&format!("alc/{i:04}.md"), "x", None, "t")
                .await
                .unwrap();
        }
        let app = open_router(svc);
        let (_, body, _) = call(app, "/ui/search?q=%20alc%20&prefix=/alc", None).await;
        let next = next_href(&body).expect("next link");
        assert!(
            next.starts_with("/ui/search?q=alc&prefix=alc&cursor="),
            "{next}"
        );
    }

    #[tokio::test]
    async fn search_prefix_match_is_relative_to_the_user_prefix() {
        let app = paths_app(&["projects/alc/x.md", "projects/b/alc.md"]).await;
        let (_, body, _) = call(app.clone(), "/ui/search?q=alc&prefix=projects/", None).await;
        let (pm, rest) = body
            .split_once("<h2>Path match</h2>")
            .unwrap_or((&body, ""));
        assert!(pm.contains("<h2>Prefix match</h2>"), "{body}");
        assert!(pm.contains(r#"href="/ui/tree/projects/alc/""#), "{body}");
        assert!(
            rest.contains(r#"href="/ui/note/projects/b/alc.md""#),
            "{body}"
        );

        let (_, body, _) = call(app.clone(), "/ui/search?q=x&prefix=projects/", None).await;
        assert!(!body.contains("<h2>Prefix match</h2>"), "{body}");
        assert!(body.contains("<h2>Path match</h2>"), "{body}");
        assert!(
            body.contains(r#"<li><a href="/ui/note/projects/alc/x.md">"#),
            "{body}"
        );

        // A prefix that ends mid-segment: the remainder is `c/x.md`.
        let (_, body, _) = call(app, "/ui/search?q=c&prefix=projects/al", None).await;
        assert!(body.contains("<h2>Prefix match</h2>"), "{body}");
        assert!(body.contains(r#"href="/ui/tree/projects/alc/""#), "{body}");
    }

    #[tokio::test]
    async fn search_path_groups_say_when_the_scan_was_cut_short() {
        let svc = Arc::new(NoteService::new(Arc::new(MemoryNoteRepo::default())));
        for i in 0..(SCAN_PAGES * 1000 + 1) {
            svc.put(&format!("big/{i:05}.md"), "x", None, "t")
                .await
                .unwrap();
        }
        let app = open_router(svc);
        let started = std::time::Instant::now();
        let (_, body, _) = call(app, "/ui/search?q=big", None).await;
        eprintln!("truncated-scan fixture + request: {:?}", started.elapsed());
        assert!(body.contains(TRUNCATED), "{body}");
        assert!(body.contains(r#"href="/ui/tree/big/""#), "{body}");
    }

    #[tokio::test]
    async fn search_empty_q_with_prefix_redirects_to_the_tree() {
        let app = paths_app(&["projects/x.md"]).await;
        let (s, _, r) = call(app.clone(), "/ui/search?q=%20&prefix=projects/", None).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(r.headers()[header::LOCATION], "/ui/s/alpha/tree/projects/");

        let (s, _, r) = call(app.clone(), "/ui/search?q=&prefix=/projects/", None).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(r.headers()[header::LOCATION], "/ui/s/alpha/tree/projects/");

        let (s, body, _) = call(app, "/ui/search?q=&prefix=a%3Cb", None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(body.contains("a&lt;b"), "{body}");
        assert!(!body.contains("a<b"), "{body}");
    }

    #[tokio::test]
    async fn search_strips_leading_slash_from_prefix() {
        let app = paths_app(&["projects/alc/j.md", "other/alc/j.md"]).await;
        let (s, body, _) = call(app, "/ui/search?q=alc&prefix=/projects", None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains(r#"href="/ui/tree/projects/alc/""#), "{body}");
        assert!(!body.contains("other/"), "{body}");
        assert!(body.contains(r#"name="prefix" value="projects""#), "{body}");
    }

    #[tokio::test]
    async fn search_no_match_only_when_all_groups_empty() {
        let app = paths_app(&["alc/x.md"]).await;
        let (_, body, _) = call(app.clone(), "/ui/search?q=zzz", None).await;
        assert!(body.contains("<p>No match.</p>"), "{body}");
        assert!(!body.contains("<h2>"), "{body}");
        let (_, body, _) = call(app, "/ui/search?q=alc", None).await;
        assert!(!body.contains("No match."), "{body}");
    }

    #[tokio::test]
    async fn search_path_rows_are_escaped() {
        // Paths are restricted to a safe charset, so the rows carry no
        // markup of their own; what could carry it is the echoed query.
        let app = paths_app(&["a.b/x.md"]).await;
        let (_, body, _) = call(app.clone(), "/ui/search?q=a.b", None).await;
        assert!(
            body.contains(r#"<li><a href="/ui/tree/a.b/">a.b/</a></li>"#),
            "{body}"
        );
        let (_, body, _) = call(app, "/ui/search?q=%3Cscript%3E", None).await;
        assert!(body.contains("&lt;script&gt;"), "{body}");
        assert!(!body.contains("<script"), "{body}");
    }

    #[test]
    fn minimal_match_cuts_at_the_segment_end() {
        assert_eq!(
            minimal_match("alc/x.md", "alc"),
            Some(("alc/".into(), true))
        );
        assert_eq!(
            minimal_match("alc.md", "alc"),
            Some(("alc.md".into(), true))
        );
        assert_eq!(
            minimal_match("a/xALCy/z.md", "alc"),
            Some(("a/xALCy/".into(), false))
        );
        assert_eq!(
            minimal_match("alc/x.md", "alc/"),
            Some(("alc/".into(), true))
        );
        assert_eq!(minimal_match("a.md", "é"), None);
        // a match spanning `/` is cut at the end of the segment holding its end
        assert_eq!(
            minimal_match("alc/xyz/a.md", "c/x"),
            Some(("alc/xyz/".into(), false))
        );
        // q equal to the whole path, longer than it, and `/` alone
        assert_eq!(
            minimal_match("a/b.md", "a/b.md"),
            Some(("a/b.md".into(), true))
        );
        assert_eq!(minimal_match("a.md", "a.md.bak"), None);
        assert_eq!(minimal_match("a/b.md", "/"), Some(("a/".into(), false)));
    }

    fn scope_of(name: &str) -> Scope {
        Scope {
            name: name.to_string(),
            base: format!("/ui/s/{name}"),
            notes: testing::bound(name, "t").notes().clone(),
        }
    }

    #[test]
    fn crumbs_link_every_ancestor() {
        let c = crumbs(&scope_of("alpha"), "projects/x/a.md");
        assert!(
            c.contains(r#"href="/ui/s/alpha/tree/projects/">projects</a>"#),
            "{c}"
        );
        assert!(
            c.contains(r#"href="/ui/s/alpha/tree/projects/x/">x</a>"#),
            "{c}"
        );
        assert!(
            c.contains(r#"href="/ui/s/alpha/">notelet · alpha</a>"#),
            "{c}"
        );
        assert!(!c.contains("a.md"), "{c}");
        assert!(
            !c.contains(">projects/x<"),
            "label is the segment only: {c}"
        );
    }

    // --- the space of a URL ---------------------------------------------------

    /// `Basic base64("anyone:<token>")`.
    fn basic(token: &str) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let raw = format!("anyone:{token}").into_bytes();
        let mut out = String::new();
        for chunk in raw.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |acc, (i, b)| acc | (*b as u32) << (16 - 8 * i));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        format!("Basic {out}")
    }

    #[test]
    fn the_test_encoder_matches_the_known_header() {
        assert_eq!(basic("secret"), GOOD);
    }

    /// Two spaces on the memory space store, with the same path in both:
    /// `token-a` reaches alpha, `token-b` reaches beta. `n/same.md` says
    /// which space it is in; `n/only-b.md` exists in beta only.
    async fn two_space_view() -> Router {
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        let mut table = TokenTable::default();
        for (token, space) in [("token-a", "alpha"), ("token-b", "beta")] {
            let name = SpaceName::parse(space).unwrap();
            spaces.create(&name).await.unwrap();
            table.insert(
                digest(token),
                crate::auth::Grant::for_test(name.clone(), Actor::new("t")),
            );
            let notes = spaces.open(&name).await.unwrap().notes;
            notes
                .put(
                    "n/same.md",
                    &format!("# Same\n\nbody of {space}\n"),
                    None,
                    "t",
                )
                .await
                .unwrap();
            if space == "beta" {
                notes
                    .put("n/only-b.md", "beta only", None, "t")
                    .await
                    .unwrap();
            }
        }
        let resolver = Resolver::open(table, &spaces).await.unwrap();
        router(Access::Tokens {
            resolver: Arc::new(resolver),
            login: None,
        })
    }

    #[tokio::test]
    async fn a_token_reads_only_its_own_space() {
        let app = two_space_view().await;
        for (token, space, other) in [("token-a", "alpha", "beta"), ("token-b", "beta", "alpha")] {
            let auth = basic(token);
            let (s, body, _) = call_raw(
                app.clone(),
                &format!("/ui/s/{space}/note/n/same.md"),
                Some(&auth),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{body}");
            assert!(body.contains(&format!("body of {space}")), "{body}");
            assert!(!body.contains(&format!("body of {other}")), "{body}");
            // listing, and search, of the same path stay in the space
            let (_, tree, _) =
                call_raw(app.clone(), &format!("/ui/s/{space}/tree/n/"), Some(&auth)).await;
            assert_eq!(tree.contains("only-b.md"), space == "beta", "{tree}");
            let (_, found, _) = call_raw(
                app.clone(),
                &format!("/ui/s/{space}/search?q=body"),
                Some(&auth),
            )
            .await;
            assert!(found.contains(&format!("body of {space}")), "{found}");
            assert!(!found.contains(&format!("body of {other}")), "{found}");
        }
        // what exists only in beta is a 404 in alpha, not a leak
        let (s, _, _) =
            call_raw(app, "/ui/s/alpha/note/n/only-b.md", Some(&basic("token-a"))).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn another_spaces_url_with_a_valid_token_is_401() {
        let app = two_space_view().await;
        let (s, _, r) = call_raw(
            app.clone(),
            "/ui/s/beta/note/n/same.md",
            Some(&basic("token-a")),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert_eq!(realm(&r), r#"Basic realm="notelet/beta", charset="UTF-8""#);
        let (s, _, _) = call_raw(app, "/ui/s/alpha/note/n/same.md", Some(&basic("token-b"))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    /// A space that does not exist, a space the token does not reach and a
    /// wrong token cannot be told apart by what the answer says.
    #[tokio::test]
    async fn an_unknown_space_is_the_same_401_as_a_bad_token() {
        let app = two_space_view().await;
        let ask = |uri: &'static str, auth: Option<String>| {
            let app = app.clone();
            async move {
                let (s, body, r) = call_raw(app, uri, auth.as_deref()).await;
                (s, body, realm(&r))
            }
        };
        let unknown = ask("/ui/s/nope/note/n/same.md", Some(basic("token-a"))).await;
        let foreign = ask("/ui/s/beta/note/n/same.md", Some(basic("token-a"))).await;
        let bad_token = ask("/ui/s/beta/note/n/same.md", Some(basic("wrong"))).await;
        let no_token = ask("/ui/s/beta/note/n/same.md", None).await;
        let unknown_no_token = ask("/ui/s/nope/note/n/same.md", None).await;
        let unknown_bad_token = ask("/ui/s/nope/note/n/same.md", Some(basic("wrong"))).await;
        for (a, b) in [(&foreign, &bad_token), (&foreign, &no_token)] {
            assert_eq!(a, b);
        }
        // the status, the body and the shape of the challenge agree; only the
        // name the URL itself carried is echoed in the realm
        for answer in [&unknown, &unknown_no_token, &unknown_bad_token] {
            assert_eq!(answer.0, StatusCode::UNAUTHORIZED);
            assert_eq!(answer.1, foreign.1);
            assert_eq!(answer.2, foreign.2.replace("beta", "nope"));
        }
        assert_eq!(foreign.0, StatusCode::UNAUTHORIZED);
        // a name that is not a space name gets the plain realm
        let junk = ask("/ui/s/Not%20A%20Name/", Some(basic("token-a"))).await;
        assert_eq!(junk.0, StatusCode::UNAUTHORIZED);
        assert_eq!(junk.2, r#"Basic realm="notelet", charset="UTF-8""#);
    }

    #[tokio::test]
    async fn the_realm_names_the_space() {
        let app = two_space_view().await;
        let (s, _, r) = call_raw(app.clone(), "/ui/s/alpha/", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let challenge = realm(&r);
        eprintln!("realm: {challenge}");
        assert_eq!(challenge, r#"Basic realm="notelet/alpha", charset="UTF-8""#);
        let (_, _, r) = call_raw(app.clone(), "/ui/s/beta/tree/n/", None).await;
        assert_eq!(realm(&r), r#"Basic realm="notelet/beta", charset="UTF-8""#);
        // an old URL names no space
        let (_, _, r) = call_raw(app, "/ui/note/n/same.md", None).await;
        assert_eq!(realm(&r), r#"Basic realm="notelet", charset="UTF-8""#);
    }

    #[tokio::test]
    async fn old_urls_redirect_after_authentication_to_the_tokens_space() {
        let app = two_space_view().await;
        for (token, space) in [("token-a", "alpha"), ("token-b", "beta")] {
            let auth = basic(token);
            for (old, new) in [
                ("/ui", "/"),
                ("/ui/", "/"),
                ("/ui/note/n/same.md", "/note/n/same.md"),
                ("/ui/tree/n/", "/tree/n/"),
                ("/ui/search?q=body&prefix=n/", "/search?q=body&prefix=n/"),
                ("/ui/note/n/same.md?x=1", "/note/n/same.md?x=1"),
            ] {
                let (s, _, r) = call_raw(app.clone(), old, Some(&auth)).await;
                assert_eq!(s, StatusCode::SEE_OTHER, "{old}");
                assert_eq!(
                    r.headers()[header::LOCATION],
                    format!("/ui/s/{space}{new}"),
                    "{old}"
                );
            }
        }
        // before authentication the old URL reveals nothing: a challenge
        for auth in [None, Some(basic("wrong"))] {
            let (s, _, r) = call_raw(app.clone(), "/ui/note/n/same.md", auth.as_deref()).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED);
            assert!(r.headers().get(header::LOCATION).is_none());
        }
    }

    /// Every link and form of every page stays in the space.
    #[tokio::test]
    async fn heading_and_every_link_stay_inside_the_space() {
        let app = two_space_view().await;
        let auth = basic("token-b");
        let pages = [
            "/ui/s/beta/",
            "/ui/s/beta/tree/n/",
            "/ui/s/beta/note/n/only-b.md",
            "/ui/s/beta/note/n/same.md",
            "/ui/s/beta/search?q=beta",
            "/ui/s/beta/search?q=zzz",
            "/ui/s/beta/note/n/missing.md",
        ];
        let mut seen = 0;
        for uri in pages {
            let (_, body, _) = call_raw(app.clone(), uri, Some(&auth)).await;
            assert!(body.contains("notelet · beta"), "{uri}: no heading: {body}");
            for part in body
                .split(r#"href=""#)
                .skip(1)
                .chain(body.split(r#"action=""#).skip(1))
            {
                let target = part.split('"').next().unwrap_or_default();
                if target.starts_with('#') {
                    continue;
                }
                seen += 1;
                assert!(
                    target.starts_with("/ui/s/beta/") || target == "/ui/s/beta",
                    "{uri} links outside the space: {target}"
                );
            }
        }
        assert!(seen > 10, "the pages had links to check: {seen}");
        let (_, index, _) = call_raw(app, "/ui/s/beta/", Some(&auth)).await;
        assert!(index.contains("<h1>notelet · beta</h1>"), "{index}");
    }

    #[tokio::test]
    async fn without_tokens_the_fixed_space_is_the_only_one() {
        let app = app(None).await;
        let (s, _, _) = call_raw(app.clone(), "/ui/s/alpha/note/n/a.md", None).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, _) = call_raw(app.clone(), "/ui/s/beta/note/n/a.md", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, r) = call_raw(app, "/ui/note/n/a.md", None).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(r.headers()[header::LOCATION], "/ui/s/alpha/note/n/a.md");
    }

    #[tokio::test]
    async fn the_gate_leaves_no_service_in_the_state() {
        // a handler reached without the gate has no space to fall back on
        let ui = Ui {
            binding: Binding::PerRequest,
            door: None,
        };
        let (mut parts, _) = HttpRequest::builder()
            .uri("/ui/s/alpha/")
            .body(())
            .unwrap()
            .into_parts();
        let rejected = Scope::from_request_parts(&mut parts, &ui).await.err();
        assert_eq!(
            rejected.map(|r| r.status()),
            Some(StatusCode::INTERNAL_SERVER_ERROR)
        );
    }

    // --- signing a phone in -----------------------------------------------------

    use std::sync::atomic::{AtomicI64, Ordering};

    use crate::ui_login::{SessionPolicy, UiSecret};
    use hmac::{Hmac, Mac};

    const START: i64 = 2_000_000;
    const DAY: i64 = 86_400;

    /// A secret and policy made for the tests (throwaway values).
    fn login_with(secret_byte: &str) -> UiLogin {
        UiLogin::new(
            UiSecret::from_hex(&secret_byte.repeat(32)).unwrap(),
            SessionPolicy::new(7, 30).unwrap(),
        )
    }

    fn the_login() -> UiLogin {
        login_with("3c")
    }

    fn clock_at(time: &Arc<AtomicI64>) -> Clock {
        let time = Arc::clone(time);
        Arc::new(move || UnixTime::from_secs(time.load(Ordering::SeqCst)))
    }

    fn set_time(time: &Arc<AtomicI64>, secs: i64) {
        time.store(secs, Ordering::SeqCst);
    }

    fn new_time() -> Arc<AtomicI64> {
        Arc::new(AtomicI64::new(START))
    }

    /// `alpha` (`token-a`) and `beta` (`token-b`), as a database with two
    /// spaces, behind a router with this login and clock.
    async fn login_world(login: Option<UiLogin>, time: &Arc<AtomicI64>) -> Router {
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        let mut table = TokenTable::default();
        for (token, space) in [("token-a", "alpha"), ("token-b", "beta")] {
            let name = SpaceName::parse(space).unwrap();
            spaces.create(&name).await.unwrap();
            table.insert(
                digest(token),
                crate::auth::Grant::for_test(name, Actor::new("t")),
            );
        }
        let resolver = Resolver::open(table, &spaces).await.unwrap();
        router_with_clock(
            Access::Tokens {
                resolver: Arc::new(resolver),
                login,
            },
            clock_at(time),
        )
    }

    struct Answer {
        status: StatusCode,
        headers: HeaderMap,
        body: String,
    }

    impl Answer {
        fn header(&self, name: header::HeaderName) -> Option<&str> {
            self.headers.get(name).and_then(|v| v.to_str().ok())
        }

        fn set_cookies(&self) -> Vec<String> {
            self.headers
                .get_all(header::SET_COOKIE)
                .iter()
                .map(|v| v.to_str().unwrap().to_string())
                .collect()
        }
    }

    async fn send(app: &Router, uri: &str, headers: &[(&str, &str)]) -> Answer {
        let mut req = HttpRequest::builder()
            .uri(uri)
            .header(header::HOST, "notes.invalid");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    /// The login code in the page of `/phone`.
    fn code_of(page: &str) -> String {
        let at = page.find("login?code=").expect("the page shows the URL") + "login?code=".len();
        page[at..].chars().take_while(|c| *c != '<').collect()
    }

    /// `name=value` of a `Set-Cookie`.
    fn pair_of(set_cookie: &str) -> String {
        set_cookie.split(';').next().unwrap().to_string()
    }

    /// Open `/phone` with Basic and use the code: the cookie pair the phone
    /// would send back for `space`.
    async fn sign_in(app: &Router, token: &str, space: &str) -> String {
        let basic = basic(token);
        let phone = send(
            app,
            &format!("/ui/s/{space}/phone"),
            &[("authorization", &basic)],
        )
        .await;
        assert_eq!(phone.status, StatusCode::OK, "{}", phone.body);
        let done = send(
            app,
            &format!("/ui/login?code={}", code_of(&phone.body)),
            &[],
        )
        .await;
        assert_eq!(done.status, StatusCode::SEE_OTHER);
        pair_of(&done.set_cookies()[0])
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A session value for `digest`, signed with `key` instead of the secret.
    fn session_signed_with(key: &[u8], digest: &TokenDigest, now: i64) -> String {
        let mut payload = Vec::new();
        payload.extend_from_slice(digest);
        payload.extend_from_slice(&now.to_be_bytes());
        payload.extend_from_slice(&(now + DAY).to_be_bytes());
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key).unwrap();
        mac.update(b"notelet-ui-session-v1\0");
        mac.update(&payload);
        format!("{}.{}", hex(&payload), hex(&mac.finalize().into_bytes()))
    }

    fn cookie_header(pair: &str) -> [(&str, &str); 1] {
        [("cookie", pair)]
    }

    // R7, R9: every refusal is the answer a missing password gets.
    #[tokio::test]
    async fn every_refused_cookie_is_the_same_401_without_set_cookie() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let uri = "/ui/s/alpha/";
        let baseline = send(&app, uri, &[]).await;
        assert_eq!(baseline.status, StatusCode::UNAUTHORIZED);
        let challenge = baseline
            .header(header::WWW_AUTHENTICATE)
            .unwrap()
            .to_string();
        assert_eq!(challenge, r#"Basic realm="notelet/alpha", charset="UTF-8""#);

        let good_b = sign_in(&app, "token-b", "beta").await;
        let expired = sign_in(&app, "token-a", "alpha").await;
        let now = START;
        let forged_with_digest = format!(
            "{SESSION_COOKIE}={}",
            session_signed_with(&digest("token-a"), &digest("token-a"), now)
        );
        // correctly signed, for a token that is not in the table
        let removed = format!(
            "{SESSION_COOKIE}={}",
            the_login()
                .start_session(&digest("removed-token"), UnixTime::from_secs(now))
                .value
        );
        let other_secret = format!(
            "{SESSION_COOKIE}={}",
            login_with("7e")
                .start_session(&digest("token-a"), UnixTime::from_secs(now))
                .value
        );
        // a code is not a session
        let code_as_cookie = format!(
            "{SESSION_COOKIE}={}",
            the_login().issue_code(&digest("token-a"), UnixTime::from_secs(now))
        );
        let mut cases = vec![
            ("forged with the digest as key", forged_with_digest),
            ("a token that was removed", removed),
            ("another secret", other_secret),
            ("a code", code_as_cookie),
            ("another space's session", good_b),
            ("garbage", format!("{SESSION_COOKIE}=not-a-session")),
            ("empty", format!("{SESSION_COOKIE}=")),
            ("another name", "other=1".to_string()),
        ];
        // past its end
        set_time(&time, START + 8 * DAY);
        cases.push(("expired", expired));
        for (what, pair) in &cases {
            let a = send(&app, uri, &cookie_header(pair)).await;
            assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{what}");
            assert_eq!(
                a.header(header::WWW_AUTHENTICATE),
                Some(&*challenge),
                "{what}"
            );
            assert_eq!(a.body, baseline.body, "{what}");
            assert!(a.set_cookies().is_empty(), "{what}");
        }
    }

    // R10, R11: what `/ui/login` answers, and the attributes of the cookie.
    #[tokio::test]
    async fn a_code_is_exchanged_for_a_cookie_with_every_attribute() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        for (token, space) in [("token-a", "alpha"), ("token-b", "beta")] {
            let basic = basic(token);
            let phone = send(
                &app,
                &format!("/ui/s/{space}/phone"),
                &[("authorization", &basic)],
            )
            .await;
            let code = code_of(&phone.body);
            let done = send(&app, &format!("/ui/login?code={code}"), &[]).await;
            assert_eq!(done.status, StatusCode::SEE_OTHER);
            // to a URL without the code
            assert_eq!(
                done.header(header::LOCATION),
                Some(format!("/ui/s/{space}/").as_str())
            );
            assert_eq!(done.header(header::REFERRER_POLICY), Some("no-referrer"));
            assert_eq!(done.header(header::CACHE_CONTROL), Some("no-store"));
            let cookies = done.set_cookies();
            assert_eq!(cookies.len(), 1);
            let parts: Vec<&str> = cookies[0].split("; ").collect();
            assert!(parts[0].starts_with("__Secure-notelet-ui="), "{cookies:?}");
            assert_eq!(
                &parts[1..],
                [
                    format!("Path=/ui/s/{space}").as_str(),
                    "Max-Age=604800",
                    "HttpOnly",
                    "Secure",
                    "SameSite=Lax"
                ],
                "{cookies:?}"
            );
            // the cookie opens that space's pages, and nothing is renewed yet
            let page = send(
                &app,
                &format!("/ui/s/{space}/"),
                &cookie_header(&pair_of(&cookies[0])),
            )
            .await;
            assert_eq!(page.status, StatusCode::OK, "{}", page.body);
            assert!(page.set_cookies().is_empty());
        }
    }

    // R11: the failure carries the same headers, and R9 the same 401.
    #[tokio::test]
    async fn a_refused_login_is_a_401_with_the_no_leak_headers() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let now = UnixTime::from_secs(START);
        let expired_code = the_login().issue_code(&digest("token-a"), now);
        set_time(&time, START + 300);
        let removed =
            the_login().issue_code(&digest("removed-token"), UnixTime::from_secs(START + 300));
        let as_session = the_login()
            .start_session(&digest("token-a"), UnixTime::from_secs(START + 300))
            .value;
        let altered = {
            let good = the_login().issue_code(&digest("token-a"), UnixTime::from_secs(START + 300));
            let (payload, mac) = good.split_once('.').unwrap();
            let flipped = if mac.starts_with('0') { '1' } else { '0' };
            format!("{payload}.{flipped}{}", &mac[1..])
        };
        let uris = [
            "/ui/login".to_string(),
            "/ui/login?code=".to_string(),
            "/ui/login?code=nonsense".to_string(),
            format!("/ui/login?code={expired_code}"),
            format!("/ui/login?code={removed}"),
            format!("/ui/login?code={as_session}"),
            format!("/ui/login?code={altered}"),
        ];
        for uri in uris {
            let a = send(&app, &uri, &[]).await;
            assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{uri}");
            assert_eq!(
                a.header(header::WWW_AUTHENTICATE),
                Some(r#"Basic realm="notelet", charset="UTF-8""#),
                "{uri}"
            );
            assert_eq!(
                a.header(header::REFERRER_POLICY),
                Some("no-referrer"),
                "{uri}"
            );
            assert_eq!(a.header(header::CACHE_CONTROL), Some("no-store"), "{uri}");
            assert!(a.set_cookies().is_empty(), "{uri}");
        }
    }

    // R2 through the router: 299 seconds works, 300 does not.
    #[tokio::test]
    async fn a_code_works_for_300_seconds() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let basic = basic("token-a");
        let phone = send(&app, "/ui/s/alpha/phone", &[("authorization", &basic)]).await;
        let code = code_of(&phone.body);
        set_time(&time, START + 299);
        let ok = send(&app, &format!("/ui/login?code={code}"), &[]).await;
        assert_eq!(ok.status, StatusCode::SEE_OTHER);
        set_time(&time, START + 300);
        let late = send(&app, &format!("/ui/login?code={code}"), &[]).await;
        assert_eq!(late.status, StatusCode::UNAUTHORIZED);
    }

    // R13
    #[tokio::test]
    async fn the_phone_page_shows_a_qr_code_and_an_https_url_to_basic_only() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let basic_a = basic("token-a");
        let page = send(&app, "/ui/s/alpha/phone", &[("authorization", &basic_a)]).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        assert!(page.body.contains("<svg"), "{}", page.body);
        assert!(
            page.body.contains("https://notes.invalid/ui/login?code="),
            "{}",
            page.body
        );
        assert!(!page.body.contains("<script"), "{}", page.body);
        assert_eq!(page.header(header::CACHE_CONTROL), Some("no-store"));
        assert_eq!(
            page.header(header::CONTENT_SECURITY_POLICY),
            Some("default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'")
        );

        // a phone that came in by cookie cannot make the next code
        let cookie = sign_in(&app, "token-a", "alpha").await;
        let by_cookie = send(&app, "/ui/s/alpha/phone", &cookie_header(&cookie)).await;
        assert_eq!(by_cookie.status, StatusCode::UNAUTHORIZED);
        assert!(!by_cookie.body.contains("login?code="));
        assert!(by_cookie.set_cookies().is_empty());
        // and nobody at all gets none
        let nobody = send(&app, "/ui/s/alpha/phone", &[]).await;
        assert_eq!(nobody.status, StatusCode::UNAUTHORIZED);
        // another space's token gets the 401 of any other page
        let other = send(
            &app,
            "/ui/s/alpha/phone",
            &[("authorization", &basic("token-b"))],
        )
        .await;
        assert_eq!(other.status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn the_phone_page_refuses_a_host_that_is_not_a_plain_host() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let basic = basic("token-a");
        for host in ["a\"><script>x</script>", "a b/c", "a@b"] {
            let req = HttpRequest::builder()
                .uri("/ui/s/alpha/phone")
                .header(header::HOST, host)
                .header(header::AUTHORIZATION, &basic)
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{host}");
        }
    }

    // R14
    #[tokio::test]
    async fn an_authorization_header_decides_alone() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let cookie = sign_in(&app, "token-a", "alpha").await;
        let wrong_basic = basic("wrong");
        let right_basic = basic("token-a");
        // a good cookie does not rescue a wrong password
        let a = send(
            &app,
            "/ui/s/alpha/",
            &[("cookie", &cookie), ("authorization", &wrong_basic)],
        )
        .await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED);
        assert!(a.set_cookies().is_empty());
        // a bad cookie does not spoil a right one
        let bad_cookie = format!("{SESSION_COOKIE}=nonsense");
        let b = send(
            &app,
            "/ui/s/alpha/",
            &[("cookie", &bad_cookie), ("authorization", &right_basic)],
        )
        .await;
        assert_eq!(b.status, StatusCode::OK);
        // an Authorization that is not Basic counts as present, and fails
        let bearer = send(
            &app,
            "/ui/s/alpha/",
            &[("cookie", &cookie), ("authorization", "Bearer token-a")],
        )
        .await;
        assert_eq!(bearer.status, StatusCode::UNAUTHORIZED);
    }

    // R5 through the router: extended in the second half, with the same start.
    #[tokio::test]
    async fn a_session_in_its_second_half_gets_a_fresh_cookie() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let cookie = sign_in(&app, "token-a", "alpha").await;
        // 3 days in: more than half is left
        set_time(&time, START + 3 * DAY);
        let early = send(&app, "/ui/s/alpha/", &cookie_header(&cookie)).await;
        assert_eq!(early.status, StatusCode::OK);
        assert!(early.set_cookies().is_empty());
        // 4 days in: less than half, so the response carries a new cookie
        set_time(&time, START + 4 * DAY);
        let late = send(&app, "/ui/s/alpha/", &cookie_header(&cookie)).await;
        assert_eq!(late.status, StatusCode::OK);
        let renewed = late.set_cookies();
        assert_eq!(renewed.len(), 1, "{renewed:?}");
        assert!(renewed[0].contains("Path=/ui/s/alpha;"), "{renewed:?}");
        assert!(renewed[0].contains("Max-Age=604800"), "{renewed:?}");
        assert!(
            renewed[0].contains("HttpOnly; Secure; SameSite=Lax"),
            "{renewed:?}"
        );
        // the old one ends at day 7; the new one carries on past it
        let fresh = pair_of(&renewed[0]);
        set_time(&time, START + 9 * DAY);
        assert_eq!(
            send(&app, "/ui/s/alpha/", &cookie_header(&cookie))
                .await
                .status,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(&app, "/ui/s/alpha/", &cookie_header(&fresh))
                .await
                .status,
            StatusCode::OK
        );
    }

    // R4, R5: however it is used, a session ends 30 days after the first login.
    #[tokio::test]
    async fn a_session_never_outlives_the_absolute_limit() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let mut cookie = sign_in(&app, "token-a", "alpha").await;
        // used every 4 days
        for day in (4..=28).step_by(4) {
            set_time(&time, START + day * DAY);
            let a = send(&app, "/ui/s/alpha/", &cookie_header(&cookie)).await;
            assert_eq!(a.status, StatusCode::OK, "day {day}");
            if let Some(next) = a.set_cookies().first() {
                cookie = pair_of(next);
            }
        }
        set_time(&time, START + 30 * DAY - 1);
        assert_eq!(
            send(&app, "/ui/s/alpha/", &cookie_header(&cookie))
                .await
                .status,
            StatusCode::OK
        );
        set_time(&time, START + 30 * DAY);
        assert_eq!(
            send(&app, "/ui/s/alpha/", &cookie_header(&cookie))
                .await
                .status,
            StatusCode::UNAUTHORIZED
        );
    }

    // R12
    #[tokio::test]
    async fn without_a_secret_there_is_no_login_and_a_cookie_counts_for_nothing() {
        let time = new_time();
        let with_login = login_world(Some(the_login()), &time).await;
        let cookie = sign_in(&with_login, "token-a", "alpha").await;

        let app = login_world(None, &time).await;
        let a = send(&app, "/ui/login?code=x", &[]).await;
        assert_eq!(a.status, StatusCode::NOT_FOUND);
        let basic = basic("token-a");
        let phone = send(&app, "/ui/s/alpha/phone", &[("authorization", &basic)]).await;
        assert_eq!(phone.status, StatusCode::NOT_FOUND);
        // a cookie from a server that has the secret is not looked at: Basic is asked for
        let c = send(&app, "/ui/s/alpha/", &cookie_header(&cookie)).await;
        assert_eq!(c.status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            c.header(header::WWW_AUTHENTICATE),
            Some(r#"Basic realm="notelet/alpha", charset="UTF-8""#)
        );
        // Basic is as before
        let ok = send(&app, "/ui/s/alpha/", &[("authorization", &basic)]).await;
        assert_eq!(ok.status, StatusCode::OK);

        // no tokens at all: nothing to stand for
        let (s, _, _) = call_raw(self::app(None).await, "/ui/login?code=x", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = call_raw(self::app(None).await, "/ui/s/alpha/phone", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    // R7: the 401 `/phone` gives a session is a refusal, so a session in its
    // second half is not extended by it.
    #[tokio::test]
    async fn the_phone_refusal_of_a_session_carries_no_set_cookie() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let cookie = sign_in(&app, "token-a", "alpha").await;
        set_time(&time, START + 4 * DAY);
        let a = send(&app, "/ui/s/alpha/phone", &cookie_header(&cookie)).await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED);
        assert!(a.set_cookies().is_empty(), "{:?}", a.set_cookies());
        // the same session on a page is extended
        let b = send(&app, "/ui/s/alpha/", &cookie_header(&cookie)).await;
        assert_eq!(b.status, StatusCode::OK);
        assert_eq!(b.set_cookies().len(), 1);
    }

    // A bad cookie of the same name ahead of a good one does not shut it out.
    #[tokio::test]
    async fn a_good_session_after_a_bad_one_of_the_same_name_is_used() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let good = sign_in(&app, "token-a", "alpha").await;
        let both = format!("{SESSION_COOKIE}=planted; {good}");
        let a = send(&app, "/ui/s/alpha/", &cookie_header(&both)).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.body);
        // and only bad ones are still refused
        let bad = format!("{SESSION_COOKIE}=planted; {SESSION_COOKIE}=also-bad");
        let b = send(&app, "/ui/s/alpha/", &cookie_header(&bad)).await;
        assert_eq!(b.status, StatusCode::UNAUTHORIZED);
    }

    /// A `Cookie` header line that is not visible ASCII holds none of our
    /// cookies: it counts as no cookie and does not hide the other lines.
    #[tokio::test]
    async fn a_cookie_header_that_is_not_ascii_is_skipped() {
        let time = new_time();
        let app = login_world(Some(the_login()), &time).await;
        let good = sign_in(&app, "token-a", "alpha").await;
        let ask = |lines: Vec<HeaderValue>| {
            let app = app.clone();
            async move {
                let mut req = HttpRequest::builder()
                    .uri("/ui/s/alpha/")
                    .header(header::HOST, "notes.invalid");
                for line in lines {
                    req = req.header(header::COOKIE, line);
                }
                app.oneshot(req.body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status()
            }
        };
        let junk = HeaderValue::from_bytes(b"x=\xff\xfe").unwrap();
        let ok = HeaderValue::from_str(&good).unwrap();
        assert_eq!(ask(vec![junk.clone(), ok]).await, StatusCode::OK);
        assert_eq!(ask(vec![junk]).await, StatusCode::UNAUTHORIZED);
    }

    // A session cookie that cannot be made: `/ui/login` is a 500 with no
    // redirect and no cookie; an extension sends the response unchanged.
    #[test]
    fn a_session_cookie_that_cannot_be_made_is_an_error_not_an_empty_header() {
        let issued = the_login().start_session(&digest("token-a"), UnixTime::from_secs(START));
        let mut bad = issued.clone();
        bad.value = "a\nb".to_string();
        assert!(session_cookie("/ui/s/alpha", &bad).is_err());
        assert!(session_cookie("/ui/s/alpha", &issued).is_ok());

        let failed = signed_in("/ui/s/alpha", &bad);
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(failed.headers().get(header::LOCATION).is_none());
        assert!(failed.headers().get(header::SET_COOKIE).is_none());
        let done = signed_in("/ui/s/alpha", &issued);
        assert_eq!(done.status(), StatusCode::SEE_OTHER);
        assert!(done.headers().get(header::SET_COOKIE).is_some());

        let mut response = (StatusCode::OK, "page").into_response();
        extend_session(&mut response, "/ui/s/alpha", &bad);
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        extend_session(&mut response, "/ui/s/alpha", &issued);
        assert!(response.headers().get(header::SET_COOKIE).is_some());
    }

    // No QR code: a 500, not a page that says "scan".
    #[tokio::test]
    async fn the_phone_page_without_a_qr_code_is_a_500() {
        let scope = scope_of("alpha");
        let url = "https://notes.invalid/ui/login?code=abc";
        let failed = phone_page(&scope, url, Err(QrError::Empty));
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(failed.headers()[header::CACHE_CONTROL], "no-store");
        let body = axum::body::to_bytes(failed.into_body(), 1 << 20)
            .await
            .unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(!body.contains("Scan this code"), "{body}");
        assert!(!body.contains("login?code"), "{body}");

        let shown = phone_page(&scope, url, Ok("<svg></svg>".to_string()));
        assert_eq!(shown.status(), StatusCode::OK);
        let body = axum::body::to_bytes(shown.into_body(), 1 << 20)
            .await
            .unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            body.contains("Scan this code") && body.contains("<svg>"),
            "{body}"
        );
    }
}
