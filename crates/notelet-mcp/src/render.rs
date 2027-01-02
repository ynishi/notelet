//! Markdown to HTML for the browser view ([`crate::ui`]), and the HTML /
//! URL escaping the view's templates use.
//!
//! A note body is untrusted text, so the renderer produces no active
//! content:
//!
//! - raw HTML in the Markdown (blocks and inline) is shown as escaped text,
//!   never passed through;
//! - a link keeps its `href` only when the URL is relative or uses `http`,
//!   `https` or `mailto`; any other scheme (`javascript:`, `data:`, ...)
//!   drops the link and keeps its text;
//! - an image is never loaded: it becomes a link to its URL (under the same
//!   rule) with the alt text as the label, so viewing a note fetches nothing
//!   from another host.
//!
//! Headings carry an `id`, a `¶` link and, for a note page, the reference of
//! the section ([`note_markdown`]); all of it is generated here from the
//! escaped heading line, never from raw HTML.
//!
//! Links are not resolved against the store: a relative link in a note is
//! whatever the browser makes of it. (The view serves a note at
//! `/ui/s/<space>/note/<path>`, so a relative link resolves inside the same
//! space, and an absolute `/ui/...` link written in a note reaches the space
//! of the reader's token through the redirect of the old URLs, see
//! [`crate::ui`]. The renderer builds no link to a space or a note itself.)
//!
//! **A reference is relative to its space.** `notelet:<path>@v<version>` (and
//! the section form, [`note_markdown`]) names a path and a version and no
//! space. That was decided on purpose, so that references already written in
//! notes keep working: a reference means the note at that path *in the space
//! the reader is in*, and resolved in another space it names another note (or
//! none). A reference does not cross spaces, and nothing says which space it
//! came from; the browser view shows it inside a page of one space, which is
//! the only context it has. This is one of the places where local state
//! does not record its space (see [`crate`], "Spaces").
//!
//! Only Markdown notes go through the Markdown renderer. [`is_markdown_path`]
//! decides on the extension of the last path segment (none, `md`,
//! `markdown` or `mdx`, ASCII case-insensitive, is Markdown); every other note is
//! source text and [`note_code`] shows it as one `<pre class="code">` with an
//! `id="L<n>"` per line, escaped, with no section references.

use std::collections::HashSet;
use std::ops::Range;

use notelet_core::Lines;
use pulldown_cmark::{html, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};

/// The reference of a whole note: `notelet:<path>@v<version>`. It has no
/// space: it is relative to the space it is read in (see the module doc).
pub fn note_ref(path: &str, version: i64) -> String {
    format!("notelet:{path}@v{version}")
}

/// Render a Markdown body to an HTML fragment without section references
/// (no surrounding page). Tests only; the note page uses [`note_markdown`].
///
/// Every heading gets a GitHub-style `id` and a `¶` link to it; see
/// [`note_markdown`] for the section references.
#[cfg(test)]
pub fn markdown(body: &str) -> String {
    render(body, None)
}

/// Render a Markdown body to an HTML fragment (no surrounding page). Every
/// heading gets a GitHub-style `id` and a `¶` link to it, and right after
/// the heading element (not inside it, so the heading's text stays the
/// heading) comes the reference of its section, `notelet:<path>@v<version>#L<first>-L<last>
/// "<heading line>"`, as `<code class="ref">` (the page's CSS makes one
/// click select it).
///
/// Lines are 1-based lines of `body` as `note_get` returns it: the definition
/// is [`notelet_core::Lines`], the same one `note_get`'s `first_line` /
/// `last_line` use, so `#L<first>-L<last>` read there returns exactly the
/// section. A section
/// runs from its heading line to the line before the next heading of the
/// same or a higher level, or to the last line of the body. `<heading
/// line>` is the heading's source line as written (the text line of a
/// setext heading), trimmed and HTML-escaped. A body without headings gets
/// no section reference. Ids are the lowercase text of the heading with
/// spaces as `-`, punctuation other than `-` and `_` dropped and non-ASCII
/// letters and digits kept; a repeat gets `-1`, `-2`, ...; an empty slug is
/// `section`.
pub fn note_markdown(body: &str, path: &str, version: i64) -> String {
    render(body, Some((path, version)))
}

/// What follows the last `.` of the last path segment of `path`, if it has
/// a `.` (so `a.` gives `""` and `.bashrc` gives `"bashrc"`).
fn extension(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map(|(_, ext)| ext)
}

/// Whether a note at `path` is shown as Markdown: the last path segment has
/// no `.`, or its extension is `md`, `markdown` or `mdx` (ASCII
/// case-insensitive). A dotted name such as `v0.8.0`, `.bashrc` or `a.` is
/// not Markdown; give it `.md`. Anything else is shown as code by
/// [`note_code`].
pub fn is_markdown_path(path: &str) -> bool {
    match extension(path) {
        None => true,
        Some(ext) => ["md", "markdown", "mdx"]
            .iter()
            .any(|m| ext.eq_ignore_ascii_case(m)),
    }
}

/// Render a non-Markdown body as an HTML fragment:
/// `<pre class="code"><code class="language-<ext>"><span id="L1">…</span>\n<span id="L2">…</span></code></pre>`.
///
/// Lines are those of [`notelet_core::Lines`] (`Lines::text`: the same items
/// as `body.lines()`, so a `\r` before a `\n` is not shown), numbered from 1
/// as in `note_get` and the `#L<a>-L<b>` references; each is HTML-escaped and wrapped in a span whose
/// `id` is `L<n>`, and the spans are joined with `\n`. `<ext>` is the
/// lowercased extension of the last segment of `path`; the `class` is left
/// out when there is no extension or it has a character other than ASCII
/// alphanumerics, `+`, `-` and `_`. The body is never interpreted, so a
/// Markdown fence inside it stays inside the `<pre>`.
pub fn note_code(body: &str, path: &str) -> String {
    let ext = extension(path).map(|e| e.to_ascii_lowercase()).filter(|e| {
        !e.is_empty()
            && e.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_'))
    });
    let class = ext
        .map(|e| format!(r#" class="language-{e}""#))
        .unwrap_or_default();
    let index = Lines::of(body);
    let spans: Vec<String> = (1..=index.count())
        .filter_map(|n| {
            index
                .text(n)
                .map(|l| format!(r#"<span id="L{n}">{}</span>"#, escape(l)))
        })
        .collect();
    format!(
        r#"<pre class="code"><code{class}>{}</code></pre>"#,
        spans.join("\n")
    )
}

/// One heading found in the body.
struct Heading {
    level: usize,
    id: String,
    /// The heading's source line, trimmed.
    line: String,
    first: usize,
    last: usize,
}

/// GitHub-style slug of heading text (before de-duplication).
fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if c == '-' || c == '_' {
            out.push(c);
        } else if c.is_whitespace() {
            out.push('-');
        }
    }
    if out.is_empty() {
        "section".to_string()
    } else {
        out
    }
}

/// Find the headings of `events` (with their byte ranges) and compute ids
/// and line ranges.
fn headings(body: &str, events: &[(Event<'_>, Range<usize>)]) -> Vec<Heading> {
    // Line numbers are `Lines` of the core, the same definition `note_get`
    // uses for `first_line` / `last_line`. A body with no lines has no
    // heading, so there is nothing to number.
    let lines = Lines::of(body);
    let total_lines = lines.count() as usize;
    let mut found: Vec<Heading> = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    let mut text: Option<String> = None;
    for (ev, range) in events {
        match ev {
            Event::Start(Tag::Heading { level, .. }) => {
                let first = lines.line_at(range.start) as usize;
                let line = body[range.clone()]
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                found.push(Heading {
                    level: heading_level(*level),
                    id: String::new(),
                    line,
                    first,
                    last: total_lines,
                });
                text = Some(String::new());
            }
            Event::End(TagEnd::Heading(_)) => {
                let base = slug(&text.take().unwrap_or_default());
                let mut id = base.clone();
                let mut n = 0;
                while !used.insert(id.clone()) {
                    n += 1;
                    id = format!("{base}-{n}");
                }
                if let Some(h) = found.last_mut() {
                    h.id = id;
                }
            }
            Event::Text(s) | Event::Code(s) | Event::Html(s) | Event::InlineHtml(s) => {
                if let Some(t) = text.as_mut() {
                    t.push_str(s);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(t) = text.as_mut() {
                    t.push(' ');
                }
            }
            _ => {}
        }
    }
    for i in 0..found.len() {
        let level = found[i].level;
        if let Some(next) = found[i + 1..].iter().find(|h| h.level <= level) {
            found[i].last = next.first.saturating_sub(1).max(found[i].first);
        }
    }
    found
}

fn heading_level(l: HeadingLevel) -> usize {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn render(body: &str, refs: Option<(&str, i64)>) -> String {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let parsed: Vec<(Event<'_>, Range<usize>)> =
        Parser::new_ext(body, opts).into_offset_iter().collect();
    let found = headings(body, &parsed);
    let mut next_heading = found.iter();
    let mut current: Option<&Heading> = None;
    // For each open link / image: was its start event kept?
    let mut open: Vec<bool> = Vec::new();
    let events = parsed.into_iter().filter_map(|(ev, _)| match ev {
        Event::Start(Tag::Heading { level, .. }) => {
            current = next_heading.next();
            let id = current.map(|h| h.id.as_str()).unwrap_or("section");
            Some(Event::Html(
                format!("<h{} id=\"{}\">", heading_level(level), escape(id)).into(),
            ))
        }
        Event::End(TagEnd::Heading(level)) => {
            let mut tail = String::new();
            let mut reference = String::new();
            if let Some(h) = current.take() {
                let id = escape(&h.id);
                tail.push_str(&format!(" <a class=\"anchor\" href=\"#{id}\">¶</a>"));
                if let Some((path, version)) = refs {
                    reference = format!(
                        "<p class=\"refline\"><code class=\"ref\">{}#L{}-L{} \"{}\"</code></p>\n",
                        escape(&note_ref(path, version)),
                        h.first,
                        h.last,
                        escape(&h.line)
                    );
                }
            }
            tail.push_str(&format!("</h{}>\n", heading_level(level)));
            tail.push_str(&reference);
            Some(Event::Html(tail.into()))
        }
        Event::Html(s) | Event::InlineHtml(s) => Some(Event::Text(s)),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            let keep = safe_href(&dest_url);
            open.push(keep);
            keep.then_some(Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }))
        }
        Event::Start(Tag::Image {
            dest_url,
            title,
            id,
            ..
        }) => {
            let keep = safe_href(&dest_url);
            open.push(keep);
            keep.then_some(Event::Start(Tag::Link {
                link_type: LinkType::Inline,
                dest_url,
                title,
                id,
            }))
        }
        Event::End(TagEnd::Link) | Event::End(TagEnd::Image) => open
            .pop()
            .unwrap_or(false)
            .then_some(Event::End(TagEnd::Link)),
        other => Some(other),
    });
    let mut out = String::with_capacity(body.len() * 3 / 2);
    html::push_html(&mut out, events);
    out
}

/// `true` when `url` is relative (no scheme) or its scheme is `http`,
/// `https` or `mailto`. Browsers ignore ASCII whitespace and control
/// characters inside a scheme (`java\tscript:`), so those are removed
/// before comparing.
pub fn safe_href(url: &str) -> bool {
    let Some(colon) = url.find(':') else {
        return true;
    };
    // A ':' after the first '/', '?' or '#' is part of a relative URL.
    if url[..colon].contains(['/', '?', '#']) {
        return true;
    }
    let scheme: String = url[..colon]
        .chars()
        .filter(|c| !(c.is_ascii_whitespace() || c.is_ascii_control()))
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(scheme.as_str(), "http" | "https" | "mailto")
}

/// Escape text for an HTML element body or a double-quoted attribute.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Percent-encode a query-string value (everything but RFC 3986
/// unreserved characters).
pub fn query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `text` as a QR code, an inline `<svg>` element (black modules on a white
/// ground with a quiet zone, so it scans in a dark page too). The `<svg>` is
/// drawing only: no script, no external reference, so the page's
/// `Content-Security-Policy` needs no change. `Err` when `text` cannot be
/// encoded (too long: a login URL is a few hundred bytes, far below the
/// limit) or when the rendering has no `<svg>` element; the caller shows no
/// image rather than a broken one.
pub fn qr_svg(text: &str) -> Result<String, QrError> {
    use qrcode::render::svg;
    let code = qrcode::QrCode::new(text.as_bytes()).map_err(QrError::Encode)?;
    let doc = code
        .render::<svg::Color>()
        .min_dimensions(240, 240)
        .quiet_zone(true)
        .build();
    // drop the XML declaration (and any doctype): the element goes in HTML
    match doc.find("<svg") {
        Some(at) => Ok(doc[at..].to_string()),
        None => Err(QrError::Empty),
    }
}

/// Why [`qr_svg`] made no image.
#[derive(Debug, thiserror::Error)]
pub enum QrError {
    /// The text cannot be encoded as a QR code (too long).
    #[error("the text cannot be encoded as a QR code: {0:?}")]
    Encode(qrcode::types::QrError),
    /// The renderer produced no `<svg>` element.
    #[error("the QR code rendered to no <svg> element")]
    Empty,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_qr_code_is_an_inline_svg_without_script() {
        let svg = qr_svg("https://notes.invalid/ui/login?code=abc").unwrap();
        assert!(svg.starts_with("<svg"), "{svg}");
        assert!(svg.trim_end().ends_with("</svg>"), "{svg}");
        assert!(!svg.contains("<script") && !svg.contains("href"), "{svg}");
    }

    #[test]
    fn a_text_too_long_for_a_qr_code_is_an_error() {
        let err = qr_svg(&"x".repeat(5000)).unwrap_err();
        assert!(matches!(err, QrError::Encode(_)), "{err}");
        assert!(err.to_string().contains("QR code"), "{err}");
    }

    #[test]
    fn raw_html_is_escaped_text() {
        let out = markdown("# a\n<script>x</script>");
        assert!(out.contains(r#"<h1 id="a">a "#), "{out}");
        assert!(out.contains("&lt;script&gt;"), "{out}");
        assert!(!out.contains("<script>"), "{out}");
    }

    #[test]
    fn inline_html_is_escaped_text() {
        let out = markdown("hi <img src=x onerror=alert(1)> there");
        assert!(!out.contains("<img"), "{out}");
        assert!(out.contains("&lt;img"), "{out}");
    }

    #[test]
    fn javascript_link_loses_its_href() {
        let out = markdown("[x](javascript:alert(1))");
        assert!(!out.contains("href"), "{out}");
        assert!(!out.to_ascii_lowercase().contains("javascript"), "{out}");
        assert!(out.contains('x'), "{out}");
        let out = markdown("[y](<JaVa\tScript:alert(1)>)");
        assert!(!out.contains("href"), "{out}");
    }

    #[test]
    fn ordinary_link_is_an_anchor() {
        let out = markdown("[x](https://example.com/a)");
        assert!(
            out.contains(r#"<a href="https://example.com/a">x</a>"#),
            "{out}"
        );
        let out = markdown("[r](other.md)");
        assert!(out.contains(r#"<a href="other.md">r</a>"#), "{out}");
    }

    #[test]
    fn image_becomes_a_link_and_is_not_loaded() {
        let out = markdown("![alt](https://example.com/i.png)");
        assert!(!out.contains("<img"), "{out}");
        assert!(
            out.contains(r#"<a href="https://example.com/i.png">alt</a>"#),
            "{out}"
        );
        let out = markdown("![alt](data:image/png;base64,AAAA)");
        assert!(!out.contains("<img") && !out.contains("href"), "{out}");
    }

    #[test]
    fn code_note_is_escaped_numbered_and_not_markdown() {
        let out = note_code("# x\n<b>\n__init__\n", "n/a.py");
        assert!(!out.contains("<h1"), "{out}");
        assert!(!out.contains("<b>") && !out.contains("<strong"), "{out}");
        assert!(out.contains("&lt;b&gt;"), "{out}");
        assert!(out.contains("__init__"), "{out}");
        assert!(
            out.contains(r#"id="L1""#) && out.contains(r#"id="L3""#),
            "{out}"
        );
        assert!(!out.contains(r#"id="L4""#), "{out}");
        assert!(out.contains(r#"class="language-py""#), "{out}");
        assert!(out.starts_with(r#"<pre class="code">"#), "{out}");
        assert_eq!(
            note_code("", "a.py"),
            r#"<pre class="code"><code class="language-py"></code></pre>"#
        );
        assert_eq!(
            note_code("x", "a.b c"),
            r#"<pre class="code"><code><span id="L1">x</span></code></pre>"#
        );
    }

    #[test]
    fn code_note_handles_crlf() {
        let out = note_code("a\r\nb\r\n", "n/a.txt");
        assert_eq!(out.matches("<span").count(), 2, "{out}");
        assert!(!out.contains('\r'), "{out}");
        // exactly what the view showed before `Lines`: `\r` dropped, one span a line
        assert_eq!(
            out,
            r#"<pre class="code"><code class="language-txt"><span id="L1">a</span>
<span id="L2">b</span></code></pre>"#
        );
        // a final line without a newline, and an empty line in the middle
        assert_eq!(
            note_code("a\n\nb", "x"),
            "<pre class=\"code\"><code><span id=\"L1\">a</span>\n<span id=\"L2\"></span>\n<span id=\"L3\">b</span></code></pre>"
        );
    }

    /// The reference a person is given for a section, read with
    /// `first_line` / `last_line` as `note_get` does, starts at the
    /// section's heading line and ends before the next section of its level:
    /// the browser view and `note_get` count lines by the same definition.
    #[test]
    fn a_section_reference_read_as_a_line_range_is_that_section() {
        use notelet_core::{Excerpt, LineRange, Note, NoteView};

        let body = "# A\r\ntext\r\n## B\r\nb\r\n### C\r\nc\r\n## D\r\nd\r\n# E\r\ne";
        let note = |body: &str| Note {
            path: notelet_core::NotePath::parse("n/a.md").unwrap(),
            body: body.into(),
            version: 3,
            updated_at: jiff::Timestamp::now(),
            updated_by: "t".into(),
        };
        let refs = sections(body);
        assert_eq!(refs.len(), 5);
        let expected_first_lines = ["# A", "## B", "### C", "## D", "# E"];
        for (r, heading) in refs.iter().zip(expected_first_lines) {
            let range = r.split('#').nth(1).unwrap().split(' ').next().unwrap();
            let (first, last) = range
                .strip_prefix('L')
                .unwrap()
                .split_once("-L")
                .map(|(a, b)| (a.parse::<u32>().unwrap(), b.parse::<u32>().unwrap()))
                .unwrap();
            let excerpt = Excerpt::Lines(LineRange::new(Some(first), Some(last)).unwrap());
            let view = NoteView::of(note(body), &excerpt).unwrap();
            assert!(view.body.starts_with(heading), "{r}: {:?}", view.body);
            assert_eq!(view.body.lines().count() as u32, last - first + 1, "{r}");
        }
        // the whole-note reference reads the whole body
        let last_section = refs.last().unwrap();
        assert!(last_section.contains("L9-L10"), "{last_section}");
    }

    #[test]
    fn code_note_keeps_a_fence_inside_one_pre() {
        let out = note_code("a\n```\nb\n```\n", "n/a.sh");
        assert_eq!(out.matches("<pre").count(), 1, "{out}");
        assert_eq!(out.matches("</pre>").count(), 1, "{out}");
        assert!(out.contains("```"), "{out}");
    }

    #[test]
    fn markdown_path_is_decided_by_the_last_segment_extension() {
        for p in [
            "n/a.md",
            "n/a.MD",
            "n/a.markdown",
            "n/a.mdx",
            "n/a.MDX",
            "n/README",
            "a.b/c",
            "n",
        ] {
            assert!(is_markdown_path(p), "{p}");
        }
        for p in [
            "n/a.py",
            "n/a.sh",
            "n/a.tsv",
            "n/.bashrc",
            "n/a.",
            "n/v0.8.0",
            "n/a.md.bak",
            "a.md/x.py",
        ] {
            assert!(!is_markdown_path(p), "{p}");
        }
        assert!(note_markdown("# H\n", "n/a.md", 1).contains("<h1"));
    }

    #[test]
    fn escape_and_query_value() {
        assert_eq!(
            escape(r#"<a href="x">&'"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        assert_eq!(query_value("a b&c/d"), "a%20b%26c%2Fd");
    }

    fn sections(body: &str) -> Vec<String> {
        note_markdown(body, "n/a.md", 3)
            .split("<code class=\"ref\">")
            .skip(1)
            .map(|s| s[..s.find("</code>").unwrap()].to_string())
            .collect()
    }

    #[test]
    fn ids_and_duplicates() {
        let out = markdown(
            "# Hello, World!

## a_b-c

## Hello World

## Hello World

## !!

## 移行順
",
        );
        for id in [
            "hello-world",
            "a_b-c",
            "hello-world-1",
            "hello-world-2",
            "section",
            "移行順",
        ] {
            assert!(out.contains(&format!(r##"id="{id}""##)), "{id}: {out}");
            assert!(
                out.contains(&format!(r##"href="#{id}">¶</a>"##)),
                "{id}: {out}"
            );
        }
    }

    #[test]
    fn section_ranges_nest_and_end() {
        let body = "# A
text
## B
b
### C
c
## D
d
# E
e
";
        assert_eq!(
            sections(body),
            [
                "notelet:n/a.md@v3#L1-L8 \"# A\"",
                "notelet:n/a.md@v3#L3-L6 \"## B\"",
                "notelet:n/a.md@v3#L5-L6 \"### C\"",
                "notelet:n/a.md@v3#L7-L8 \"## D\"",
                "notelet:n/a.md@v3#L9-L10 \"# E\"",
            ]
        );
    }

    #[test]
    fn heading_at_line_one_setext_and_no_trailing_newline() {
        let s = sections(
            "Title
=====
x

Sub
---
y",
        );
        assert_eq!(
            s,
            [
                "notelet:n/a.md@v3#L1-L7 \"Title\"",
                "notelet:n/a.md@v3#L5-L7 \"Sub\"",
            ]
        );
    }

    #[test]
    fn no_headings_no_section_reference() {
        let out = note_markdown(
            "just text
",
            "n/a.md",
            1,
        );
        assert!(!out.contains("class=\"ref\""), "{out}");
    }

    #[test]
    fn heading_line_is_escaped_and_quotes_survive() {
        let out = note_markdown("## say \"hi\" <b>x</b>\n", "n/a.md", 2);
        assert!(
            out.contains("#L1-L1 \"## say &quot;hi&quot; &lt;b&gt;x&lt;/b&gt;\"</code>"),
            "{out}"
        );
        assert!(!out.contains("<b>"), "{out}");
    }

    #[test]
    fn example_two_sections() {
        let out = note_markdown(
            "# One
a
## Two
b
",
            "n/a.md",
            7,
        );
        assert!(
            out.starts_with(
                r###"<h1 id="one">One <a class="anchor" href="#one">¶</a></h1>
<p class="refline"><code class="ref">notelet:n/a.md@v7#L1-L4 "# One"</code></p>"###
            ),
            "{out}"
        );
    }
}
