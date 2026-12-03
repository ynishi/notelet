//! The vocabulary of the tools' wire: what a failed tool result looks like and
//! how a validation error is named on it. This module owns it; the core knows
//! no wire (see `notelet_core::error`), and [`crate::server`] (which writes the
//! answer) and [`crate::remote`] (which reads it back) both go through here, so
//! that the two cannot drift.
//!
//! * [`reason_of`] names each [`ValidationKind`] on the wire (`reason`). It is
//!   one exhaustive `match`, so a kind added to the core does not compile until
//!   it has a name here. [`kind_of_reason`] is the way back and holds no table
//!   of its own: it walks [`ValidationKind::ALL`] and asks [`reason_of`].
//! * [`ErrorKind`] is the one list of the `kind` names (`NotFound`,
//!   `SpaceNotFound`, `Conflict`, `Validation`, `Internal`, `File`). The wire
//!   string of a variant is its own name, generated with the enum, so the
//!   server (which writes it) and the remote adapter (which matches on it)
//!   share one list. A name this build does not know (a later remote added a
//!   kind) reads as [`ErrorKind::Other`] holding the text.
//! * [`ErrorBody`] is the JSON a failed tool result carries: `kind` and
//!   `message` always; `reason` and `detail` for a validation error;
//!   `current_version` and `expected_version` (which stays in the answer as
//!   `null` when the caller named no version) for a conflict; `marked`, `file`
//!   and `base_version` for the answer of a marking `note_put`. A field that is
//!   not set is not written.

use notelet_core::ValidationKind;
use serde::{Deserialize, Deserializer, Serialize};

/// The wire name of a validation kind: the `reason` of a `kind: "Validation"`
/// answer. The only table of names; adding a [`ValidationKind`] breaks this
/// `match` until it is named.
pub(crate) fn reason_of(kind: ValidationKind) -> &'static str {
    match kind {
        ValidationKind::Path => "path",
        ValidationKind::Filter => "filter",
        ValidationKind::Tail => "tail",
        ValidationKind::Lines => "lines",
        ValidationKind::Limit => "limit",
        ValidationKind::SpaceName => "space_name",
    }
}

/// The kind a wire `reason` names, `None` for a name this build does not know
/// (a later remote may add kinds). It looks the name up through
/// [`reason_of`] over [`ValidationKind::ALL`].
pub(crate) fn kind_of_reason(reason: &str) -> Option<ValidationKind> {
    ValidationKind::ALL
        .iter()
        .copied()
        .find(|&kind| reason_of(kind) == reason)
}

/// Declares [`ErrorKind`] from one list of names: the variants, the wire
/// string of each (its own name), the way back, and the list of names.
macro_rules! error_kinds {
    ($($(#[$doc:meta])* $variant:ident),* $(,)?) => {
        /// The `kind` of a failed tool result. One list for the writer (the
        /// server) and the reader (the remote adapter); see the module doc.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub(crate) enum ErrorKind {
            $($(#[$doc])* $variant,)*
            /// A name this build does not know, kept as it came.
            Other(String),
        }

        impl ErrorKind {
            /// The wire names of the kinds this build knows.
            #[cfg(test)]
            pub(crate) const NAMES: &'static [&'static str] = &[$(stringify!($variant)),*];

            /// The wire string of the kind.
            pub(crate) fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => stringify!($variant),)*
                    Self::Other(name) => name,
                }
            }

            /// The kind a wire string names; [`ErrorKind::Other`] when it is
            /// none this build knows.
            pub(crate) fn from_name(name: &str) -> Self {
                match name {
                    $(stringify!($variant) => Self::$variant,)*
                    other => Self::Other(other.to_string()),
                }
            }
        }
    };
}

error_kinds! {
    /// A note that is not there.
    NotFound,
    /// The space of the token is gone (not a missing note).
    SpaceNotFound,
    /// A version mismatch, or a space name already taken.
    Conflict,
    /// An input that was refused; `reason` and `detail` name it.
    Validation,
    /// A failure of the store or of the server.
    Internal,
    /// The disk said no to a file operation (written only, not read back).
    File,
}

impl ErrorKind {
    /// The name of an answer that has no usable `kind`.
    pub(crate) const UNKNOWN: &'static str = "Unknown";

    /// The kind of an answer that has no usable `kind`.
    pub(crate) fn unknown() -> Self {
        Self::Other(Self::UNKNOWN.to_string())
    }
}

impl Serialize for ErrorKind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ErrorKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|name| Self::from_name(&name))
    }
}

/// The JSON body of a failed tool result. See the module doc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ErrorBody {
    pub kind: ErrorKind,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_version: Option<i64>,
    /// Outer `None`: not part of the answer. `Some(None)`: written as `null`
    /// (the caller passed no version, it tried to create).
    #[serde(
        default,
        deserialize_with = "present_or_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub expected_version: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version: Option<i64>,
}

/// Keep "the key is there and null" apart from "no key": serde alone reads
/// both as `None`.
fn present_or_null<'de, D>(d: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<i64>::deserialize(d).map(Some)
}

impl ErrorBody {
    /// A body with only `kind` and `message`.
    pub(crate) fn new(kind: ErrorKind, message: String) -> Self {
        Self {
            kind,
            message,
            reason: None,
            detail: None,
            current_version: None,
            expected_version: None,
            marked: None,
            file: None,
            base_version: None,
        }
    }

    /// Read what can be read from a JSON answer that does not fit the type
    /// (a field of the wrong type, no `kind`): `kind` ([`ErrorKind::unknown`]
    /// when missing), `message` (empty when missing), and each other field only
    /// when it has the right type. For a body written by an older or a later
    /// remote, so one odd field does not hide the rest.
    pub(crate) fn lenient(v: &serde_json::Value) -> Self {
        let text = |key: &str| v[key].as_str().map(str::to_string);
        Self {
            kind: v["kind"]
                .as_str()
                .map_or_else(ErrorKind::unknown, ErrorKind::from_name),
            message: text("message").unwrap_or_default(),
            reason: text("reason"),
            detail: text("detail"),
            current_version: v["current_version"].as_i64(),
            expected_version: v.get("expected_version").map(serde_json::Value::as_i64),
            marked: v["marked"].as_bool(),
            file: text("file"),
            base_version: v["base_version"].as_i64(),
        }
    }

    /// Name the validation kind and give its message.
    pub(crate) fn validation(mut self, kind: ValidationKind, detail: &str) -> Self {
        self.reason = Some(reason_of(kind).to_string());
        self.detail = Some(detail.to_string());
        self
    }

    /// The versions of a conflict; `expected` is `null` on the wire when the
    /// caller passed none.
    pub(crate) fn conflict(mut self, expected: Option<i64>, current: i64) -> Self {
        self.current_version = Some(current);
        self.expected_version = Some(expected);
        self
    }

    /// The answer of a marking `note_put`: whether the file was rewritten,
    /// which file, and the base version when it has a base section.
    pub(crate) fn mark(mut self, marked: bool, file: &str, base_version: Option<i64>) -> Self {
        self.marked = Some(marked);
        self.file = Some(file.to_string());
        self.base_version = base_version;
        self
    }

    /// The text of the failed tool result.
    pub(crate) fn to_text(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            // the same body, written without going through the failing one
            serde_json::json!({
                "kind": ErrorKind::Internal.as_str(),
                "message": "unserialisable error",
            })
            .to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_kind_has_a_distinct_name_that_reads_back() {
        let mut seen = Vec::new();
        for &kind in ValidationKind::ALL {
            let name = reason_of(kind);
            assert!(!name.is_empty());
            assert!(!seen.contains(&name), "{name} names two kinds");
            seen.push(name);
            assert_eq!(kind_of_reason(name), Some(kind));
        }
    }

    /// The reason names as the onboarding guide writes them: each in
    /// backticks, joined by commas, the last after "or".
    fn reason_list() -> String {
        let names: Vec<String> = ValidationKind::ALL
            .iter()
            .map(|&kind| format!("`{}`", reason_of(kind)))
            .collect();
        match names.split_last() {
            None => String::new(),
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        }
    }

    /// Golden test: the text between the markers in the onboarding guide is
    /// the reason list of the code. `NOTELET_UPDATE_DOCS=1` rewrites it (the
    /// same switch, and the same `just gen-docs`, as the tool table); without
    /// it a difference fails the test.
    #[test]
    fn onboarding_reason_list_matches_the_code() {
        const BEGIN: &str = "<!-- reasons:begin -->";
        const END: &str = "<!-- reasons:end -->";
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/guides/onboarding.md");
        let guide = std::fs::read_to_string(&path)
            .expect("read onboarding.md")
            .replace("\r\n", "\n");
        assert_eq!(guide.matches(BEGIN).count(), 1, "one begin marker");
        assert_eq!(guide.matches(END).count(), 1, "one end marker");
        let b = guide.find(BEGIN).unwrap() + BEGIN.len();
        let e = guide.find(END).unwrap();
        assert!(b <= e, "markers are out of order");
        let new_guide = format!("{}{}{}", &guide[..b], reason_list(), &guide[e..]);

        if std::env::var("NOTELET_UPDATE_DOCS").as_deref() == Ok("1") {
            std::fs::write(&path, &new_guide).expect("rewrite onboarding.md");
            eprintln!("rewrote {}", path.display());
            return;
        }
        assert_eq!(
            guide, new_guide,
            "the reason list in docs/guides/onboarding.md is out of date; run `just gen-docs`"
        );
    }

    #[test]
    fn an_unknown_reason_is_no_kind() {
        assert_eq!(kind_of_reason("nonsense"), None);
        assert_eq!(kind_of_reason(""), None);
        assert_eq!(kind_of_reason("Path"), None);
    }

    fn value(b: &ErrorBody) -> serde_json::Value {
        serde_json::from_str(&b.to_text()).unwrap()
    }

    #[test]
    fn a_plain_body_has_kind_and_message_only() {
        let b = ErrorBody::new(ErrorKind::NotFound, "not found: a".into());
        assert_eq!(
            value(&b),
            json!({ "kind": "NotFound", "message": "not found: a" })
        );
    }

    #[test]
    fn a_validation_body_names_its_reason_and_detail() {
        let b = ErrorBody::new(ErrorKind::Validation, "invalid lines: x".into())
            .validation(ValidationKind::Lines, "x");
        assert_eq!(
            value(&b),
            json!({
                "kind": "Validation",
                "message": "invalid lines: x",
                "reason": "lines",
                "detail": "x",
            })
        );
    }

    #[test]
    fn a_conflict_keeps_expected_version_null_when_none_was_given() {
        let create = ErrorBody::new(ErrorKind::Conflict, "m".into()).conflict(None, 3);
        assert_eq!(
            value(&create),
            json!({
                "kind": "Conflict",
                "message": "m",
                "current_version": 3,
                "expected_version": null,
            })
        );
        let replace = ErrorBody::new(ErrorKind::Conflict, "m".into()).conflict(Some(2), 3);
        assert_eq!(value(&replace)["expected_version"], json!(2));
    }

    #[test]
    fn the_mark_answers_keep_their_shape() {
        let with_base = ErrorBody::new(ErrorKind::Conflict, "m".into())
            .conflict(Some(1), 2)
            .mark(true, "f.md", Some(1));
        assert_eq!(
            value(&with_base),
            json!({
                "kind": "Conflict",
                "message": "m",
                "current_version": 2,
                "expected_version": 1,
                "marked": true,
                "file": "f.md",
                "base_version": 1,
            })
        );
        let without_base = ErrorBody::new(ErrorKind::Conflict, "m".into())
            .conflict(None, 2)
            .mark(true, "f.md", None);
        let v = value(&without_base);
        assert_eq!(v["marked"], json!(true));
        assert!(v.get("base_version").is_none());
        let unmarked = ErrorBody::new(ErrorKind::Conflict, "m".into())
            .conflict(Some(1), 2)
            .mark(false, "f.md", None);
        let v = value(&unmarked);
        assert_eq!(v["marked"], json!(false));
        assert_eq!(v["file"], json!("f.md"));
    }

    #[test]
    fn a_file_error_is_kind_and_message() {
        let b = ErrorBody::new(ErrorKind::File, "no such file".into());
        assert_eq!(
            value(&b),
            json!({ "kind": "File", "message": "no such file" })
        );
    }

    #[test]
    fn reading_a_body_tells_null_from_absent() {
        let null: ErrorBody = serde_json::from_value(json!({
            "kind": "Conflict", "message": "m", "current_version": 4, "expected_version": null
        }))
        .unwrap();
        assert_eq!(null.expected_version, Some(None));
        let absent: ErrorBody =
            serde_json::from_value(json!({ "kind": "Conflict", "message": "m" })).unwrap();
        assert_eq!(absent.expected_version, None);
        let given: ErrorBody = serde_json::from_value(json!({
            "kind": "Conflict", "message": "m", "expected_version": 7
        }))
        .unwrap();
        assert_eq!(given.expected_version, Some(Some(7)));
    }

    #[test]
    fn every_error_kind_writes_its_own_name_and_reads_back() {
        let all = [
            ErrorKind::NotFound,
            ErrorKind::SpaceNotFound,
            ErrorKind::Conflict,
            ErrorKind::Validation,
            ErrorKind::Internal,
            ErrorKind::File,
        ];
        // the list above is the whole list: as many as the macro declared
        assert_eq!(all.len(), ErrorKind::NAMES.len());
        for (kind, &name) in all.iter().zip(ErrorKind::NAMES) {
            // the wire strings are the names the tools have always written
            assert_eq!(kind.as_str(), name);
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::Value::String(name.to_string())
            );
            let back: ErrorKind = serde_json::from_value(json!(name)).unwrap();
            assert_eq!(&back, kind);
            assert_eq!(&ErrorKind::from_name(name), kind);
        }
        let names: Vec<&str> = all.iter().map(ErrorKind::as_str).collect();
        assert_eq!(
            names,
            [
                "NotFound",
                "SpaceNotFound",
                "Conflict",
                "Validation",
                "Internal",
                "File"
            ]
        );
    }

    #[test]
    fn an_unknown_error_kind_keeps_its_text() {
        let k: ErrorKind = serde_json::from_value(json!("Future")).unwrap();
        assert_eq!(k, ErrorKind::Other("Future".into()));
        assert_eq!(k.as_str(), "Future");
        assert_eq!(serde_json::to_value(&k).unwrap(), json!("Future"));
        // the name is case sensitive: it is not a known kind
        assert_eq!(
            ErrorKind::from_name("notfound"),
            ErrorKind::Other("notfound".into())
        );
        let b: ErrorBody =
            serde_json::from_value(json!({ "kind": "Future", "message": "m" })).unwrap();
        assert_eq!(b.kind.as_str(), "Future");
        assert_eq!(value(&b), json!({ "kind": "Future", "message": "m" }));
    }

    #[test]
    fn a_body_that_does_not_fit_reads_leniently() {
        let b = ErrorBody::lenient(&json!({ "message": "m", "current_version": "x" }));
        assert_eq!(b.kind, ErrorKind::unknown());
        assert_eq!(b.kind.as_str(), ErrorKind::UNKNOWN);
        assert_eq!(b.message, "m");
        assert_eq!(b.current_version, None);
        let b = ErrorBody::lenient(&json!({ "kind": "Conflict", "marked": 3 }));
        assert_eq!(b.kind, ErrorKind::Conflict);
        assert_eq!(b.marked, None);
    }

    #[test]
    fn a_body_round_trips() {
        let b = ErrorBody::new(ErrorKind::Conflict, "m".into())
            .conflict(None, 9)
            .mark(true, "f", Some(3));
        let back: ErrorBody = serde_json::from_str(&b.to_text()).unwrap();
        assert_eq!(back, b);
    }
}
