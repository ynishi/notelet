//! Signed login codes and session cookies for the browser view
//! ([`crate::ui`]): the pure part of "sign in on a phone by scanning a QR
//! code shown on a screen that is already signed in".
//!
//! This module has no HTTP, no environment, no clock and no random numbers.
//! Time comes in as a value ([`UnixTime`]); the entry that reads the clock,
//! the cookie and the query is [`crate::ui`], and the entry that reads the
//! secret and the lifetimes is [`crate::config`]. What lives here is the rules:
//! what a code and a session are, when they are valid, and when a session is
//! extended.
//!
//! # Two values, one codec, no state
//!
//! - A **login code** ([`UiLogin::issue_code`]) names a token (its digest) and
//!   a time 300 seconds ahead. It travels in the query of a URL that a
//!   signed-in screen shows as a QR code, and is exchanged once for a session.
//! - A **session** ([`UiLogin::start_session`]) names a token (its digest),
//!   the time of the first login (`started_at`) and its own end
//!   (`expires_at`). It travels in a cookie.
//!
//! Both are `hex(payload) "." hex(HMAC-SHA256(secret, label || payload))`.
//! The server keeps nothing: there is no session table, so a restart or a
//! second instance loses nobody, and there is nothing to clean up.
//!
//! # Why it is built this way
//!
//! - **The key is a secret of its own** ([`UiSecret`], `NOTELET_UI_SECRET`),
//!   never a token digest. The token table holds digests so that the file or
//!   variable that lists them can be read by an operator or a backup (see
//!   [`crate::auth`]); a cookie signed with a digest could be forged by
//!   anyone who read that table. The secret is a second thing to keep, but it
//!   is kept apart from the credentials it vouches for.
//! - **The MAC input starts with a label** (`notelet-ui-login-v1\0`,
//!   `notelet-ui-session-v1\0`), so a value made for one purpose cannot be
//!   passed off as the other, even though the payloads have the same shape
//!   and one key signs both. The `v1` is raised when the layout changes; an
//!   old value then fails the MAC instead of being misread.
//! - **The end is inside the signature.** `expires_at` is part of the payload,
//!   so a client cannot lengthen it. A session also carries `started_at`, the
//!   start of the *first* login, which an extension keeps: a session is
//!   extended while it is used, but never past `started_at + max_lifetime`
//!   (an absolute timeout, so a cookie that is used every day is still asked
//!   to sign in again). The page that issues codes accepts only Basic
//!   credentials ([`crate::ui`]), which is what stops a session from making a
//!   fresh code, and with it a fresh `started_at`.
//! - **Parsing is ordered**: length bound (512 bytes), split at `.`, decode
//!   hex, check the MAC in constant time ([`hmac::Mac::verify_slice`]), and
//!   only then read the fields of the payload. Nothing in an unauthenticated
//!   value is interpreted before the signature is checked.
//! - **Revocation** is by token and by secret, not by device. Taking a token
//!   out of the table and restarting makes its codes and sessions fail the
//!   lookup ([`crate::auth::Resolver::resolve_digest`]); changing the secret
//!   ends every session at once. Ending one phone only would need a table of
//!   sessions, which this design does not have; add one only if that is asked
//!   for.
//! - **A login code is not single-use.** Single use needs a record of used
//!   codes, that is state. The 300 seconds, the `no-referrer` and `no-store`
//!   headers of `/ui/login`, and the redirect to a URL without the code bound
//!   the exposure instead.
//! - **Login CSRF is accepted.** An attacker could get a victim's browser to
//!   open a login URL and so sign the victim in as the attacker. The attacker
//!   needs a code for a token the server accepts, and tokens are issued by the
//!   operator; the view only reads, and the cookie is limited to one space by
//!   its `Path`. If tokens ever reach people who are not the operator, this
//!   decision is to be revisited (a confirmation page that posts the code).
//! - **Hex, not base64**, so no encoding dependency is added; a session cookie
//!   is about 180 characters.

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::auth::TokenDigest;

type HmacSha256 = Hmac<Sha256>;

/// The longest value that is parsed at all. A real code or session is about
/// 160 characters; anything longer is refused before it is decoded.
const MAX_VALUE_LEN: usize = 512;

/// How long a login code is valid, in seconds.
const CODE_LIFETIME: i64 = 300;

/// Seconds in a day, for the lifetimes that are set in days.
const DAY: i64 = 86_400;

/// Smallest secret, in bytes.
const MIN_SECRET_BYTES: usize = 32;

/// MAC label of a login code. The trailing NUL ends the label, so no label
/// is a prefix of another label plus payload.
const CODE_LABEL: &[u8] = b"notelet-ui-login-v1\0";

/// MAC label of a session.
const SESSION_LABEL: &[u8] = b"notelet-ui-session-v1\0";

/// A point in time: seconds since the Unix epoch. It is given from outside;
/// nothing in this module reads a clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct UnixTime(i64);

impl UnixTime {
    pub(crate) fn from_secs(secs: i64) -> Self {
        Self(secs)
    }

    pub(crate) fn as_secs(self) -> i64 {
        self.0
    }

    fn plus(self, by: Seconds) -> Self {
        Self(self.0.saturating_add(by.0))
    }

    fn until(self, later: Self) -> Seconds {
        Seconds(later.0.saturating_sub(self.0))
    }
}

/// A length of time in seconds: a lifetime, or the `Max-Age` of a cookie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Seconds(i64);

impl Seconds {
    pub(crate) fn as_secs(self) -> i64 {
        self.0
    }
}

/// The key that signs codes and sessions. At least 32 bytes, given as hex;
/// not derived from the token table (see the module doc). `Debug` does not
/// show it.
#[derive(Clone)]
pub(crate) struct UiSecret {
    /// The HMAC state keyed once; each signature starts from a clone of it.
    key: HmacSha256,
}

impl UiSecret {
    /// Decode a hex secret. At least 64 hex digits (32 bytes). The error says
    /// which rule was broken and never shows the value.
    pub(crate) fn from_hex(hex: &str) -> Result<Self, SecretError> {
        let bytes = hex_decode(hex).ok_or(SecretError::NotHex)?;
        if bytes.len() < MIN_SECRET_BYTES {
            return Err(SecretError::TooShort);
        }
        // HMAC takes a key of any length, so this cannot fail; it is mapped
        // rather than unwrapped all the same.
        let key = HmacSha256::new_from_slice(&bytes).map_err(|_| SecretError::NotHex)?;
        Ok(Self { key })
    }

    /// The MAC of `payload` under `label`.
    fn signer(&self, label: &[u8], payload: &[u8]) -> HmacSha256 {
        let mut mac = self.key.clone();
        mac.update(label);
        mac.update(payload);
        mac
    }
}

impl std::fmt::Debug for UiSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UiSecret(<set>)")
    }
}

/// Why a secret was refused. None of the messages shows the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SecretError {
    /// Not an even number of hex digits.
    #[error(
        "must be an even number of hex digits (for example the output of `openssl rand -hex 32`)"
    )]
    NotHex,
    /// Fewer than 32 bytes.
    #[error("must be at least 32 bytes, that is 64 hex digits (`openssl rand -hex 32`)")]
    TooShort,
}

/// Why lifetimes were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PolicyError {
    /// A session must last at least one day.
    #[error("the session lifetime must be at least 1 day")]
    LifetimeTooShort,
    /// The absolute limit must not be shorter than the lifetime.
    #[error("the maximum session lifetime must not be shorter than the session lifetime")]
    MaxBelowLifetime,
}

/// What [`SessionPolicy::renewal`] decides about a valid session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenewDecision {
    /// Leave the cookie as it is.
    Keep,
    /// Issue a cookie that ends at this time.
    Extend(UnixTime),
}

/// Every calculation of a time limit, in one place: when a code ends, when a
/// session ends, and whether a session is extended. Nothing outside this type
/// adds seconds to a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionPolicy {
    lifetime: Seconds,
    max_lifetime: Seconds,
}

impl SessionPolicy {
    /// A session lasts `lifetime_days` from a login or an extension, and
    /// never more than `max_days` from the first login. `lifetime_days` is at
    /// least 1 and `max_days` at least `lifetime_days`.
    pub(crate) fn new(lifetime_days: u32, max_days: u32) -> Result<Self, PolicyError> {
        if lifetime_days < 1 {
            return Err(PolicyError::LifetimeTooShort);
        }
        if max_days < lifetime_days {
            return Err(PolicyError::MaxBelowLifetime);
        }
        Ok(Self {
            lifetime: Seconds(i64::from(lifetime_days) * DAY),
            max_lifetime: Seconds(i64::from(max_days) * DAY),
        })
    }

    /// The end of a code issued at `now`: 300 seconds later.
    pub(crate) fn code_expiry(&self, now: UnixTime) -> UnixTime {
        now.plus(Seconds(CODE_LIFETIME))
    }

    /// The end of a session made or extended at `now`, for a login that began
    /// at `started_at`: `now` plus the lifetime, cut at `started_at` plus the
    /// maximum.
    pub(crate) fn session_expiry(&self, started_at: UnixTime, now: UnixTime) -> UnixTime {
        now.plus(self.lifetime)
            .min(started_at.plus(self.max_lifetime))
    }

    /// Whether a session that ends at `expires_at` is extended at `now`: when
    /// less than half the lifetime is left, and only if that moves the end.
    /// Past the maximum nothing is extended (a session whose end is the
    /// maximum is kept as it is).
    pub(crate) fn renewal(
        &self,
        started_at: UnixTime,
        expires_at: UnixTime,
        now: UnixTime,
    ) -> RenewDecision {
        let left = now.until(expires_at);
        if left.0.saturating_mul(2) >= self.lifetime.0 {
            return RenewDecision::Keep;
        }
        let extended = self.session_expiry(started_at, now);
        if extended > expires_at {
            RenewDecision::Extend(extended)
        } else {
            RenewDecision::Keep
        }
    }
}

/// Why a code or a session was refused. The answer to the client is the same
/// for every variant; the variant is for the log and for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Rejected {
    /// Too long, not `<hex>.<hex>`, or a payload of the wrong size.
    #[error("malformed")]
    Malformed,
    /// The signature does not match (another key, another purpose, or
    /// altered).
    #[error("bad signature")]
    BadMac,
    /// Signed correctly, but its time has passed.
    #[error("expired")]
    Expired,
}

/// A login code that passed [`UiLogin::verify_code`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedCode {
    /// The token the code was issued for.
    pub(crate) digest: TokenDigest,
}

/// A cookie value to hand out, with how long it lasts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IssuedSession {
    /// The cookie value.
    pub(crate) value: String,
    /// Its `Max-Age`.
    pub(crate) max_age: Seconds,
}

/// What [`UiLogin::verify_session`] decided about the cookie's end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Renewal {
    /// The cookie stays as it is.
    Keep,
    /// Set this cookie: same login, a later end.
    Reissue(IssuedSession),
}

/// A session that passed [`UiLogin::verify_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedSession {
    /// The token the session was made for.
    pub(crate) digest: TokenDigest,
    /// When the first login of this session happened.
    pub(crate) started_at: UnixTime,
    /// Whether to set a fresh cookie with this response.
    pub(crate) renewal: Renewal,
}

/// The secret and the policy as one value: what [`crate::auth::Access`]
/// carries when the view can sign in with a QR code.
#[derive(Debug, Clone)]
pub(crate) struct UiLogin {
    secret: UiSecret,
    policy: SessionPolicy,
}

impl UiLogin {
    pub(crate) fn new(secret: UiSecret, policy: SessionPolicy) -> Self {
        Self { secret, policy }
    }

    /// A login code for `digest`, valid for 300 seconds from `now`.
    pub(crate) fn issue_code(&self, digest: &TokenDigest, now: UnixTime) -> String {
        let expires_at = self.policy.code_expiry(now);
        let mut payload = Vec::with_capacity(CODE_PAYLOAD);
        payload.extend_from_slice(digest);
        payload.extend_from_slice(&expires_at.0.to_be_bytes());
        self.seal(CODE_LABEL, &payload)
    }

    /// The token a code was issued for, if the code is genuine and not yet
    /// expired (`now` before its end).
    pub(crate) fn verify_code(&self, code: &str, now: UnixTime) -> Result<VerifiedCode, Rejected> {
        let payload = self.open(CODE_LABEL, code)?;
        let (digest, rest) = split_digest(&payload, CODE_PAYLOAD)?;
        let expires_at = UnixTime(read_i64(rest).ok_or(Rejected::Malformed)?);
        if now >= expires_at {
            return Err(Rejected::Expired);
        }
        Ok(VerifiedCode { digest })
    }

    /// The session of a first login at `now` (`started_at` is `now`).
    pub(crate) fn start_session(&self, digest: &TokenDigest, now: UnixTime) -> IssuedSession {
        let expires_at = self.policy.session_expiry(now, now);
        self.issue_session(digest, now, expires_at, now)
    }

    /// The session a cookie holds, if it is genuine and not yet expired, with
    /// the decision whether to set a fresh cookie with this response.
    pub(crate) fn verify_session(
        &self,
        cookie: &str,
        now: UnixTime,
    ) -> Result<VerifiedSession, Rejected> {
        let payload = self.open(SESSION_LABEL, cookie)?;
        let (digest, rest) = split_digest(&payload, SESSION_PAYLOAD)?;
        let started_at = UnixTime(read_i64(rest).ok_or(Rejected::Malformed)?);
        let expires_at = UnixTime(read_i64(&rest[8..]).ok_or(Rejected::Malformed)?);
        if now >= expires_at {
            return Err(Rejected::Expired);
        }
        let renewal = match self.policy.renewal(started_at, expires_at, now) {
            RenewDecision::Keep => Renewal::Keep,
            RenewDecision::Extend(extended) => {
                Renewal::Reissue(self.issue_session(&digest, started_at, extended, now))
            }
        };
        Ok(VerifiedSession {
            digest,
            started_at,
            renewal,
        })
    }

    fn issue_session(
        &self,
        digest: &TokenDigest,
        started_at: UnixTime,
        expires_at: UnixTime,
        now: UnixTime,
    ) -> IssuedSession {
        let mut payload = Vec::with_capacity(SESSION_PAYLOAD);
        payload.extend_from_slice(digest);
        payload.extend_from_slice(&started_at.0.to_be_bytes());
        payload.extend_from_slice(&expires_at.0.to_be_bytes());
        IssuedSession {
            value: self.seal(SESSION_LABEL, &payload),
            max_age: now.until(expires_at),
        }
    }

    /// `hex(payload) "." hex(mac)`.
    fn seal(&self, label: &[u8], payload: &[u8]) -> String {
        let mac = self.secret.signer(label, payload).finalize().into_bytes();
        format!("{}.{}", hex_encode(payload), hex_encode(&mac))
    }

    /// The payload of a value made by [`UiLogin::seal`] under `label`. The
    /// order is the one in the module doc: length, split, decode, MAC; the
    /// payload is not looked at before the MAC has matched.
    fn open(&self, label: &[u8], value: &str) -> Result<Vec<u8>, Rejected> {
        if value.len() > MAX_VALUE_LEN {
            return Err(Rejected::Malformed);
        }
        let (payload_hex, mac_hex) = value.split_once('.').ok_or(Rejected::Malformed)?;
        let payload = hex_decode(payload_hex).ok_or(Rejected::Malformed)?;
        let mac = hex_decode(mac_hex).ok_or(Rejected::Malformed)?;
        self.secret
            .signer(label, &payload)
            .verify_slice(&mac)
            .map_err(|_| Rejected::BadMac)?;
        Ok(payload)
    }
}

/// digest (32) and expires_at (8).
const CODE_PAYLOAD: usize = 32 + 8;

/// digest (32), started_at (8) and expires_at (8).
const SESSION_PAYLOAD: usize = 32 + 8 + 8;

/// The digest at the front of an authenticated payload of `len` bytes, and
/// the rest.
fn split_digest(payload: &[u8], len: usize) -> Result<(TokenDigest, &[u8]), Rejected> {
    if payload.len() != len {
        return Err(Rejected::Malformed);
    }
    let (head, rest) = payload.split_at(32);
    let digest: TokenDigest = head.try_into().map_err(|_| Rejected::Malformed)?;
    Ok((digest, rest))
}

/// The first 8 bytes as a big-endian `i64`.
fn read_i64(bytes: &[u8]) -> Option<i64> {
    let head: [u8; 8] = bytes.get(..8)?.try_into().ok()?;
    Some(i64::from_be_bytes(head))
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

/// Hex of either case to bytes; `None` for an odd length or any other
/// character.
fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    let b = hex.as_bytes();
    if b.len() & 1 == 1 {
        return None;
    }
    let nibble = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    b.chunks(2)
        .map(|pair| Some(nibble(pair[0])? << 4 | nibble(pair[1])?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: UnixTime = UnixTime(1_000_000);

    fn secret(byte: &str) -> UiSecret {
        UiSecret::from_hex(&byte.repeat(32)).unwrap()
    }

    fn login() -> UiLogin {
        UiLogin::new(secret("ab"), SessionPolicy::new(7, 30).unwrap())
    }

    fn at(secs: i64) -> UnixTime {
        UnixTime::from_secs(secs)
    }

    fn digest() -> TokenDigest {
        [7u8; 32]
    }

    /// The value with one hex digit of its MAC changed.
    fn flip_mac(value: &str) -> String {
        let (payload, mac) = value.split_once('.').unwrap();
        let mut mac = mac.to_string();
        let first = mac.remove(0);
        mac.insert(0, if first == '0' { '1' } else { '0' });
        format!("{payload}.{mac}")
    }

    fn session_value(now: UnixTime) -> String {
        login().start_session(&digest(), now).value
    }

    // R1: a code is not a session, and a session is not a code.
    #[test]
    fn a_value_of_one_purpose_is_refused_as_the_other() {
        let l = login();
        let code = l.issue_code(&digest(), T0);
        let session = l.start_session(&digest(), T0).value;
        assert_eq!(l.verify_session(&code, T0).unwrap_err(), Rejected::BadMac);
        assert_eq!(l.verify_code(&session, T0).unwrap_err(), Rejected::BadMac);
        // each is accepted for its own purpose
        assert!(l.verify_code(&code, T0).is_ok());
        assert!(l.verify_session(&session, T0).is_ok());
    }

    // R2, R3: a code is valid until 300 seconds after it was issued.
    #[test]
    fn a_code_lasts_300_seconds() {
        let l = login();
        assert_eq!(
            SessionPolicy::new(7, 30).unwrap().code_expiry(T0),
            at(T0.as_secs() + 300)
        );
        let code = l.issue_code(&digest(), T0);
        let ok = l.verify_code(&code, at(T0.as_secs() + 299)).unwrap();
        assert_eq!(ok.digest, digest());
        assert_eq!(
            l.verify_code(&code, at(T0.as_secs() + 300)).unwrap_err(),
            Rejected::Expired
        );
        assert_eq!(
            l.verify_code(&code, at(T0.as_secs() + 9_999)).unwrap_err(),
            Rejected::Expired
        );
    }

    // R2: a changed MAC is refused.
    #[test]
    fn a_code_with_an_altered_mac_is_refused() {
        let l = login();
        let code = l.issue_code(&digest(), T0);
        assert_eq!(
            l.verify_code(&flip_mac(&code), T0).unwrap_err(),
            Rejected::BadMac
        );
    }

    #[test]
    fn a_value_signed_with_another_secret_is_refused() {
        let other = UiLogin::new(secret("cd"), SessionPolicy::new(7, 30).unwrap());
        let code = other.issue_code(&digest(), T0);
        assert_eq!(
            login().verify_code(&code, T0).unwrap_err(),
            Rejected::BadMac
        );
    }

    #[test]
    fn an_altered_payload_is_refused() {
        let l = login();
        let code = l.issue_code(&digest(), T0);
        let (payload, mac) = code.split_once('.').unwrap();
        // the digest's first byte 07 becomes 08, the MAC is kept
        let forged = format!("08{}.{mac}", &payload[2..]);
        assert_eq!(l.verify_code(&forged, T0).unwrap_err(), Rejected::BadMac);
    }

    // R4: the end of a session is cut at started_at + max.
    #[test]
    fn a_session_end_is_cut_at_the_maximum() {
        let p = SessionPolicy::new(7, 30).unwrap();
        let start = T0;
        // far from the maximum: now + 7 days
        assert_eq!(
            p.session_expiry(start, start),
            at(start.as_secs() + 7 * DAY)
        );
        // 28 days in: now + 7 days would pass day 30, so it is day 30
        let late = at(start.as_secs() + 28 * DAY);
        assert_eq!(
            p.session_expiry(start, late),
            at(start.as_secs() + 30 * DAY)
        );
        // exactly at the point where the two ends agree
        let edge = at(start.as_secs() + 23 * DAY);
        assert_eq!(
            p.session_expiry(start, edge),
            at(start.as_secs() + 30 * DAY)
        );
        let before_edge = at(start.as_secs() + 22 * DAY);
        assert_eq!(
            p.session_expiry(start, before_edge),
            at(start.as_secs() + 29 * DAY)
        );
    }

    // R5: extended in the second half, never past the maximum.
    #[test]
    fn a_session_is_extended_in_its_second_half_only() {
        let p = SessionPolicy::new(7, 30).unwrap();
        let start = T0;
        let ends = at(start.as_secs() + 7 * DAY);
        // 3 days in: 4 days left, more than half of 7
        assert_eq!(
            p.renewal(start, ends, at(start.as_secs() + 3 * DAY)),
            RenewDecision::Keep
        );
        // exactly half left (3.5 days): kept
        assert_eq!(
            p.renewal(start, ends, at(start.as_secs() + 7 * DAY - 7 * DAY / 2)),
            RenewDecision::Keep
        );
        // 4 days in: 3 days left, less than half: extended to now + 7 days
        let now = at(start.as_secs() + 4 * DAY);
        assert_eq!(
            p.renewal(start, ends, now),
            RenewDecision::Extend(at(now.as_secs() + 7 * DAY))
        );
    }

    #[test]
    fn an_extension_keeps_started_at_and_stops_at_the_maximum() {
        let l = login();
        let start = T0;
        // a session that began 28 days ago and ends in 1 day
        let cookie = {
            let p = SessionPolicy::new(7, 30).unwrap();
            let ends = p.session_expiry(start, at(start.as_secs() + 21 * DAY));
            assert_eq!(ends, at(start.as_secs() + 28 * DAY));
            l.issue_session(&digest(), start, ends, at(start.as_secs() + 21 * DAY))
                .value
        };
        let now = at(start.as_secs() + 27 * DAY);
        let v = l.verify_session(&cookie, now).unwrap();
        assert_eq!(v.started_at, start);
        let Renewal::Reissue(next) = v.renewal else {
            panic!("expected a reissue");
        };
        // the new end is the maximum, not now + 7 days
        assert_eq!(next.max_age.as_secs(), 3 * DAY);
        // the reissued cookie holds the same started_at
        let again = l.verify_session(&next.value, now).unwrap();
        assert_eq!(again.started_at, start);
        // at the maximum there is nothing more to give: kept, then refused
        let near_end = at(start.as_secs() + 30 * DAY - 10);
        let v = l.verify_session(&next.value, near_end).unwrap();
        assert_eq!(v.renewal, Renewal::Keep);
        assert_eq!(
            l.verify_session(&next.value, at(start.as_secs() + 30 * DAY))
                .unwrap_err(),
            Rejected::Expired
        );
        // and a session already past the maximum is refused outright
        assert_eq!(
            l.verify_session(&cookie, at(start.as_secs() + 31 * DAY))
                .unwrap_err(),
            Rejected::Expired
        );
    }

    // R6: a session is valid until its end, and not altered.
    #[test]
    fn a_session_is_valid_until_its_end() {
        let l = login();
        let cookie = session_value(T0);
        let last = at(T0.as_secs() + 7 * DAY - 1);
        assert!(l.verify_session(&cookie, last).is_ok());
        assert_eq!(
            l.verify_session(&cookie, at(T0.as_secs() + 7 * DAY))
                .unwrap_err(),
            Rejected::Expired
        );
        assert_eq!(
            l.verify_session(&flip_mac(&cookie), T0).unwrap_err(),
            Rejected::BadMac
        );
        let v = l.verify_session(&cookie, T0).unwrap();
        assert_eq!(v.digest, digest());
        assert_eq!(v.started_at, T0);
        assert_eq!(v.renewal, Renewal::Keep);
    }

    #[test]
    fn a_new_session_has_the_full_lifetime_as_max_age() {
        let issued = login().start_session(&digest(), T0);
        assert_eq!(issued.max_age.as_secs(), 7 * DAY);
    }

    // Parsing order: the length bound comes first, and nothing is read
    // before the MAC matches.
    #[test]
    fn malformed_values_are_refused_without_reading_them() {
        let l = login();
        let good = l.issue_code(&digest(), T0);
        let long = format!("{good}{}", "0".repeat(MAX_VALUE_LEN));
        for bad in ["", "zz.zz", "00", "0.0", "00.0", "00.00.00", long.as_str()] {
            assert_eq!(
                l.verify_code(bad, T0).unwrap_err(),
                Rejected::Malformed,
                "{bad}"
            );
            assert_eq!(
                l.verify_session(bad, T0).unwrap_err(),
                Rejected::Malformed,
                "{bad}"
            );
        }
        // well formed, wrong MAC: not Malformed
        for unsigned in [".", "00.00"] {
            assert_eq!(
                l.verify_code(unsigned, T0).unwrap_err(),
                Rejected::BadMac,
                "{unsigned}"
            );
        }
    }

    #[test]
    fn a_correctly_signed_payload_of_the_wrong_size_is_malformed() {
        let l = login();
        // signed with the right key and label, but one byte short
        let payload = [1u8; CODE_PAYLOAD - 1];
        let value = l.seal(CODE_LABEL, &payload);
        assert_eq!(l.verify_code(&value, T0).unwrap_err(), Rejected::Malformed);
    }

    #[test]
    fn a_value_signed_with_the_digest_as_key_is_refused() {
        // the token table holds digests; a cookie keyed by one must not pass
        let digest = digest();
        let forged = {
            let mut payload = Vec::new();
            payload.extend_from_slice(&digest);
            payload.extend_from_slice(&T0.as_secs().to_be_bytes());
            payload.extend_from_slice(&at(T0.as_secs() + DAY).as_secs().to_be_bytes());
            let mut mac = HmacSha256::new_from_slice(&digest).unwrap();
            mac.update(SESSION_LABEL);
            mac.update(&payload);
            format!(
                "{}.{}",
                hex_encode(&payload),
                hex_encode(&mac.finalize().into_bytes())
            )
        };
        assert_eq!(
            login().verify_session(&forged, T0).unwrap_err(),
            Rejected::BadMac
        );
    }

    // R8: what is refused at start-up.
    #[test]
    fn lifetimes_are_checked() {
        assert_eq!(
            SessionPolicy::new(0, 30).unwrap_err(),
            PolicyError::LifetimeTooShort
        );
        assert_eq!(
            SessionPolicy::new(7, 6).unwrap_err(),
            PolicyError::MaxBelowLifetime
        );
        assert!(SessionPolicy::new(1, 1).is_ok());
        assert!(SessionPolicy::new(7, 30).is_ok());
    }

    #[test]
    fn a_secret_must_be_32_bytes_of_hex() {
        assert_eq!(
            UiSecret::from_hex(&"ab".repeat(31)).unwrap_err(),
            SecretError::TooShort
        );
        assert_eq!(UiSecret::from_hex("").unwrap_err(), SecretError::TooShort);
        assert_eq!(
            UiSecret::from_hex(&"zz".repeat(32)).unwrap_err(),
            SecretError::NotHex
        );
        // an odd number of digits
        assert_eq!(
            UiSecret::from_hex(&"a".repeat(65)).unwrap_err(),
            SecretError::NotHex
        );
        assert!(UiSecret::from_hex(&"AB".repeat(32)).is_ok());
        assert!(UiSecret::from_hex(&"ab".repeat(33)).is_ok());
    }

    #[test]
    fn a_secret_does_not_show_in_debug() {
        let text = format!("{:?}", login());
        assert!(text.contains("<set>"), "{text}");
        assert!(!text.contains("abab"), "{text}");
    }

    #[test]
    fn hex_round_trips() {
        let bytes: Vec<u8> = (0..=255).collect();
        assert_eq!(hex_decode(&hex_encode(&bytes)).unwrap(), bytes);
        assert_eq!(hex_decode("0A0b").unwrap(), [0x0a, 0x0b]);
        assert!(hex_decode("0").is_none());
        assert!(hex_decode("0g").is_none());
    }
}
