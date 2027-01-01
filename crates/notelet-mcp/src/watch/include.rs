//! Which paths under the file root `watch` looks at: the one place that
//! decides whether a directory is entered and whether a file is a target.
//!
//! A pattern is `/`-separated and matches a path segment by segment; `*`
//! matches zero or more characters inside one segment, and there is no `**`,
//! `?` or `[...]`. A directory is entered only when it matches the leading
//! segments of a pattern that is longer than it is, so nothing deeper than the
//! deepest pattern is ever read. That is what keeps large trees (build output,
//! say) out of the walk.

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
    patterns: Vec<Vec<String>>,
    /// Lower case, without the leading dot.
    extensions: Vec<String>,
}

impl Select {
    /// Check the patterns and the extensions. Both lists need at least one
    /// entry; there is no default for either.
    pub fn parse(include: &[String], ext: &[String]) -> anyhow::Result<Self> {
        anyhow::ensure!(!include.is_empty(), "--include needs at least one pattern");
        anyhow::ensure!(!ext.is_empty(), "--ext needs at least one extension");
        let mut patterns = Vec::with_capacity(include.len());
        for raw in include {
            anyhow::ensure!(
                !raw.starts_with('/'),
                "--include {raw:?}: an absolute path is refused, write the pattern relative to \
                 the file root"
            );
            let mut segments = Vec::new();
            for segment in raw.split('/') {
                anyhow::ensure!(!segment.is_empty(), "--include {raw:?}: an empty segment");
                anyhow::ensure!(
                    segment != "." && segment != "..",
                    "--include {raw:?}: `.` and `..` are refused"
                );
                anyhow::ensure!(
                    !segment.contains("**") && !segment.contains(['?', '[']),
                    "--include {raw:?}: only `*` inside one segment is supported (no `**`, `?` \
                     or `[...]`)"
                );
                segments.push(segment.to_string());
            }
            patterns.push(segments);
        }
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
        let leads = |pattern: &[String]| {
            pattern
                .iter()
                .zip(segments)
                .all(|(p, s)| matches_segment(p, s))
        };
        if is_dir {
            let deeper = self
                .patterns
                .iter()
                .any(|p| p.len() > segments.len() && leads(p));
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
        let pattern = self
            .patterns
            .iter()
            .any(|p| p.len() == segments.len() && leads(p));
        if extension && pattern {
            Verdict::Target
        } else {
            Verdict::Outside
        }
    }
}

/// Whether `name` matches `pattern`, where `*` is zero or more characters.
fn matches_segment(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    // `split` always yields a first part
    let head = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(head) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(tail) = parts.pop() else {
        // no `*` at all
        return rest.is_empty();
    };
    for part in parts {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(tail)
}
