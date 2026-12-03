//! The one error type of the core. Transports map its variants onto their
//! own vocabulary (the MCP binary turns `VersionConflict` into a 409-shaped
//! tool error, `NotFound` into 404, the rest into validation or internal).
//! The three space errors are mapped the same way by kind: `SpaceNotFound`
//! stays apart from `NotFound` (see its doc), `SpaceExists` is a conflict,
//! `InvalidSpaceName` is validation.
//!
//! **Which errors are validation, and of what kind.** The validation errors
//! (`InvalidPath`, `InvalidFilter`, `InvalidTail`, `InvalidLines`,
//! `InvalidLimit`, `InvalidSpaceName`) are classified by [`ValidationKind`].
//! The pairing of a kind with its variant is written once, in the one
//! `macro_rules!` list below the enum; the macro builds the enum, its `ALL`,
//! [`CoreError::validation_kind`] (the answer to "is this validation, and which
//! kind"), [`CoreError::validation`] (the way back) and
//! [`CoreError::detail`]. The list also names every variant that is *not*
//! validation, so the match behind `validation_kind` has no `_` arm: a variant
//! added to [`CoreError`] and left out of the list does not compile. The core
//! does not know how a transport spells a kind on its wire; that vocabulary
//! belongs to the transport (`notelet-mcp`'s `wire` module).
//!
//! A variant with a cause (`Storage`) keeps it as `source()`. `Display`
//! describes one layer only and never repeats the cause; [`CoreError::chain`]
//! renders the error and every cause below it on one line, for a message or
//! a log field. The enum is `#[non_exhaustive]`, so a transport matching on
//! it keeps a `_` arm.

use thiserror::Error;

/// Every failure the core can report.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CoreError {
    /// The path (or prefix) is not slash-separated `[A-Za-z0-9._-]` segments.
    #[error("invalid path: {0}")]
    InvalidPath(String),

    /// No note at this path.
    #[error("not found: {0}")]
    NotFound(String),

    /// `put` or `delete` was given an `expected_version` that is not the
    /// current one (or `put` none, while the note already exists, also when
    /// another create won the race). `current` is what the
    /// caller should read before retrying.
    #[error("version conflict on {path}: expected {}, current {current}", .expected.map_or_else(|| "none".to_string(), |v| v.to_string()))]
    VersionConflict {
        path: String,
        expected: Option<i64>,
        current: i64,
    },

    /// No space with this name (an `open`, `rename` or `delete` of a name
    /// nobody created), or, for a write that reached a space deleted after
    /// its repository was bound, the id of that space. It is a kind of its
    /// own, never [`CoreError::NotFound`]: an agent that read "not found"
    /// for a note would create it again, and every write in a space that is
    /// gone (a replace or a delete included) fails the same way.
    #[error("space not found: {0}")]
    SpaceNotFound(String),

    /// `create` or `rename` named a space that already exists.
    #[error("space exists: {0}")]
    SpaceExists(String),

    /// A string is not a space name (`[a-z0-9][a-z0-9-]{0,31}`); see
    /// [`crate::domain::SpaceName`].
    #[error("invalid space name: {0}")]
    InvalidSpaceName(String),

    /// A filter named an unknown field or operator, or its value does not
    /// parse for the field (e.g. a non-RFC 3339 `updated_at`).
    #[error("invalid filter: {0}")]
    InvalidFilter(String),

    /// A tail read was asked for zero lines or zero bytes (`tail_lines` and
    /// `max_bytes` must each be at least 1 when given).
    #[error("invalid tail: {0}")]
    InvalidTail(String),

    /// A line-range read was refused: a line number of 0, `first_line` after
    /// `last_line`, a range outside the note (the message says how many lines
    /// the note has), or `first_line` / `last_line` combined with `tail_lines`
    /// or `max_bytes`. The range is refused, never rounded.
    #[error("invalid lines: {0}")]
    InvalidLines(String),

    /// A page `limit` outside its range (`1..=1000`; `dump` `1..=100`;
    /// `history` `1..=50`). It is refused, not clamped.
    #[error("invalid limit: {0}")]
    InvalidLimit(String),

    /// A create (`append` or a `put` without a version) lost the race to
    /// another create twice in a row; retry.
    #[error("create of {path}: note created concurrently twice")]
    Contended { path: String },

    /// The storage adapter failed. The cause is the adapter's own error,
    /// reachable through `source()`; `Display` names only this layer.
    #[error("storage")]
    Storage(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
}

/// The one list that pairs a [`ValidationKind`] with the [`CoreError`] variant
/// carrying its message, and names the variants that are not validation.
/// Everything that depends on the pairing is built from it; nothing else
/// writes the pairing out.
macro_rules! validation_kinds {
    (
        validation { $($kind:ident => $variant:ident),+ $(,)? }
        other { $($other:pat),+ $(,)? }
    ) => {
        /// The kind of a validation error: which input was refused. It is the
        /// classification only; how a transport spells it is the transport's.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ValidationKind {
            $(
                #[doc = concat!("Carried by `CoreError::", stringify!($variant), "`.")]
                $kind,
            )+
        }

        impl ValidationKind {
            /// Every kind, in the order of the list that defines them.
            pub const ALL: &'static [ValidationKind] = &[$(ValidationKind::$kind),+];
        }

        impl CoreError {
            /// The kind when this is a validation error, `None` otherwise.
            /// This is the one answer to "is this error validation".
            pub fn validation_kind(&self) -> Option<ValidationKind> {
                match self {
                    $(CoreError::$variant(_) => Some(ValidationKind::$kind),)+
                    $($other => None,)+
                }
            }

            /// The validation error of `kind` with `detail` as its message.
            /// The inverse of [`CoreError::validation_kind`] and
            /// [`CoreError::detail`].
            pub fn validation(kind: ValidationKind, detail: String) -> CoreError {
                match kind {
                    $(ValidationKind::$kind => CoreError::$variant(detail),)+
                }
            }

            /// The message inside a validation error (without the
            /// `invalid ...: ` prefix of `Display`), `None` for any other
            /// variant.
            pub fn detail(&self) -> Option<&str> {
                match self {
                    $(CoreError::$variant(d) => Some(d.as_str()),)+
                    $($other => None,)+
                }
            }
        }
    };
}

validation_kinds! {
    validation {
        Path => InvalidPath,
        Filter => InvalidFilter,
        Tail => InvalidTail,
        Lines => InvalidLines,
        Limit => InvalidLimit,
        SpaceName => InvalidSpaceName,
    }
    other {
        CoreError::NotFound(_),
        CoreError::VersionConflict { .. },
        CoreError::SpaceNotFound(_),
        CoreError::SpaceExists(_),
        CoreError::Contended { .. },
        CoreError::Storage(_),
    }
}

impl CoreError {
    /// This error and every cause below it, joined with `": "`, on one
    /// line: `storage: error returned from database: ...`. For a
    /// variant without a source it is the same text as `Display`.
    pub fn chain(&self) -> impl std::fmt::Display + '_ {
        Chain(self)
    }
}

struct Chain<'a>(&'a dyn std::error::Error);

impl std::fmt::Display for Chain<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut prev = self.0.to_string();
        f.write_str(&prev)?;
        // Some errors (sqlx's) write their source's text in their own
        // Display and also expose it as `source()`: skip a cause whose
        // text the previous level already ends with.
        for cause in std::iter::successors(self.0.source(), |e| e.source()) {
            let text = cause.to_string();
            if !prev.ends_with(&text) {
                write!(f, ": {text}")?;
            }
            prev = text;
        }
        Ok(())
    }
}

impl From<sqlx::Error> for CoreError {
    fn from(e: sqlx::Error) -> Self {
        CoreError::Storage(Box::new(e))
    }
}

impl From<sqlx::migrate::MigrateError> for CoreError {
    fn from(e: sqlx::migrate::MigrateError) -> Self {
        CoreError::Storage(Box::new(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Error)]
    #[error("outer")]
    struct Outer(#[source] Inner);

    #[derive(Debug, Error)]
    #[error("inner")]
    struct Inner(#[source] std::io::Error);

    #[test]
    fn storage_displays_its_layer_and_chains_the_cause() {
        let e = CoreError::Storage(Box::new(std::io::Error::other("disk gone")));
        assert_eq!(e.to_string(), "storage");
        assert_eq!(e.chain().to_string(), "storage: disk gone");
    }

    #[test]
    fn chain_joins_every_level() {
        let e = CoreError::Storage(Box::new(Outer(Inner(std::io::Error::other("root")))));
        assert_eq!(e.chain().to_string(), "storage: outer: inner: root");
    }

    #[derive(Debug, Error)]
    #[error("wrap: {0}")]
    struct Wrap(#[source] std::io::Error);

    #[test]
    fn chain_skips_a_cause_the_display_already_contains() {
        let e = CoreError::Storage(Box::new(Wrap(std::io::Error::other("inner"))));
        assert_eq!(e.chain().to_string(), "storage: wrap: inner");
    }

    #[test]
    fn chain_without_source_is_display() {
        let e = CoreError::NotFound("x".into());
        assert_eq!(e.chain().to_string(), "not found: x");
    }

    #[test]
    fn every_kind_round_trips_through_its_variant() {
        assert_eq!(ValidationKind::ALL.len(), 6);
        for &kind in ValidationKind::ALL {
            let e = CoreError::validation(kind, "why".into());
            assert_eq!(e.validation_kind(), Some(kind));
            assert_eq!(e.detail(), Some("why"));
            assert!(e.to_string().ends_with(": why"), "{e}");
        }
    }

    #[test]
    fn kinds_are_distinct_and_map_to_their_variants() {
        assert!(matches!(
            CoreError::validation(ValidationKind::Lines, "x".into()),
            CoreError::InvalidLines(_)
        ));
        assert!(matches!(
            CoreError::validation(ValidationKind::SpaceName, "x".into()),
            CoreError::InvalidSpaceName(_)
        ));
        for (i, a) in ValidationKind::ALL.iter().enumerate() {
            for b in &ValidationKind::ALL[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn other_variants_are_not_validation() {
        let others = [
            CoreError::NotFound("x".into()),
            CoreError::VersionConflict {
                path: "a".into(),
                expected: None,
                current: 1,
            },
            CoreError::SpaceNotFound("x".into()),
            CoreError::SpaceExists("x".into()),
            CoreError::Contended { path: "a".into() },
            CoreError::Storage(Box::new(std::io::Error::other("e"))),
        ];
        for e in &others {
            assert_eq!(e.validation_kind(), None, "{e}");
            assert_eq!(e.detail(), None, "{e}");
        }
    }

    #[test]
    fn contended_display() {
        let e = CoreError::Contended { path: "a/b".into() };
        assert_eq!(
            e.to_string(),
            "create of a/b: note created concurrently twice"
        );
    }
}
