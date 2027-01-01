//! Which paths under the file root `watch` looks at: the one place that
//! decides whether a directory is entered and whether a file is a target.
//!
//! The patterns are [`crate::pattern`]'s. A directory is entered only when it
//! matches the leading segments of a pattern that is longer than it is, so
//! nothing deeper than the deepest pattern is ever read. That is what keeps
//! large trees (build output, say) out of the walk.

use crate::pattern::Pattern;

/// What a path under the root is to `watch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A directory that can hold targets: read it.
    Descend,
    /// A file that a pattern and the extension list both match.
    Target,
    /// Neither.
    Outside,
}

/// The `--include` patterns and the `--ext` list, checked once at start.
#[derive(Debug, Clone)]
pub struct Select {
    patterns: Vec<Pattern>,
    /// Lower case, without the leading dot.
    extensions: Vec<String>,
}

impl Select {
    /// Check the patterns and the extensions. Both lists need at least one
    /// entry; there is no default for either.
    pub fn parse(include: &[String], ext: &[String]) -> anyhow::Result<Self> {
        anyhow::ensure!(!include.is_empty(), "--include needs at least one pattern");
        anyhow::ensure!(!ext.is_empty(), "--ext needs at least one extension");
        let patterns = include
            .iter()
            .map(|raw| Pattern::parse(raw, "--include"))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut extensions = Vec::with_capacity(ext.len());
        for raw in ext {
            anyhow::ensure!(
                !raw.is_empty() && !raw.starts_with('.') && !raw.contains('/'),
                "--ext {raw:?}: write an extension without the dot, e.g. `md`"
            );
            extensions.push(raw.to_lowercase());
        }
        Ok(Self {
            patterns,
            extensions,
        })
    }

    /// Judge the path made of `segments` (relative to the root, never empty).
    pub fn judge(&self, segments: &[&str], is_dir: bool) -> Verdict {
        if is_dir {
            let deeper = self.patterns.iter().any(|p| p.goes_below(segments));
            return if deeper {
                Verdict::Descend
            } else {
                Verdict::Outside
            };
        }
        let Some(name) = segments.last() else {
            return Verdict::Outside;
        };
        let name = name.to_lowercase();
        let extension = self
            .extensions
            .iter()
            .any(|e| name.strip_suffix(e).is_some_and(|s| s.ends_with('.')));
        let pattern = self.patterns.iter().any(|p| p.matches(segments));
        if extension && pattern {
            Verdict::Target
        } else {
            Verdict::Outside
        }
    }
}
