//! Whether a body holds a secret that `watch` must not send.
//!
//! Only secrets **of a fixed shape** are found: a private key in a PEM block,
//! a token of notelet itself (`nlt_` and 64 hex digits), a GitHub, AWS (access
//! key id), Slack (`xox*-` and `xapp-`) or `sk-` token, and a connection URL
//! with a password (`scheme://user:password@host`). A password written in
//! prose, or a token of another shape, passes. The answer is the kind only:
//! neither the value, nor a part of it, nor the line it is on leaves this
//! module.
//!
//! A private key is told by the whole marker that opens it: five dashes,
//! `BEGIN` and a space, a label that is `PRIVATE KEY` alone or after words of
//! upper-case letters and digits (`BLOCK` may follow it), and five dashes at
//! once. No line of the key is asked for, so a key folded to one line, or
//! written with `\n` as two characters, is found too. A pattern with other
//! characters where the label is (a character class of a regular expression,
//! say) is not one. A text that writes the whole marker out is one, also when
//! it only searches for it. The marker of a public key or a certificate is not
//! one.
//!
//! A URL whose host is loopback (`localhost` in any case, an IPv4 address in
//! `127.0.0.0/8`, or `[::1]`) is not one of them: such a password is that of a
//! throwaway database of this machine, which nobody else can reach, and many
//! scripts hold one. A host that is only partly the same
//! (`localhost.example.com`), or a list of hosts, is not loopback.
//!
//! An `sk-` token is one that has, after the prefix, a run of 20 or more
//! letters and digits with no `-` or `_` in it and at least one digit in it. A
//! random key has such a run (one in lower-case hex too); a kebab-case name
//! does not.

use std::net::Ipv4Addr;

use crate::auth::TOKEN_PREFIX;

/// The shape that was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    PrivateKey,
    NoteletToken,
    GithubToken,
    AwsAccessKeyId,
    SlackToken,
    ApiKey,
    UrlPassword,
}

impl std::fmt::Display for SecretKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::PrivateKey => "private key",
            Self::NoteletToken => "notelet token",
            Self::GithubToken => "GitHub token",
            Self::AwsAccessKeyId => "AWS access key id",
            Self::SlackToken => "Slack token",
            Self::ApiKey => "API key (sk-)",
            Self::UrlPassword => "URL with a password",
        })
    }
}

/// The first kind of secret found in `text`, if any.
pub fn find_secret(text: &str) -> Option<SecretKind> {
    if has_private_key(text) {
        return Some(SecretKind::PrivateKey);
    }
    if has_token(
        text,
        TOKEN_PREFIX,
        |b| b.is_ascii_hexdigit(),
        |r| r.len() >= 64,
    ) {
        return Some(SecretKind::NoteletToken);
    }
    let github = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"]
        .iter()
        .any(|p| has_token(text, p, |b| b.is_ascii_alphanumeric(), |r| r.len() >= 36))
        || has_token(
            text,
            "github_pat_",
            |b| b.is_ascii_alphanumeric() || b == b'_',
            |r| r.len() >= 22,
        );
    if github {
        return Some(SecretKind::GithubToken);
    }
    let aws = ["AKIA", "ASIA"].iter().any(|p| {
        has_token(
            text,
            p,
            |b| b.is_ascii_alphanumeric(),
            |r| {
                r.len() == 16
                    && r.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            },
        )
    });
    if aws {
        return Some(SecretKind::AwsAccessKeyId);
    }
    let slack = ["xoxa-", "xoxb-", "xoxp-", "xoxr-", "xoxs-", "xapp-"]
        .iter()
        .any(|p| {
            has_token(
                text,
                p,
                |b| b.is_ascii_alphanumeric() || b == b'-',
                |r| r.len() >= 10,
            )
        });
    if slack {
        return Some(SecretKind::SlackToken);
    }
    // `-` and `_` belong to keys too (`sk-proj-...`): look for one long run
    // between them
    let api = has_token(
        text,
        "sk-",
        |b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_',
        |r| {
            r.split(['-', '_'])
                .any(|run| run.len() >= 20 && run.bytes().any(|b| b.is_ascii_digit()))
        },
    );
    if api {
        return Some(SecretKind::ApiKey);
    }
    has_url_password(text).then_some(SecretKind::UrlPassword)
}

/// Whether the marker that opens a private key occurs (see the module doc).
fn has_private_key(text: &str) -> bool {
    const BEGIN: &str = "-----BEGIN ";
    text.match_indices(BEGIN).any(|(at, _)| {
        let rest = &text[at + BEGIN.len()..];
        let end = rest
            .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == ' '))
            .unwrap_or(rest.len());
        let (label, close) = rest.split_at(end);
        close.starts_with("-----")
            && label
                .strip_suffix(" BLOCK")
                .unwrap_or(label)
                .strip_suffix("PRIVATE KEY")
                .is_some_and(|words| words.is_empty() || words.ends_with(' '))
    })
}

/// Whether `prefix` occurs at a word start, followed by a run of `body` bytes
/// that `accept` takes.
fn has_token(
    text: &str,
    prefix: &str,
    body: impl Fn(u8) -> bool,
    accept: impl Fn(&str) -> bool,
) -> bool {
    text.match_indices(prefix).any(|(at, _)| {
        let starts_a_word = !text[..at]
            .bytes()
            .next_back()
            .is_some_and(|b| b.is_ascii_alphanumeric());
        let rest = &text[at + prefix.len()..];
        let end = rest.bytes().position(|b| !body(b)).unwrap_or(rest.len());
        // `body` takes ASCII bytes only, so `end` is a char boundary
        starts_a_word && accept(&rest[..end])
    })
}

fn has_url_password(text: &str) -> bool {
    text.match_indices("://").any(|(at, sep)| {
        let has_scheme = text[..at]
            .bytes()
            .next_back()
            .is_some_and(|b| b.is_ascii_alphanumeric());
        let rest = &text[at + sep.len()..];
        let authority = rest
            .split(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '`' | '<' | '>')
            })
            .next()
            .unwrap_or_default();
        has_scheme
            && authority
                .rsplit_once('@')
                .is_some_and(|(userinfo, address)| {
                    userinfo
                        .split_once(':')
                        .is_some_and(|(_, password)| !password.is_empty())
                        && !is_loopback(address)
                })
    })
}

/// Whether `address` (`host` or `host:port`) is on this machine only.
fn is_loopback(address: &str) -> bool {
    // `host:port,host:port` names more than the first host
    if address.contains(',') {
        return false;
    }
    if let Some(port) = address.strip_prefix("[::1]") {
        return port.is_empty() || port.starts_with(':');
    }
    let host = address.split_once(':').map_or(address, |(host, _)| host);
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}
