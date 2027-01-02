//! Value types. Validation lives here so that every adapter and transport
//! sees the same rules; nothing in this module performs I/O.
//!
//! Times are [`jiff::Timestamp`]. Serialized, one is an RFC 3339 string in
//! UTC ending in `Z`, with no trailing zeros in the fraction of a second.
//! 0.13 wrote the fraction with 0, 3, 6 or 9 digits; both forms are read.

use jiff::tz::Offset;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// A validated note path: slash-separated segments of `[A-Za-z0-9._-]`,
/// no empty segment, no `.` or `..`, at most [`NotePath::MAX_LEN`] bytes.
///
/// The path is the identity of a note inside its space (a note is keyed by
/// space and path; the path is never an attribute that changes, which is why
/// it stays the key and gets no surrogate). The tree it suggests
/// (`projects/<repo>/journal.md`) is a convention enforced by nothing but
/// the prefix listing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NotePath(String);

impl NotePath {
    /// Upper bound on the byte length of a path.
    pub const MAX_LEN: usize = 512;

    /// Validate `raw` as a path.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        if raw.is_empty() {
            return Err(CoreError::InvalidPath("empty".into()));
        }
        if raw.len() > Self::MAX_LEN {
            return Err(CoreError::InvalidPath(format!(
                "longer than {} bytes",
                Self::MAX_LEN
            )));
        }
        for seg in raw.split('/') {
            check_segment(seg, raw)?;
        }
        Ok(Self(raw.to_string()))
    }

    /// The path as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume into the underlying string.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Display for NotePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn check_segment(seg: &str, whole: &str) -> Result<(), CoreError> {
    if seg.is_empty() {
        return Err(CoreError::InvalidPath(format!(
            "empty segment in {whole:?}"
        )));
    }
    if seg == "." || seg == ".." {
        return Err(CoreError::InvalidPath(format!(
            "segment {seg:?} not allowed in {whole:?}"
        )));
    }
    if let Some(c) = seg
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    {
        return Err(CoreError::InvalidPath(format!(
            "character {c:?} not allowed in {whole:?}"
        )));
    }
    Ok(())
}

/// The name of a space: `[a-z0-9][a-z0-9-]{0,31}`, so one to
/// [`SpaceName::MAX_LEN`] bytes of lowercase ASCII letters, digits and `-`,
/// not starting with `-`.
///
/// The name is how people and configuration refer to a space; it is unique
/// and can be changed by a rename, which is why it is not the identity (that
/// is the [`SpaceId`]). This constructor is the only place that decides
/// whether a string is a space name. The Postgres `CHECK` on `spaces.name`
/// repeats the same rule as a last line of defence for the database, not as
/// a second decision point: nothing builds a name from a database value
/// without this constructor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpaceName(String);

impl SpaceName {
    /// Upper bound on the byte length of a name.
    pub const MAX_LEN: usize = 32;

    /// Validate `raw` as a space name; a failure is
    /// [`CoreError::InvalidSpaceName`].
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        if raw.is_empty() {
            return Err(CoreError::InvalidSpaceName("empty".into()));
        }
        if raw.len() > Self::MAX_LEN {
            return Err(CoreError::InvalidSpaceName(format!(
                "longer than {} bytes",
                Self::MAX_LEN
            )));
        }
        if let Some(c) = raw
            .chars()
            .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-'))
        {
            return Err(CoreError::InvalidSpaceName(format!(
                "character {c:?} not allowed in {raw:?} (lowercase letters, digits and '-')"
            )));
        }
        if raw.starts_with('-') {
            return Err(CoreError::InvalidSpaceName(format!(
                "{raw:?} must not start with '-'"
            )));
        }
        Ok(Self(raw.to_string()))
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume into the underlying string.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Display for SpaceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The identity of a space: a surrogate number the store assigns when the
/// space is created and never changes, whatever the space is renamed to.
///
/// The core never makes one up. It has no invariant beyond "the store gave
/// it out", so a transport that learns an id from another notelet may build
/// one with [`SpaceId::new`]; that only names a space, it opens nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpaceId(i64);

impl SpaceId {
    /// The id the store reported.
    pub fn new(id: i64) -> Self {
        Self(id)
    }

    /// The number.
    pub fn get(self) -> i64 {
        self.0
    }
}

impl std::fmt::Display for SpaceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A space as the store reports it: its identity and its current name. What
/// a caller shows when it needs to say which space it is in. The name is
/// current as of the call that returned the value; a rename afterwards does
/// not change a value already handed out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Space {
    pub id: SpaceId,
    pub name: SpaceName,
}

/// Validate a listing prefix. A prefix is looser than a path: it may end in
/// the middle of a segment (`projects/x`) or with a slash, and may be
/// empty (everything). Only the character set is checked.
pub fn validate_prefix(raw: &str) -> Result<(), CoreError> {
    if raw.len() > NotePath::MAX_LEN {
        return Err(CoreError::InvalidPath(format!(
            "prefix longer than {} bytes",
            NotePath::MAX_LEN
        )));
    }
    if let Some(c) = raw
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')))
    {
        return Err(CoreError::InvalidPath(format!(
            "character {c:?} not allowed in prefix {raw:?}"
        )));
    }
    if raw.contains("/../") || raw.starts_with("../") || raw.ends_with("/..") || raw == ".." {
        return Err(CoreError::InvalidPath(format!(
            "'..' not allowed in prefix {raw:?}"
        )));
    }
    Ok(())
}

/// A note as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub path: NotePath,
    pub body: String,
    pub version: i64,
    pub updated_at: Timestamp,
    pub updated_by: String,
}

/// A note without its body, for listings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteMeta {
    pub path: NotePath,
    pub version: i64,
    pub updated_at: Timestamp,
    pub updated_by: String,
    /// Body length in bytes (UTF-8).
    pub size: i64,
}

/// What a write (`put`, `append`, `delete`) reports back: enough for the
/// caller to verify the round trip without reading the body again. For
/// `delete` it describes the removed note (its last version, size and
/// SHA-256), which is also what `history` now holds as the newest revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteOutcome {
    pub path: NotePath,
    pub version: i64,
    pub updated_at: Timestamp,
    /// Body length in bytes (UTF-8) after the write.
    pub size: i64,
    /// Hex SHA-256 of the body after the write.
    pub sha256: String,
    /// `false` when a `put` carried a body identical to the current one and
    /// therefore changed nothing (no version bump, no revision).
    pub changed: bool,
}

impl WriteOutcome {
    /// Describe `note` as the result of a write.
    pub fn of(note: &Note, changed: bool) -> Self {
        Self {
            path: note.path.clone(),
            version: note.version,
            updated_at: note.updated_at,
            size: note.body.len() as i64,
            sha256: sha256_hex(&note.body),
            changed,
        }
    }
}

/// How much of a note's body a read returns: the last `lines` lines, then
/// at most `max_bytes` bytes of that. Either bound may be absent; with
/// neither, the whole body. Both must be at least 1 when given.
///
/// `lines` selects and `max_bytes` caps. The cut is [`tail_start`], a pure
/// function, so every adapter and transport cuts identically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tail {
    lines: Option<u32>,
    max_bytes: Option<u32>,
}

impl Tail {
    /// Validate the two bounds; a zero is [`CoreError::InvalidTail`].
    pub fn new(lines: Option<u32>, max_bytes: Option<u32>) -> Result<Self, CoreError> {
        if lines == Some(0) {
            return Err(CoreError::InvalidTail(
                "tail_lines must be at least 1".into(),
            ));
        }
        if max_bytes == Some(0) {
            return Err(CoreError::InvalidTail(
                "max_bytes must be at least 1".into(),
            ));
        }
        Ok(Self { lines, max_bytes })
    }

    /// The whole body (no bound).
    pub fn whole() -> Self {
        Self::default()
    }

    /// The line bound, if any.
    pub fn lines(&self) -> Option<u32> {
        self.lines
    }

    /// The byte bound, if any.
    pub fn max_bytes(&self) -> Option<u32> {
        self.max_bytes
    }
}

/// The byte offset in `body` where the part selected by `tail` starts
/// (`0` = the whole body). Always a char boundary.
///
/// 1. `lines = L`: lines are those of [`Lines`] (one trailing `\n` does not
///    start a line), so `"a\nb\nc\n"` with `L = 1` starts at `"c\n"`. The
///    start is the first byte of the L-th line from the end; when the body
///    has no more than L lines it is `0`.
/// 2. `max_bytes = M`, when what remains is longer than M: let `s = n - M`.
///    If `s` is `0` or the byte before it is `\n`, the window already starts
///    on a line and `s` is kept. Otherwise `s` moves to just after the first
///    `\n` at or after it, provided that is still inside the body. With no
///    such `\n`, or only the body's last byte, the window is the end of one
///    line longer than M and `s` moves to the next char boundary instead, so
///    the result is valid UTF-8 but begins mid-line. A non-empty body
///    yields a non-empty result unless `max_bytes` is smaller than the UTF-8
///    width of the body's last character, in which case the result is empty
///    (and `truncated`).
pub fn tail_start(body: &str, tail: &Tail) -> usize {
    let bytes = body.as_bytes();
    let n = bytes.len();
    let mut start = 0;
    if let Some(wanted) = tail.lines {
        start = Lines::start_of_last(body, wanted);
    }
    if let Some(max) = tail.max_bytes {
        let max = max as usize;
        if n - start > max {
            let mut s = n - max;
            if s > 0 && bytes[s - 1] != b'\n' {
                match bytes[s..].iter().position(|&b| b == b'\n') {
                    Some(off) if s + off + 1 < n => s += off + 1,
                    _ => {
                        while !body.is_char_boundary(s) {
                            s += 1;
                        }
                    }
                }
            }
            start = s;
        }
    }
    start
}

/// The lines of a body: the one definition of "a line" in notelet.
///
/// A body is split on `\n`. One trailing `\n` does not start a new line (the
/// count is that of [`str::lines`]); a `\r` stays in the content of its line.
/// An empty body has no lines. Everything that numbers or cuts lines
/// ([`tail_start`], [`excerpt_span`], and the browser view's `#L<a>-L<b>`
/// references and code view in `notelet-mcp`) asks this type, so they cannot
/// disagree. Line numbers are 1-based.
#[derive(Debug, Clone)]
pub struct Lines<'a> {
    body: &'a str,
    /// Byte offset of the first byte of each line.
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    /// Index the lines of `body`.
    pub fn of(body: &'a str) -> Self {
        let mut starts = Vec::new();
        if !body.is_empty() {
            starts.push(0);
            let n = body.len();
            for (i, b) in body.bytes().enumerate() {
                if b == b'\n' && i + 1 < n {
                    starts.push(i + 1);
                }
            }
        }
        Self { body, starts }
    }

    /// The byte offset where the last `n` lines of `body` start: `0` when the
    /// body has no more than `n` lines, otherwise the start of line
    /// `count - n + 1`; for `n = 0` the end of the body (no line). It follows
    /// the definition of this type exactly (one trailing `\n` starts no
    /// line), but scans backward from the end and builds no index, so reading
    /// the tail of a long note costs only the tail. A test pins it against
    /// [`Lines::of`] and [`Lines::span`].
    pub fn start_of_last(body: &str, n: u32) -> usize {
        let bytes = body.as_bytes();
        if n == 0 {
            return bytes.len();
        }
        // A `\n` at `i` starts line `i + 1` only when something follows it, so
        // a final `\n` is not looked at.
        let end = if bytes.last() == Some(&b'\n') {
            bytes.len() - 1
        } else {
            bytes.len()
        };
        let mut seen = 0u32;
        for i in (0..end).rev() {
            if bytes[i] == b'\n' {
                seen += 1;
                if seen == n {
                    return i + 1;
                }
            }
        }
        0
    }

    /// The number of lines (0 for an empty body).
    pub fn count(&self) -> u32 {
        u32::try_from(self.starts.len()).unwrap_or(u32::MAX)
    }

    /// The 1-based number of the line holding the byte at `byte_offset`
    /// (an offset past the end is on the last line; an empty body answers 1).
    pub fn line_at(&self, byte_offset: usize) -> u32 {
        let before = self.starts.partition_point(|&s| s <= byte_offset);
        u32::try_from(before.max(1)).unwrap_or(u32::MAX)
    }

    /// The bytes from the start of line `first` to the end of line `last`,
    /// the `\n` ending `last` included when it has one. `None` when
    /// `first` is 0, `first > last` or `last` is past the last line; never
    /// panics.
    pub fn span(&self, first: u32, last: u32) -> Option<std::ops::Range<usize>> {
        if first == 0 || first > last || last > self.count() {
            return None;
        }
        let start = self.starts[first as usize - 1];
        let end = self
            .starts
            .get(last as usize)
            .copied()
            .unwrap_or(self.body.len());
        Some(start..end)
    }

    /// Line `n` as shown: without its `\n` and the `\r` just before that
    /// `\n` (the same text as the matching item of [`str::lines`]). `None`
    /// when there is no line `n`.
    pub fn text(&self, n: u32) -> Option<&'a str> {
        let line = &self.body[self.span(n, n)?];
        Some(match line.strip_suffix('\n') {
            Some(l) => l.strip_suffix('\r').unwrap_or(l),
            None => line,
        })
    }
}

/// A 1-based, inclusive range of lines. At least one end is given: a missing
/// `first` is line 1, a missing `last` is the last line of the note. A zero,
/// or `first` after `last`, is refused by [`LineRange::new`]; whether the
/// range lies inside a particular note is decided by [`excerpt_span`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    first: Option<u32>,
    last: Option<u32>,
}

impl LineRange {
    /// Validate the range; a failure is [`CoreError::InvalidLines`].
    pub fn new(first: Option<u32>, last: Option<u32>) -> Result<Self, CoreError> {
        if first.is_none() && last.is_none() {
            return Err(CoreError::InvalidLines(
                "first_line or last_line is required".into(),
            ));
        }
        if first == Some(0) {
            return Err(CoreError::InvalidLines(
                "first_line must be at least 1".into(),
            ));
        }
        if last == Some(0) {
            return Err(CoreError::InvalidLines(
                "last_line must be at least 1".into(),
            ));
        }
        if let (Some(f), Some(l)) = (first, last) {
            if f > l {
                return Err(CoreError::InvalidLines(format!(
                    "first_line {f} is after last_line {l}"
                )));
            }
        }
        Ok(Self { first, last })
    }

    /// The first line asked for, if given.
    pub fn first(&self) -> Option<u32> {
        self.first
    }

    /// The last line asked for, if given.
    pub fn last(&self) -> Option<u32> {
        self.last
    }
}

/// Which part of a body a read returns: the end ([`Tail`]) or a range of
/// lines ([`LineRange`]). Built by [`Excerpt::parse`], applied by
/// [`NoteView::of`] through [`excerpt_span`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Excerpt {
    /// The end of the body.
    Tail(Tail),
    /// The lines `first..=last`.
    Lines(LineRange),
}

impl Excerpt {
    /// The whole body.
    pub fn whole() -> Self {
        Excerpt::Tail(Tail::whole())
    }

    /// Decide whether a read's arguments are a valid excerpt, and which:
    /// this is the only place that judges the combination. Line arguments
    /// together with `tail_lines` or `max_bytes` are refused
    /// ([`CoreError::InvalidLines`]); line arguments alone go through
    /// [`LineRange::new`]; otherwise [`Tail::new`].
    pub fn parse(req: &ReadRequest) -> Result<Self, CoreError> {
        let has_lines = req.first_line.is_some() || req.last_line.is_some();
        let has_tail = req.tail_lines.is_some() || req.max_bytes.is_some();
        if has_lines && has_tail {
            return Err(CoreError::InvalidLines(
                "first_line and last_line cannot be combined with tail_lines or max_bytes".into(),
            ));
        }
        if has_lines {
            Ok(Excerpt::Lines(LineRange::new(
                req.first_line,
                req.last_line,
            )?))
        } else {
            Ok(Excerpt::Tail(Tail::new(req.tail_lines, req.max_bytes)?))
        }
    }

    /// The tail when this excerpt is one: what a remote notelet can be asked
    /// for directly. `None` for a line range.
    pub fn as_tail(&self) -> Option<&Tail> {
        match self {
            Excerpt::Tail(t) => Some(t),
            Excerpt::Lines(_) => None,
        }
    }
}

/// The raw arguments of a read, as a transport received them. No invariant
/// of its own: [`Excerpt::parse`] judges them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReadRequest {
    pub tail_lines: Option<u32>,
    pub max_bytes: Option<u32>,
    pub first_line: Option<u32>,
    pub last_line: Option<u32>,
}

/// The byte range of `body` that `excerpt` selects. The only place that
/// decides what part of a body a read returns, and (for a line range)
/// whether the range lies inside the note; only [`NoteView::of`] calls it.
///
/// A tail is `tail_start(body, tail)..len`. A line range is resolved with
/// [`Lines`]: `first` defaults to 1, `last` to the number of lines. A `first`
/// or `last` past the last line is [`CoreError::InvalidLines`], and the
/// message says how many lines the note has; a note with no lines (an empty
/// body) has no range inside it.
pub fn excerpt_span(body: &str, excerpt: &Excerpt) -> Result<std::ops::Range<usize>, CoreError> {
    match excerpt {
        Excerpt::Tail(tail) => Ok(tail_start(body, tail)..body.len()),
        Excerpt::Lines(range) => {
            let lines = Lines::of(body);
            let count = lines.count();
            let first = range.first.unwrap_or(1);
            let last = range.last.unwrap_or(count);
            lines.span(first, last).ok_or_else(|| {
                let asked = match (range.first, range.last) {
                    (Some(f), Some(l)) => format!("lines {f}-{l}"),
                    (Some(f), None) => format!("lines from {f}"),
                    (None, Some(l)) => format!("lines up to {l}"),
                    (None, None) => "lines".to_string(),
                };
                CoreError::InvalidLines(format!(
                    "{asked} are outside the note: it has {count} {}",
                    if count == 1 { "line" } else { "lines" }
                ))
            })
        }
    }
}

/// A note as a read returns it: the body may be a part (see [`Excerpt`]).
/// `size` is the byte length of the **whole** body (the number `note_list`
/// reports) and `truncated` says the body is only a part of it: the end for a
/// [`Tail`], any lines for a [`LineRange`]. A truncated body must never be
/// written back with `put`: it would replace the whole note with the
/// fragment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteView {
    pub path: NotePath,
    pub body: String,
    pub version: i64,
    pub updated_at: Timestamp,
    pub updated_by: String,
    /// Body length in bytes (UTF-8) of the whole note, not of `body`.
    pub size: i64,
    /// `true` when `body` is only a part of the note (not `0..len`).
    pub truncated: bool,
}

impl NoteView {
    /// View `note` through `excerpt`. The span comes from [`excerpt_span`]
    /// and nothing else cuts a body; a line range outside the note is
    /// [`CoreError::InvalidLines`]. `truncated` is "the body returned is not
    /// the whole body".
    pub fn of(note: Note, excerpt: &Excerpt) -> Result<Self, CoreError> {
        let size = note.body.len();
        let span = excerpt_span(&note.body, excerpt)?;
        let truncated = !(span.start == 0 && span.end == size);
        let body = if truncated {
            note.body[span].to_string()
        } else {
            note.body
        };
        Ok(Self {
            path: note.path,
            body,
            version: note.version,
            updated_at: note.updated_at,
            updated_by: note.updated_by,
            size: size as i64,
            truncated,
        })
    }
}

/// A revision without its body, for `history` when bodies are not wanted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionMeta {
    pub path: NotePath,
    pub version: i64,
    pub updated_at: Timestamp,
    pub updated_by: String,
    /// Body length in bytes (UTF-8).
    pub size: i64,
}

/// Hex SHA-256 of `body`.
pub fn sha256_hex(body: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(body.as_bytes()))
}

/// A body that a `put` replaced or a `delete` removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub path: NotePath,
    pub version: i64,
    pub body: String,
    pub updated_at: Timestamp,
    pub updated_by: String,
}

/// A search result: where the text was found and a window around the hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub path: NotePath,
    pub snippet: String,
    pub updated_at: Timestamp,
}

/// One entry of a dump: path and full body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DumpEntry {
    pub path: NotePath,
    pub body: String,
}

/// The columns a filter may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Path,
    UpdatedAt,
    UpdatedBy,
}

impl Field {
    /// Parse the wire name (`path` / `updated_at` / `updated_by`).
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        match s {
            "path" => Ok(Self::Path),
            "updated_at" => Ok(Self::UpdatedAt),
            "updated_by" => Ok(Self::UpdatedBy),
            other => Err(CoreError::InvalidFilter(format!(
                "unknown field {other:?} (path | updated_at | updated_by)"
            ))),
        }
    }

    /// The SQL column name. Identifiers come only from this allowlist;
    /// user input never reaches the SQL text.
    pub fn column(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::UpdatedAt => "updated_at",
            Self::UpdatedBy => "updated_by",
        }
    }
}

/// The comparison operators a filter may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Eq,
    Ne,
    Like,
    ILike,
    Gt,
    Lt,
    Gte,
    Lte,
}

impl Op {
    /// Parse the wire name (`eq` / `ne` / `like` / `ilike` / `gt` / `lt` / `gte` / `lte`).
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        match s {
            "eq" => Ok(Self::Eq),
            "ne" => Ok(Self::Ne),
            "like" => Ok(Self::Like),
            "ilike" => Ok(Self::ILike),
            "gt" => Ok(Self::Gt),
            "lt" => Ok(Self::Lt),
            "gte" => Ok(Self::Gte),
            "lte" => Ok(Self::Lte),
            other => Err(CoreError::InvalidFilter(format!(
                "unknown op {other:?} (eq | ne | like | ilike | gt | lt | gte | lte)"
            ))),
        }
    }

    /// The SQL operator. Same allowlist discipline as [`Field::column`].
    pub fn sql(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Ne => "<>",
            Self::Like => "LIKE",
            Self::ILike => "ILIKE",
            Self::Gt => ">",
            Self::Lt => "<",
            Self::Gte => ">=",
            Self::Lte => "<=",
        }
    }

    /// Whether the value is a LIKE pattern (the caller controls `%` and `_`).
    pub fn is_pattern(self) -> bool {
        matches!(self, Self::Like | Self::ILike)
    }
}

/// The typed value of a filter, decided by the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterValue {
    Text(String),
    Time(Timestamp),
}

/// One predicate of a listing: `field op value`. Predicates are ANDed.
///
/// Values are always bound as SQL parameters; for `like` / `ilike` the
/// value is used as the pattern verbatim (so `%` and `_` are the caller's
/// wildcards), for every other op it is compared as text, or as a timestamp
/// when the field is `updated_at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub field: Field,
    pub op: Op,
    pub value: FilterValue,
}

impl Filter {
    /// Build a filter from wire strings, parsing the value for the field.
    pub fn parse(field: &str, op: &str, value: &str) -> Result<Self, CoreError> {
        let field = Field::parse(field)?;
        let op = Op::parse(op)?;
        let value = match field {
            Field::UpdatedAt => {
                if op.is_pattern() {
                    return Err(CoreError::InvalidFilter(
                        "like / ilike do not apply to updated_at".into(),
                    ));
                }
                let t = rfc3339(value).map_err(|e| {
                    CoreError::InvalidFilter(format!(
                        "updated_at value {value:?} is not RFC 3339: {e}"
                    ))
                })?;
                FilterValue::Time(t)
            }
            Field::Path | Field::UpdatedBy => FilterValue::Text(value.to_string()),
        };
        Ok(Self { field, op, value })
    }
}

/// The instant an `updated_at` filter value names. This is the one place that
/// decides whether a received string is a time.
///
/// Accepted, all ASCII and with nothing before or after: `YYYY-MM-DD`, then
/// `T`, `t` or a space, `hh:mm:ss`, optionally `.` and one or more digits,
/// then `Z`, `z` or `+hh:mm` / `-hh:mm` with hours up to 23 and minutes up to
/// 59. A date or time that is not on the calendar is refused.
///
/// - Digits of the fraction past the ninth are dropped.
/// - A leap second (`:60`) is read as `:59`: [`Timestamp`] has no leap
///   seconds.
/// - An instant outside the range of [`Timestamp`] becomes the nearer end of
///   it ([`Timestamp::MAX`] is `9999-12-30T22:00:00.999999999Z`).
fn rfc3339(value: &str) -> Result<Timestamp, String> {
    const DATE_TIME: &[u8] = b"0000-00-00T00:00:00";
    let misshaped = || "expected YYYY-MM-DDThh:mm:ss[.digits] then Z or +hh:mm".to_string();

    let (date_time, rest) = value
        .as_bytes()
        .split_at_checked(DATE_TIME.len())
        .ok_or_else(misshaped)?;
    if !has_shape(date_time, DATE_TIME) {
        return Err(misshaped());
    }
    let (fraction, zone) = match rest.split_first() {
        Some((b'.', after)) => {
            let digits = after.iter().take_while(|c| c.is_ascii_digit()).count();
            if digits == 0 {
                return Err(misshaped());
            }
            (digits, &after[digits..])
        }
        _ => (0, rest),
    };
    let offset = match zone {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), clock @ ..] if has_shape(clock, b"00:00") => {
            let two =
                |at: usize| i32::from(clock[at] - b'0') * 10 + i32::from(clock[at + 1] - b'0');
            let (hours, minutes) = (two(0), two(3));
            if hours > 23 || minutes > 59 {
                return Err("offset out of range".to_string());
            }
            let seconds = hours * 3600 + minutes * 60;
            if *sign == b'-' {
                -seconds
            } else {
                seconds
            }
        }
        _ => return Err(misshaped()),
    };

    // The local date and time, with the `.` and at most nine digits of the
    // fraction; everything up to here is ASCII, so the cut is on a character.
    let end = match fraction {
        0 => DATE_TIME.len(),
        digits => DATE_TIME.len() + 1 + digits.min(9),
    };
    let local: jiff::civil::DateTime = value[..end]
        .parse()
        .map_err(|e: jiff::Error| e.to_string())?;
    let offset = Offset::from_seconds(offset).map_err(|e| e.to_string())?;
    // The only way this conversion fails is an instant out of range.
    Ok(match offset.to_timestamp(local) {
        Ok(instant) => instant,
        Err(_) if local.year() > 0 => Timestamp::MAX,
        Err(_) => Timestamp::MIN,
    })
}

/// Whether `text` is `shape` byte by byte: `0` in the shape stands for a
/// digit, `T` for `T`, `t` or a space, and every other byte for itself.
fn has_shape(text: &[u8], shape: &[u8]) -> bool {
    text.len() == shape.len()
        && text.iter().zip(shape).all(|(&c, &s)| match s {
            b'0' => c.is_ascii_digit(),
            b'T' => matches!(c, b'T' | b't' | b' '),
            _ => c == s,
        })
}

/// Paging for listings: a limit and a keyset cursor.
///
/// Results are ordered by path; the cursor is the last path of the previous
/// page, and the next page starts strictly after it. There is no offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub limit: u32,
    pub cursor: Option<String>,
}

impl Page {
    /// Default page size when the caller gives none.
    pub const DEFAULT_LIMIT: u32 = 100;
    /// Largest page a caller may ask for.
    pub const MAX_LIMIT: u32 = 1000;

    /// Default and largest page for operations that return whole bodies
    /// (`dump`): smaller, because each item is heavy.
    pub const DEFAULT_BODY_LIMIT: u32 = 20;
    /// See [`Page::DEFAULT_BODY_LIMIT`].
    pub const MAX_BODY_LIMIT: u32 = 100;

    /// Default and largest `limit` of a history read.
    pub const DEFAULT_HISTORY_LIMIT: u32 = 20;
    /// See [`Page::DEFAULT_HISTORY_LIMIT`].
    pub const MAX_HISTORY_LIMIT: u32 = 50;

    /// A page of `limit` (default 100) rows after `cursor`. A `limit` outside
    /// `1..=MAX_LIMIT` is refused with [`CoreError::InvalidLimit`], not
    /// clamped.
    pub fn new(limit: Option<u32>, cursor: Option<String>) -> Result<Self, CoreError> {
        Self::checked(limit, cursor, Self::DEFAULT_LIMIT, Self::MAX_LIMIT)
    }

    /// Like [`Page::new`] for operations that return bodies (`dump`): default
    /// 20, `1..=MAX_BODY_LIMIT`.
    pub fn for_bodies(limit: Option<u32>, cursor: Option<String>) -> Result<Self, CoreError> {
        Self::checked(
            limit,
            cursor,
            Self::DEFAULT_BODY_LIMIT,
            Self::MAX_BODY_LIMIT,
        )
    }

    fn checked(
        limit: Option<u32>,
        cursor: Option<String>,
        default: u32,
        max: u32,
    ) -> Result<Self, CoreError> {
        Ok(Self {
            limit: Self::check_limit(limit, default, max)?,
            cursor,
        })
    }

    /// `limit` or `default`, refused unless within `1..=max`.
    pub(crate) fn check_limit(
        limit: Option<u32>,
        default: u32,
        max: u32,
    ) -> Result<u32, CoreError> {
        match limit {
            None => Ok(default),
            Some(n) if (1..=max).contains(&n) => Ok(n),
            Some(n) => Err(CoreError::InvalidLimit(format!(
                "limit must be between 1 and {max}, got {n}"
            ))),
        }
    }
}

/// A page of results. `next_cursor` is present when more rows follow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageOut<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

impl<T> PageOut<T> {
    /// Build a page from `limit + 1` fetched rows: keep `limit`, and if a
    /// row was left over, the cursor is the path of the last kept row.
    pub fn from_overfetch(mut rows: Vec<T>, limit: u32, path_of: impl Fn(&T) -> &str) -> Self {
        let limit = limit as usize;
        if rows.len() > limit {
            rows.truncate(limit);
            let next = rows.last().map(|r| path_of(r).to_string());
            Self {
                items: rows,
                next_cursor: next,
            }
        } else {
            Self {
                items: rows,
                next_cursor: None,
            }
        }
    }
}

/// The rule for "what did you mean?" on an empty listing: whether to look,
/// how a prefix splits, what counts as near, in what order, and how many.
/// Every part of that judgment is here; an adapter only collects the facts
/// ([`PrefixScan`]) and calls [`PrefixProbe::hint`].
///
/// A prefix such as `projects/foo/` is read as a directory name `foo` under
/// `projects/` (there is no directory object; this is only a reading of the
/// string). The candidates are the paths that start with `parent` plus the
/// first three characters of `name` ([`PrefixProbe::scan_prefix`]), which an
/// index on the path can answer; each is reduced to its first segment under
/// `parent` (`segment/` when the path goes on, `segment` when it ends),
/// de-duplicated, and ranked by how many leading characters it shares with
/// `name` (longer first, then by text). The first [`PrefixProbe::MAX_NEARBY`]
/// are the answer. A typo inside the first three characters (`porjects/`) is
/// not found; a directory that is a little longer or shorter than the one
/// asked for (`foo-proto` for `foo`) is. When more than
/// [`PrefixProbe::MAX_SCAN`] paths start with the scan prefix, only the first
/// `MAX_SCAN` in path order are considered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixProbe {
    prefix: String,
    parent: String,
    name: String,
}

impl PrefixProbe {
    /// The most paths an adapter collects for one probe.
    pub const MAX_SCAN: u32 = 1000;
    /// The most candidates a [`PrefixHint::Nearby`] carries.
    pub const MAX_NEARBY: usize = 5;

    /// Whether to look, and how to split `prefix`: the only place that
    /// decides either. `None` when a `cursor` is present (a later page
    /// is not an empty listing), or when the prefix has no last segment to
    /// compare (it is empty, or ends in more than one `/`). One trailing `/`
    /// is dropped; what is left splits at its last `/` into `parent` (with
    /// the `/`; empty if none) and `name`.
    pub fn for_listing(prefix: &str, cursor: Option<&str>) -> Option<Self> {
        if cursor.is_some() {
            return None;
        }
        let trimmed = prefix.strip_suffix('/').unwrap_or(prefix);
        let (parent, name) = match trimmed.rfind('/') {
            Some(i) => trimmed.split_at(i + 1),
            None => ("", trimmed),
        };
        if name.is_empty() {
            return None;
        }
        Some(Self {
            prefix: prefix.to_string(),
            parent: parent.to_string(),
            name: name.to_string(),
        })
    }

    /// The prefix the listing was asked for, as given.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The prefix whose paths the adapter collects (in path order, at most
    /// [`PrefixProbe::MAX_SCAN`]): `parent` plus the first three characters
    /// of `name` (all of `name` when it is shorter).
    pub fn scan_prefix(&self) -> String {
        let head: String = self.name.chars().take(3).collect();
        format!("{}{head}", self.parent)
    }

    /// The rest of the judgment. If the prefix has notes
    /// ([`PrefixScan::new`]'s `prefix_occupied`) the filters removed them all:
    /// [`PrefixHint::PrefixHasNotes`]. Otherwise the candidates described in
    /// the type's doc, as [`PrefixHint::Nearby`] (possibly empty: looked, and
    /// nothing is near).
    pub fn hint(&self, scan: PrefixScan) -> PrefixHint {
        if scan.prefix_occupied {
            return PrefixHint::PrefixHasNotes;
        }
        let mut candidates = std::collections::BTreeSet::new();
        for path in &scan.paths {
            let Some(rest) = path.strip_prefix(self.parent.as_str()) else {
                continue;
            };
            let candidate = match rest.find('/') {
                Some(i) => &rest[..=i],
                None => rest,
            };
            if !candidate.is_empty() {
                candidates.insert(candidate.to_string());
            }
        }
        let mut ranked: Vec<(usize, String)> = candidates
            .into_iter()
            .map(|c| (self.common_with_name(&c), c))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        PrefixHint::Nearby(
            ranked
                .into_iter()
                .take(Self::MAX_NEARBY)
                .map(|(_, c)| format!("{}{c}", self.parent))
                .collect(),
        )
    }

    fn common_with_name(&self, candidate: &str) -> usize {
        candidate
            .chars()
            .zip(self.name.chars())
            .take_while(|(a, b)| a == b)
            .count()
    }
}

/// The facts an adapter collected for a [`PrefixProbe`]: whether any note
/// starts with the prefix (filters ignored, this space only), and the paths
/// that start with the probe's scan prefix, in path order. No judgment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixScan {
    prefix_occupied: bool,
    paths: Vec<String>,
}

impl PrefixScan {
    /// Wrap what the adapter found.
    pub fn new(prefix_occupied: bool, paths: Vec<String>) -> Self {
        Self {
            prefix_occupied,
            paths,
        }
    }
}

/// What a listing says about its prefix when the page is empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrefixHint {
    /// Not looked at: the page was not empty, no probe was asked for, a
    /// cursor was present, or a remote notelet said nothing.
    NotLooked,
    /// The prefix has notes; the filters removed every one.
    PrefixHasNotes,
    /// Looked: the nearest paths by the rule of [`PrefixProbe`]. Empty means
    /// nothing is near.
    Nearby(Vec<String>),
}

/// A page of a listing and what is known about its prefix. The fields are
/// private and there are two constructors, so a non-empty page with a
/// "nearby" answer cannot be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    page: PageOut<NoteMeta>,
    hint: PrefixHint,
}

impl Listing {
    /// A page with no hint ([`PrefixHint::NotLooked`]).
    pub fn of_page(page: PageOut<NoteMeta>) -> Self {
        Self {
            page,
            hint: PrefixHint::NotLooked,
        }
    }

    /// An empty page (no items, no cursor) with `hint`.
    pub fn empty(hint: PrefixHint) -> Self {
        Self {
            page: PageOut {
                items: Vec::new(),
                next_cursor: None,
            },
            hint,
        }
    }

    /// The page.
    pub fn page(&self) -> &PageOut<NoteMeta> {
        &self.page
    }

    /// The hint.
    pub fn hint(&self) -> &PrefixHint {
        &self.hint
    }

    /// Take the page and the hint apart.
    pub fn into_parts(self) -> (PageOut<NoteMeta>, PrefixHint) {
        (self.page, self.hint)
    }
}

/// Whether a caller of [`crate::service::NoteService::list`] wants the hint.
/// `Skip` builds no [`PrefixProbe`], so a local adapter (Postgres, memory, a
/// cache's mirror) runs no extra query. Over a remote store it does not stop
/// the remote's own lookup (nothing on the wire says "skip"): the remote may
/// look and the answer is ignored, and the hint is `NotLooked` here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListHint {
    Want,
    Skip,
}

/// Escape `%`, `_` and `\` in `s` so it matches literally inside a LIKE
/// pattern that uses `\` as the escape character.
pub fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Make sure appended text ends with exactly one newline, so successive
/// appends land on their own lines.
pub fn normalize_append(text: &str) -> String {
    let trimmed = text.trim_end_matches('\n');
    format!("{trimmed}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail(l: Option<u32>, m: Option<u32>) -> Tail {
        Tail::new(l, m).unwrap()
    }

    #[test]
    fn space_name_accepts_the_rule() {
        for ok in [
            "a",
            "0",
            "default",
            "projects",
            "a-b",
            "a--b",
            "9-",
            "x".repeat(32).as_str(),
        ] {
            let n = SpaceName::parse(ok).unwrap_or_else(|e| panic!("{ok:?}: {e}"));
            assert_eq!(n.as_str(), ok);
            assert_eq!(n.to_string(), ok);
        }
    }

    #[test]
    fn space_name_rejects_what_the_rule_excludes() {
        for bad in [
            "",
            "-a",
            "-",
            "A",
            "aB",
            "a_b",
            "a b",
            "a/b",
            "a.b",
            "\u{e9}",
            "a\n",
            " a",
            &"x".repeat(33),
        ] {
            assert!(
                matches!(SpaceName::parse(bad), Err(CoreError::InvalidSpaceName(_))),
                "{bad:?} must be refused"
            );
        }
    }

    fn cut(body: &str, l: Option<u32>, m: Option<u32>) -> &str {
        &body[tail_start(body, &tail(l, m))..]
    }

    #[test]
    fn tail_rejects_zero() {
        assert!(matches!(
            Tail::new(Some(0), None),
            Err(CoreError::InvalidTail(_))
        ));
        assert!(matches!(
            Tail::new(None, Some(0)),
            Err(CoreError::InvalidTail(_))
        ));
        assert!(Tail::new(Some(1), Some(1)).is_ok());
    }

    #[test]
    fn tail_without_bounds_is_whole() {
        assert_eq!(cut("a\nb\n", None, None), "a\nb\n");
        assert_eq!(cut("", Some(3), Some(3)), "");
    }

    #[test]
    fn tail_lines_ignores_one_trailing_newline() {
        let b = "a\nb\nc\n";
        assert_eq!(cut(b, Some(1), None), "c\n");
        assert_eq!(cut(b, Some(2), None), "b\nc\n");
        assert_eq!(cut("a\nb\nc", Some(1), None), "c");
        // a blank last line counts as a line
        assert_eq!(cut("a\nb\n\n", Some(1), None), "\n");
    }

    #[test]
    fn tail_lines_larger_than_line_count_is_whole() {
        assert_eq!(cut("a\nb\nc\n", Some(3), None), "a\nb\nc\n");
        assert_eq!(cut("a\nb\nc\n", Some(99), None), "a\nb\nc\n");
        assert_eq!(cut("single", Some(2), None), "single");
    }

    #[test]
    fn tail_max_bytes_larger_than_body_is_whole() {
        assert_eq!(cut("a\nb\n", None, Some(100)), "a\nb\n");
        assert_eq!(cut("a\nb\n", None, Some(4)), "a\nb\n");
    }

    #[test]
    fn tail_max_bytes_starts_on_a_line() {
        let b = "aaa\nbb\nccc\n";
        assert_eq!(b.len(), 11);
        // s = 7 starts "ccc": the window already starts on a line
        assert_eq!(cut(b, None, Some(4)), "ccc\n");
        // s = 6 and s = 5 are mid-line; skip to the next line start
        assert_eq!(cut(b, None, Some(5)), "ccc\n");
        assert_eq!(cut(b, None, Some(6)), "ccc\n");
        // s = 4 starts "bb": kept
        assert_eq!(cut(b, None, Some(7)), "bb\nccc\n");
        // s = 3 is the newline ending "aaa": skip past it to "bb"
        assert_eq!(cut(b, None, Some(8)), "bb\nccc\n");
    }

    #[test]
    fn tail_ascii_body_is_never_empty() {
        let b = "aaa\nbb\nccc\n";
        // one line longer than M: char-boundary fallback
        assert_eq!(cut(b, None, Some(3)), "cc\n");
        assert_eq!(cut(b, None, Some(1)), "\n");
        for m in 1..=11 {
            assert!(!cut(b, None, Some(m)).is_empty(), "m={m}");
        }
    }

    #[test]
    fn tail_one_line_longer_than_cap_falls_back_to_char_boundary() {
        // "é" is 2 bytes; a cap of 3 bytes lands inside the first "é" of "ééé"
        let b = "ééé";
        assert_eq!(b.len(), 6);
        assert_eq!(cut(b, None, Some(3)), "é");
        assert_eq!(cut(b, None, Some(4)), "éé");
        assert_eq!(cut(b, None, Some(1)), "");
        // multibyte text with a newline near the cut
        let m = "日本\n語語語";
        assert_eq!(cut(m, None, Some(10)), "語語語");
    }

    #[test]
    fn tail_both_bounds_together() {
        let b = "l1\nl2\nl3\nl4\n";
        // lines selects "l3\nl4\n" (6 bytes); the cap then trims to the last line
        assert_eq!(cut(b, Some(2), Some(100)), "l3\nl4\n");
        assert_eq!(cut(b, Some(2), Some(5)), "l4\n");
        // cap larger than the line selection changes nothing
        assert_eq!(cut(b, Some(1), Some(100)), "l4\n");
    }

    #[test]
    fn note_view_reports_whole_size_and_truncation() {
        let note = Note {
            path: NotePath::parse("n/a.md").unwrap(),
            body: "a\nb\nc\n".into(),
            version: 3,
            updated_at: Timestamp::now(),
            updated_by: "t".into(),
        };
        let whole = NoteView::of(note.clone(), &Excerpt::whole()).unwrap();
        assert_eq!(whole.body, "a\nb\nc\n");
        assert!(!whole.truncated);
        assert_eq!(whole.size, 6);
        let t = NoteView::of(note, &Excerpt::Tail(tail(Some(1), None))).unwrap();
        assert_eq!(t.body, "c\n");
        assert!(t.truncated);
        assert_eq!(t.size, 6);
        assert_eq!(t.version, 3);
    }

    fn note_with(body: &str) -> Note {
        Note {
            path: NotePath::parse("n/a.md").unwrap(),
            body: body.into(),
            version: 1,
            updated_at: Timestamp::now(),
            updated_by: "t".into(),
        }
    }

    fn range(first: Option<u32>, last: Option<u32>) -> Excerpt {
        Excerpt::Lines(LineRange::new(first, last).unwrap())
    }

    #[test]
    fn lines_count_follows_str_lines() {
        for body in [
            "",
            "a",
            "a\n",
            "a\nb",
            "a\nb\n",
            "a\n\n",
            "\n",
            "\n\n",
            "a\r\nb\r\n",
            "\u{65e5}\u{672c}\n\u{8a9e}\n",
        ] {
            let l = Lines::of(body);
            assert_eq!(l.count() as usize, body.lines().count(), "{body:?}");
            for (i, expected) in body.lines().enumerate() {
                assert_eq!(l.text(i as u32 + 1), Some(expected), "{body:?} line {i}");
            }
            assert_eq!(l.text(0), None);
            assert_eq!(l.text(l.count() + 1), None);
        }
    }

    /// The backward scan gives the start the index gives, for every `n`.
    #[test]
    fn start_of_last_agrees_with_the_index() {
        for body in [
            "",
            "\n",
            "\n\n",
            "a",
            "a\n",
            "a\nb",
            "a\nb\n",
            "a\nb\n\n",
            "a\n\nb\n",
            "a\r\nb\r\nc\r\n",
            "a\r\nb\r\nc",
            "\u{65e5}\u{672c}\n\u{8a9e}\n",
        ] {
            let lines = Lines::of(body);
            let count = lines.count();
            for n in 1..=count + 2 {
                let by_index = if count > n {
                    lines.span(count - n + 1, count).unwrap().start
                } else {
                    0
                };
                assert_eq!(Lines::start_of_last(body, n), by_index, "{body:?} n={n}");
            }
            // no lines asked for: the end, an empty part
            assert_eq!(Lines::start_of_last(body, 0), body.len(), "{body:?} n=0");
        }
    }

    #[test]
    fn lines_keep_cr_in_the_span_and_drop_it_in_the_text() {
        let b = "a\r\nb\r\n";
        let l = Lines::of(b);
        assert_eq!(&b[l.span(1, 1).unwrap()], "a\r\n");
        assert_eq!(l.text(1), Some("a"));
        assert_eq!(&b[l.span(1, 2).unwrap()], b);
    }

    #[test]
    fn lines_span_of_the_last_line_with_and_without_newline() {
        let with = "a\nb\n";
        assert_eq!(&with[Lines::of(with).span(2, 2).unwrap()], "b\n");
        let without = "a\nb";
        assert_eq!(&without[Lines::of(without).span(2, 2).unwrap()], "b");
        assert_eq!(&without[Lines::of(without).span(1, 2).unwrap()], without);
    }

    #[test]
    fn lines_span_is_none_outside_and_never_panics() {
        let l = Lines::of("a\nb\n");
        assert_eq!(l.span(0, 1), None);
        assert_eq!(l.span(2, 1), None);
        assert_eq!(l.span(1, 3), None);
        assert_eq!(l.span(3, 3), None);
        assert_eq!(l.span(u32::MAX, u32::MAX), None);
        assert_eq!(Lines::of("").span(1, 1), None);
    }

    #[test]
    fn lines_line_at_numbers_by_offset() {
        let b = "ab\ncd\nef";
        let l = Lines::of(b);
        assert_eq!(l.line_at(0), 1);
        assert_eq!(l.line_at(2), 1); // the \n belongs to its line
        assert_eq!(l.line_at(3), 2);
        assert_eq!(l.line_at(6), 3);
        assert_eq!(l.line_at(b.len() + 10), 3);
        assert_eq!(Lines::of("").line_at(0), 1);
        // multibyte: offsets are bytes
        let m = "\u{65e5}\u{672c}\nx";
        assert_eq!(Lines::of(m).line_at(m.find('x').unwrap()), 2);
    }

    #[test]
    fn line_range_rejects_zero_and_reversed() {
        assert!(matches!(
            LineRange::new(Some(0), None),
            Err(CoreError::InvalidLines(_))
        ));
        assert!(matches!(
            LineRange::new(None, Some(0)),
            Err(CoreError::InvalidLines(_))
        ));
        assert!(matches!(
            LineRange::new(Some(3), Some(2)),
            Err(CoreError::InvalidLines(_))
        ));
        assert!(matches!(
            LineRange::new(None, None),
            Err(CoreError::InvalidLines(_))
        ));
        let r = LineRange::new(Some(2), Some(2)).unwrap();
        assert_eq!((r.first(), r.last()), (Some(2), Some(2)));
        assert!(LineRange::new(Some(2), None).is_ok());
        assert!(LineRange::new(None, Some(2)).is_ok());
    }

    #[test]
    fn excerpt_parse_decides_the_combination() {
        let req = ReadRequest::default();
        assert_eq!(Excerpt::parse(&req).unwrap(), Excerpt::whole());
        let t = ReadRequest {
            tail_lines: Some(2),
            ..Default::default()
        };
        assert_eq!(
            Excerpt::parse(&t).unwrap(),
            Excerpt::Tail(tail(Some(2), None))
        );
        let first_only = ReadRequest {
            first_line: Some(3),
            ..Default::default()
        };
        assert_eq!(Excerpt::parse(&first_only).unwrap(), range(Some(3), None));
        let last_only = ReadRequest {
            last_line: Some(3),
            ..Default::default()
        };
        assert_eq!(Excerpt::parse(&last_only).unwrap(), range(None, Some(3)));
        for mixed in [
            ReadRequest {
                first_line: Some(1),
                tail_lines: Some(1),
                ..Default::default()
            },
            ReadRequest {
                last_line: Some(1),
                max_bytes: Some(1),
                ..Default::default()
            },
        ] {
            assert!(matches!(
                Excerpt::parse(&mixed),
                Err(CoreError::InvalidLines(_))
            ));
        }
        let zero_tail = ReadRequest {
            tail_lines: Some(0),
            ..Default::default()
        };
        assert!(matches!(
            Excerpt::parse(&zero_tail),
            Err(CoreError::InvalidTail(_))
        ));
        let zero_line = ReadRequest {
            first_line: Some(0),
            ..Default::default()
        };
        assert!(matches!(
            Excerpt::parse(&zero_line),
            Err(CoreError::InvalidLines(_))
        ));
    }

    #[test]
    fn excerpt_as_tail_tells_the_two_apart() {
        assert!(Excerpt::whole().as_tail().is_some());
        assert!(range(Some(1), None).as_tail().is_none());
    }

    #[test]
    fn excerpt_span_of_lines() {
        let b = "a\nb\nc\n";
        let cut = |e: Excerpt| &b[excerpt_span(b, &e).unwrap()];
        assert_eq!(cut(range(Some(2), Some(2))), "b\n");
        assert_eq!(cut(range(Some(3), Some(3))), "c\n");
        assert_eq!(cut(range(Some(2), None)), "b\nc\n");
        assert_eq!(cut(range(None, Some(2))), "a\nb\n");
        assert_eq!(cut(range(Some(1), Some(3))), b);
    }

    #[test]
    fn whole_range_is_not_truncated() {
        let n = note_with("a\nb\nc\n");
        let v = NoteView::of(n.clone(), &range(Some(1), Some(3))).unwrap();
        assert!(!v.truncated);
        assert_eq!(v.body, "a\nb\nc\n");
        let v = NoteView::of(n.clone(), &range(None, Some(3))).unwrap();
        assert!(!v.truncated);
        let v = NoteView::of(n, &range(Some(2), Some(3))).unwrap();
        assert!(v.truncated);
        assert_eq!(v.body, "b\nc\n");
        assert_eq!(v.size, 6);
    }

    #[test]
    fn line_range_past_the_note_is_refused_with_the_line_count() {
        let n = note_with("a\nb\nc\n");
        for e in [
            range(Some(1), Some(4)),
            range(Some(4), None),
            range(Some(4), Some(5)),
            range(None, Some(100)),
        ] {
            match NoteView::of(n.clone(), &e) {
                Err(CoreError::InvalidLines(m)) => {
                    assert!(m.contains("it has 3 lines"), "{m}");
                }
                other => panic!("{e:?}: {other:?}"),
            }
        }
        match NoteView::of(n, &range(Some(100), Some(200))) {
            Err(CoreError::InvalidLines(m)) => {
                assert_eq!(m, "lines 100-200 are outside the note: it has 3 lines");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_note_with_no_lines_has_no_range() {
        let n = note_with("");
        for e in [
            range(Some(1), Some(1)),
            range(Some(1), None),
            range(None, Some(1)),
        ] {
            assert!(
                matches!(NoteView::of(n.clone(), &e), Err(CoreError::InvalidLines(_))),
                "{e:?}"
            );
        }
        // a tail of an empty note is still fine
        assert!(NoteView::of(n, &Excerpt::whole()).is_ok());
    }

    fn probe(prefix: &str) -> PrefixProbe {
        PrefixProbe::for_listing(prefix, None).unwrap()
    }

    fn near(p: &PrefixProbe, paths: &[&str]) -> PrefixHint {
        p.hint(PrefixScan::new(
            false,
            paths.iter().map(|s| s.to_string()).collect(),
        ))
    }

    #[test]
    fn probe_for_listing_splits_the_prefix() {
        let p = probe("projects/foo/");
        assert_eq!(p.scan_prefix(), "projects/foo");
        assert_eq!(p.prefix(), "projects/foo/");
        let p = probe("projects/foobar");
        assert_eq!(p.scan_prefix(), "projects/foo");
        let p = probe("projects/");
        assert_eq!(p.scan_prefix(), "pro");
        let p = probe("ab");
        assert_eq!(p.scan_prefix(), "ab");
        let p = probe("a/b/cdefg");
        assert_eq!(p.scan_prefix(), "a/b/cde");
    }

    #[test]
    fn probe_for_listing_declines() {
        assert!(PrefixProbe::for_listing("", None).is_none());
        assert!(PrefixProbe::for_listing("/", None).is_none());
        assert!(PrefixProbe::for_listing("a//", None).is_none());
        assert!(PrefixProbe::for_listing("projects/foo/", Some("projects/foo/a")).is_none());
    }

    #[test]
    fn hint_names_directories_and_leaves() {
        let p = probe("projects/foo/");
        let hint = near(
            &p,
            &[
                "projects/foo-proto/a.md",
                "projects/foo-proto/b.md",
                "projects/fool",
                "projects/foobar/x/y.md",
            ],
        );
        assert_eq!(
            hint,
            PrefixHint::Nearby(vec![
                "projects/foo-proto/".to_string(),
                "projects/foobar/".to_string(),
                "projects/fool".to_string(),
            ])
        );
    }

    #[test]
    fn hint_ranks_by_common_prefix_then_text_and_keeps_five() {
        let p = probe("x/abcd");
        let hint = near(
            &p,
            &[
                "x/abcz/1",
                "x/abc/1",
                "x/abcd1/1",
                "x/abca/1",
                "x/abcb/1",
                "x/abcc/1",
                "x/abcd/1",
            ],
        );
        // abcd/ and abcd1/ share 4; then the 3-sharers in text order.
        assert_eq!(
            hint,
            PrefixHint::Nearby(vec![
                "x/abcd/".to_string(),
                "x/abcd1/".to_string(),
                "x/abc/".to_string(),
                "x/abca/".to_string(),
                "x/abcb/".to_string(),
            ])
        );
        assert_eq!(PrefixProbe::MAX_NEARBY, 5);
    }

    #[test]
    fn hint_ignores_paths_outside_the_parent_and_may_be_empty() {
        let p = probe("a/foo");
        assert_eq!(near(&p, &[]), PrefixHint::Nearby(vec![]));
        assert_eq!(near(&p, &["b/foo"]), PrefixHint::Nearby(vec![]));
    }

    #[test]
    fn hint_at_the_root_uses_no_parent() {
        let p = probe("proj");
        assert_eq!(
            near(&p, &["projects/a.md", "projects/b.md", "proj-x"]),
            PrefixHint::Nearby(vec!["proj-x".to_string(), "projects/".to_string()])
        );
    }

    #[test]
    fn hint_prefix_occupied_wins() {
        let p = probe("a/foo/");
        let scan = PrefixScan::new(true, vec!["a/foo-x/1".to_string()]);
        assert_eq!(p.hint(scan), PrefixHint::PrefixHasNotes);
    }

    #[test]
    fn listing_constructors_cannot_contradict() {
        let l = Listing::empty(PrefixHint::Nearby(vec![]));
        assert!(l.page().items.is_empty());
        assert_eq!(l.page().next_cursor, None);
        let (page, hint) = l.into_parts();
        assert!(page.items.is_empty());
        assert_eq!(hint, PrefixHint::Nearby(vec![]));
        let l = Listing::of_page(PageOut {
            items: vec![],
            next_cursor: None,
        });
        assert_eq!(l.hint(), &PrefixHint::NotLooked);
    }

    #[test]
    fn path_accepts_tree_like_names() {
        for ok in [
            "projects/x/journal.md",
            "tasks/t/01-notes.md",
            "lists/x.md",
            "a",
            "a.b-c_d",
        ] {
            assert!(NotePath::parse(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn path_rejects_escapes_and_junk() {
        for bad in [
            "", "/a", "a/", "a//b", "a/../b", ".", "..", "a b", "a/é", "a\\b",
        ] {
            assert!(NotePath::parse(bad).is_err(), "{bad:?}");
        }
        let long = "a".repeat(NotePath::MAX_LEN + 1);
        assert!(NotePath::parse(&long).is_err());
    }

    #[test]
    fn prefix_is_looser_than_path() {
        for ok in ["", "projects/", "projects/x", "tasks/x/"] {
            assert!(validate_prefix(ok).is_ok(), "{ok:?}");
        }
        for bad in ["a b", "../x", "x/../y", "a%"] {
            assert!(validate_prefix(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn filter_parses_and_types_values() {
        let f = Filter::parse("path", "like", "projects/%").unwrap();
        assert_eq!(f.field, Field::Path);
        assert_eq!(f.op, Op::Like);
        assert_eq!(f.value, FilterValue::Text("projects/%".into()));

        let f = Filter::parse("updated_at", "gte", "2026-10-12T00:00:00Z").unwrap();
        assert!(matches!(f.value, FilterValue::Time(_)));

        assert!(Filter::parse("updated_at", "like", "x").is_err());
        assert!(Filter::parse("updated_at", "gt", "yesterday").is_err());
        assert!(Filter::parse("body", "eq", "x").is_err());
        assert!(Filter::parse("path", "contains", "x").is_err());
    }

    fn time_of(value: &str) -> Timestamp {
        match Filter::parse("updated_at", "eq", value).unwrap().value {
            FilterValue::Time(t) => t,
            other => panic!("{value:?} gave {other:?}"),
        }
    }

    #[test]
    fn filter_reads_rfc_3339_times() {
        // 2026-01-01T00:00:00Z
        const NEW_YEAR: i64 = 1_767_225_600;
        for (value, nanos) in [
            ("2026-01-01T00:00:00Z", 0),
            ("2026-01-01T00:00:00z", 0),
            ("2026-01-01t00:00:00Z", 0),
            ("2026-01-01 00:00:00Z", 0),
            ("2026-01-01T09:00:00+09:00", 0),
            ("2025-12-31T15:00:00-09:00", 0),
            ("2026-01-01T00:00:00.123Z", 123_000_000),
            ("2026-01-01T00:00:00.123456Z", 123_456_000),
            ("2026-01-01T00:00:00.123456789Z", 123_456_789),
            ("2026-01-01T00:00:00.1234567899Z", 123_456_789),
        ] {
            assert_eq!(
                time_of(value),
                Timestamp::constant(NEW_YEAR, nanos),
                "{value:?}"
            );
        }
        assert_eq!(time_of("9999-12-31T23:59:59Z"), Timestamp::MAX);
        // the leap second is read as the second before it
        assert_eq!(
            time_of("2026-12-31T23:59:60Z"),
            Timestamp::constant(1_798_761_599, 0)
        );
    }

    #[test]
    fn filter_refuses_what_is_not_rfc_3339() {
        for value in [
            "2026-01-01T00:00:00",
            "2026-01-01",
            "",
            "2026-01-01T00:00Z",
            "2026-01-01T00Z",
            "20260101T000000Z",
            "2026-01-01T000000Z",
            "2026-01-01T00:00:00+09",
            "2026-01-01T00:00:00+0900",
            "2026-01-01T00:00:00+09:00:30",
            "2026-01-01T00:00:00+24:30",
            "2026-01-01T00:00:00+09:60",
            // U+2212, a minus sign that is not the ASCII one
            "2026-01-01T00:00:00\u{2212}09:00",
            "2026-01-01T00:00:00,5Z",
            "2026-01-01T00:00:00Z[UTC]",
            "2026-01-01T00:00:00+00:00[UTC]",
            "2026-01-01T00:00:00Z[u-ca=iso8601]",
            "+002026-01-01T00:00:00Z",
            "-000001-01-01T00:00:00Z",
        ] {
            assert!(
                matches!(
                    Filter::parse("updated_at", "gte", value),
                    Err(CoreError::InvalidFilter(_))
                ),
                "{value:?}"
            );
        }
    }

    #[test]
    fn page_rejects_out_of_range_limit() {
        assert_eq!(Page::new(None, None).unwrap().limit, Page::DEFAULT_LIMIT);
        assert_eq!(Page::new(Some(1), None).unwrap().limit, 1);
        assert_eq!(
            Page::new(Some(Page::MAX_LIMIT), None).unwrap().limit,
            Page::MAX_LIMIT
        );
        assert!(matches!(
            Page::new(Some(0), None),
            Err(CoreError::InvalidLimit(_))
        ));
        assert!(matches!(
            Page::new(Some(Page::MAX_LIMIT + 1), None),
            Err(CoreError::InvalidLimit(_))
        ));
    }

    #[test]
    fn overfetch_sets_cursor_only_when_more_rows_exist() {
        let rows: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let p = PageOut::from_overfetch(rows.clone(), 2, |s| s.as_str());
        assert_eq!(p.items, vec!["a", "b"]);
        assert_eq!(p.next_cursor.as_deref(), Some("b"));
        let p = PageOut::from_overfetch(rows, 3, |s| s.as_str());
        assert_eq!(p.next_cursor, None);
    }

    #[test]
    fn body_page_is_smaller() {
        assert_eq!(
            Page::for_bodies(None, None).unwrap().limit,
            Page::DEFAULT_BODY_LIMIT
        );
        assert_eq!(
            Page::for_bodies(Some(Page::MAX_BODY_LIMIT), None)
                .unwrap()
                .limit,
            Page::MAX_BODY_LIMIT
        );
        assert!(matches!(
            Page::for_bodies(Some(Page::MAX_BODY_LIMIT + 1), None),
            Err(CoreError::InvalidLimit(_))
        ));
    }

    #[test]
    fn sha256_is_hex_of_utf8() {
        assert_eq!(
            sha256_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(sha256_hex("abc").len(), 64);
    }

    #[test]
    fn like_escape_and_append_normalisation() {
        assert_eq!(escape_like("50%_x\\"), "50\\%\\_x\\\\");
        assert_eq!(normalize_append("line"), "line\n");
        assert_eq!(normalize_append("line\n\n"), "line\n");
    }
}
