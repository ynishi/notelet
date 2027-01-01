//! A path pattern: `/`-separated, matched segment by segment; `*` matches
//! zero or more characters inside one segment, and there is no `**`, `?` or
//! `[...]`. [`crate::watch`] takes them as `--include`,
//! [`crate::write_files`] as `NOTELET_WRITE_FILES`.

/// One checked pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern(Vec<String>);

impl Pattern {
    /// Check `raw`. `from` names the setting it came from and starts the
    /// error message.
    pub fn parse(raw: &str, from: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !raw.starts_with('/'),
            "{from} {raw:?}: an absolute path is refused, write the pattern relative to \
             the file root"
        );
        let mut segments = Vec::new();
        for segment in raw.split('/') {
            anyhow::ensure!(!segment.is_empty(), "{from} {raw:?}: an empty segment");
            anyhow::ensure!(
                segment != "." && segment != "..",
                "{from} {raw:?}: `.` and `..` are refused"
            );
            anyhow::ensure!(
                !segment.contains("**") && !segment.contains(['?', '[']),
                "{from} {raw:?}: only `*` inside one segment is supported (no `**`, `?` \
                 or `[...]`)"
            );
            segments.push(segment.to_string());
        }
        Ok(Self(segments))
    }

    /// Whether the pattern has more segments than `path`, and its leading
    /// ones match them: something under `path` can match.
    pub fn goes_below(&self, path: &[&str]) -> bool {
        self.0.len() > path.len() && self.leading(path)
    }

    /// Whether the path made of `path` matches, segment for segment.
    pub fn matches(&self, path: &[&str]) -> bool {
        self.0.len() == path.len() && self.leading(path)
    }

    fn leading(&self, path: &[&str]) -> bool {
        self.0.iter().zip(path).all(|(p, s)| matches_segment(p, s))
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
