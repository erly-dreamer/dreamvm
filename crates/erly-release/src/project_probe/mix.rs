//! Mix `deps.tree --format=plain` subprocess wrapper and parser.

use std::path::Path;
use std::process::Command;

use super::error::{ParseError, ProbeError};
use super::scm_url::has_scm_uri_scheme;
use super::types::{DepNode, DepTree, SourceTag, ToolKind, VersionSpec};
use super::{Line, clean_lines, numbered_lines, run_tool};

// Depth cap: correctness bound, not a security limit (trust model: user's own
// toolchain).  Real-world dep trees top out well below this; at 128 levels the
// recursion is almost certainly a fabricated or corrupt input.
const PARSER_DEPTH_CAP: usize = 128;

// ---------------------------------------------------------------------------
// Subprocess wrapper
// ---------------------------------------------------------------------------

/// Run `mix deps.tree --format=plain` in `root` and parse the output.
///
/// Mix puts the tree on stdout and warnings/progress (`Resolving Hex
/// dependencies...`, locale warnings) on stderr; we read stdout. If the
/// command exits non-zero, returns `ProbeError::NonZeroExit`. The caller can
/// inspect `stderr` to distinguish "not a Mix project" (stderr contains
/// "Could not find a Mix.Project") from genuine resolution failures.
pub fn mix_deps_tree(root: &Path) -> Result<DepTree, ProbeError> {
    let stdout = run_tool(ToolKind::Mix, mix_command(), root)?;
    parse_mix_deps_tree(&stdout).map_err(ProbeError::from)
}

fn mix_command() -> Command {
    let mut command = Command::new("mix");
    command.args(["deps.tree", "--format=plain"]);
    command
}

// ---------------------------------------------------------------------------
// Pure parser
// ---------------------------------------------------------------------------

/// Parse the plain-text output of `mix deps.tree --format=plain`.
///
/// Accepts both real UTF-8 box-drawing characters and the `\x{NNNN}` literal
/// escape form (produced when the Erlang VM runs in Latin-1 locale); both
/// forms are decoded via `latin1_escape::decode_latin1_escapes`
/// before parsing. Umbrella output, one `==> app` section per child app,
/// yields one root per section.
pub fn parse_mix_deps_tree(text: &str) -> Result<DepTree, ParseError> {
    // Strip ANSI escape sequences and decode any \x{NNNN} sequences. Mix's
    // interactive output wraps bright/dim sequences around tokens like
    // ` *override*` via IO.ANSI.format/1; the pure parser should not require
    // the caller to pre-strip, and the subprocess wrapper relies on this pass.
    let cleaned = clean_lines(text);
    let lines = numbered_lines(cleaned.iter().map(String::as_str), |l| {
        !l.trim().is_empty() && !l.trim_start().starts_with("Resolving ")
    });

    // `deps.tree` is a recursive task: in an umbrella, Mix runs it in each
    // child app and prints a `==> app` header before that app's tree. Each
    // section between headers is one tree whose first row is its root.
    let mut roots = Vec::new();
    for section in lines.split(|line| line.text.starts_with("==> ")) {
        let Some(root_line) = section.first() else {
            continue;
        };
        let (children, _) = parse_mix_children(section, 1, 0)?;
        // Mix's plain format does not emit a version or source tag on the
        // root line. We synthesise `ProjectApp` to mirror rebar3's explicit
        // tag and use `VersionSpec::None` rather than an empty requirement.
        roots.push(DepNode {
            name: root_line.text.trim().to_string(),
            version: VersionSpec::None,
            source: SourceTag::ProjectApp,
            is_override: false,
            children,
        });
    }

    if roots.is_empty() {
        return Err(ParseError {
            tool: ToolKind::Mix,
            line: 0,
            detail: "empty input".into(),
        });
    }
    Ok(DepTree { roots })
}

// ---------------------------------------------------------------------------
// Internal: depth-aware recursive descent parser
// ---------------------------------------------------------------------------

/// Compute the depth of a mix dep line by counting 4-char indent units.
///
/// The format is: N * (4-char continuation unit) + (4-char branch prefix).
/// Depth = N + 1.
///
/// Continuation units in plain format: `|   ` or `    ` (4 ASCII bytes).
/// Branch prefixes: `|-- ` or `` `-- `` (4 bytes).
///
/// UTF-8 box-drawing equivalents are also handled:
///   - `│   ` = U+2502 (3 bytes) + 3 spaces = 6 bytes per unit
///   - `├── ` or `└── ` as branch prefix
///
/// Depth 1 = no continuation, just a branch prefix.
fn mix_line_depth(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut depth = 0;

    loop {
        // Check for branch prefix (terminal): if the next token IS a branch,
        // we're done counting depth units.
        if is_mix_branch_prefix_at(bytes, i) {
            break;
        }

        // Check for plain-ASCII continuation unit: `|   ` (4 bytes)
        if i + 4 <= bytes.len() && bytes[i] == b'|' && &bytes[i + 1..i + 4] == b"   " {
            i += 4;
            depth += 1;
            continue;
        }
        // Check for 4-space continuation: `    ` (4 bytes)
        if i + 4 <= bytes.len() && &bytes[i..i + 4] == b"    " {
            i += 4;
            depth += 1;
            continue;
        }
        // Check for UTF-8 `│   ` continuation: U+2502 (3 bytes) + 3 spaces = 6 bytes
        if i + 6 <= bytes.len()
            && &bytes[i..i + 3] == b"\xe2\x94\x82"
            && &bytes[i + 3..i + 6] == b"   "
        {
            i += 6;
            depth += 1;
            continue;
        }

        // No recognized continuation and no branch prefix: bail.
        break;
    }

    depth + 1
}

/// Return true if `bytes[i..]` starts with a mix branch prefix.
fn is_mix_branch_prefix_at(bytes: &[u8], i: usize) -> bool {
    if i + 4 > bytes.len() {
        return false;
    }
    // `|-- ` (ASCII mid child)
    if &bytes[i..i + 4] == b"|-- " {
        return true;
    }
    // `` `-- `` (ASCII last child)
    if bytes[i] == b'`' && i + 4 <= bytes.len() && &bytes[i..i + 4] == b"`-- " {
        return true;
    }
    // UTF-8 `├── ` (U+251C U+2500 U+2500 SPACE = 3+3+3+1 = 10 bytes)
    if bytes.len() >= i + 10
        && &bytes[i..i + 3] == b"\xe2\x94\x9c"
        && &bytes[i + 3..i + 6] == b"\xe2\x94\x80"
        && &bytes[i + 6..i + 9] == b"\xe2\x94\x80"
        && bytes[i + 9] == b' '
    {
        return true;
    }
    // UTF-8 `└── ` (U+2514 U+2500 U+2500 SPACE)
    if bytes.len() >= i + 10
        && &bytes[i..i + 3] == b"\xe2\x94\x94"
        && &bytes[i + 3..i + 6] == b"\xe2\x94\x80"
        && &bytes[i + 6..i + 9] == b"\xe2\x94\x80"
        && bytes[i + 9] == b' '
    {
        return true;
    }
    false
}

/// Parse children at depth `parent_depth + 1` starting from `lines[start]`.
///
/// Returns `(children_vec, next_index)` where `next_index` is the first line
/// after this group (at depth <= parent_depth or end of slice).
fn parse_mix_children(
    lines: &[Line<'_>],
    start: usize,
    parent_depth: usize,
) -> Result<(Vec<DepNode>, usize), ParseError> {
    if parent_depth >= PARSER_DEPTH_CAP {
        return Err(ParseError {
            tool: ToolKind::Mix,
            // The row that would nest one level too deep.
            line: lines[start - 1].number,
            detail: format!(
                "nesting depth limit exceeded ({PARSER_DEPTH_CAP}): input is likely \
                 corrupt or artificially constructed"
            ),
        });
    }
    let target_depth = parent_depth + 1;
    let mut children = Vec::new();
    let mut i = start;

    while i < lines.len() {
        let line = lines[i];
        let depth = mix_line_depth(line.text);

        if depth < target_depth {
            // Shallower level: stop, hand back control.
            break;
        }
        if depth == target_depth {
            let (name, version, source, is_override) = parse_mix_dep_line(line.text, line.number)?;
            let (sub_children, next) = parse_mix_children(lines, i + 1, target_depth)?;
            children.push(DepNode {
                name,
                version,
                source,
                is_override,
                children: sub_children,
            });
            i = next;
        } else {
            // Depth gap: a line deeper than target_depth without a parent node
            // at target_depth to attach it to. Valid mix output never produces
            // this shape; surface a typed error so format drift is detectable.
            return Err(ParseError {
                tool: ToolKind::Mix,
                line: line.number,
                detail: format!(
                    "depth gap: expected depth {target_depth}, got {depth}: {:?}",
                    line.text
                ),
            });
        }
    }

    Ok((children, i))
}

/// Parse one non-root dep line in mix plain format.
/// Returns `(name, version_spec, source_tag, is_override)`.
fn parse_mix_dep_line(
    line: &str,
    line_num: usize,
) -> Result<(String, VersionSpec, SourceTag, bool), ParseError> {
    // Find the branch prefix position and strip everything before it plus the prefix.
    let after_prefix = find_and_strip_mix_branch_prefix(line).ok_or_else(|| ParseError {
        tool: ToolKind::Mix,
        line: line_num,
        detail: format!("expected branch prefix in: {line:?}"),
    })?;

    // Detect and strip the optional ` *override*` suffix.
    // Mix appends this after the closing paren on deps with `override: true`.
    let (body, is_override) = if let Some(rest) = after_prefix.strip_suffix(" *override*") {
        (rest, true)
    } else {
        (after_prefix, false)
    };

    // Find the source tag in parentheses at end of body.
    if let (Some(paren_start), Some(paren_end)) = (body.rfind('('), body.rfind(')'))
        && paren_start < paren_end
    {
        let tag_str = &body[paren_start + 1..paren_end];
        let before_paren = body[..paren_start].trim_end();
        let source = parse_mix_source_tag(tag_str);
        let (name, version) = split_mix_name_version(before_paren);
        return Ok((name, version, source, is_override));
    }

    Err(ParseError {
        tool: ToolKind::Mix,
        line: line_num,
        detail: format!("no source tag in parentheses found in: {line:?}"),
    })
}

/// Find and strip the mix branch prefix (`|-- `, `` `-- ``, `├── `, `└── `),
/// returning the content that follows. Ignores any leading indentation.
fn find_and_strip_mix_branch_prefix(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut i = 0;

    // Skip past any continuation units to find the branch prefix.
    loop {
        if i >= bytes.len() {
            return None;
        }
        // Branch prefix found?
        if is_mix_branch_prefix_at(bytes, i) {
            break;
        }
        // Consume one byte and keep looking (handles any indentation mix).
        i += 1;
    }

    // i now points at start of branch prefix. Determine prefix width.
    let end = i + 4;
    let prefix_len =
        if end <= bytes.len() && (&bytes[i..end] == b"|-- " || &bytes[i..end] == b"`-- ") {
            4
        } else {
            // UTF-8 branch prefix: ├── or └── = 3+3+3+1 = 10 bytes.
            10
        };

    if i + prefix_len <= bytes.len() {
        Some(&line[i + prefix_len..])
    } else {
        None
    }
}

fn split_mix_name_version(s: &str) -> (String, VersionSpec) {
    if let Some(space_pos) = s.find(' ') {
        let name = s[..space_pos].to_string();
        let ver = s[space_pos + 1..].trim().to_string();
        (name, VersionSpec::Requirement(ver))
    } else {
        // Path deps with no requirement spec land here: `|-- foo (path/to/dep)`.
        (s.to_string(), VersionSpec::None)
    }
}

fn parse_mix_source_tag(tag: &str) -> SourceTag {
    if tag == "Hex package" {
        return SourceTag::Hex;
    }

    // Mix.SCM.Git.format/1 emits `<uri>` or `<uri> - <rev>` (see
    // Elixir `lib/mix/lib/mix/scm/git.ex:15-21`). The URI
    // is already redacted by redact_uri/1 for `user:password@host` shapes.
    if let Some((url, rev)) = tag.rsplit_once(" - ")
        && has_scm_uri_scheme(url)
    {
        return SourceTag::Git {
            url: Some(url.to_string()),
            ref_: Some(rev.to_string()),
        };
    }
    if has_scm_uri_scheme(tag) {
        return SourceTag::Git {
            url: Some(tag.to_string()),
            ref_: None,
        };
    }

    // A URI-shaped tag with a scheme outside the recognized SCM set stays
    // Unknown: `Mix.SCM.Git.format/1` prints its `:git` URL and
    // `Mix.SCM.Path.format/1` prints its `:path` verbatim (Elixir
    // `lib/mix/lib/mix/scm/{git,path}.ex`), so the two producers can emit
    // the identical label and the tree output alone does not establish
    // provenance.
    if has_unrecognized_uri_scheme(tag) {
        return SourceTag::Unknown(tag.to_string());
    }

    // Mix.SCM.Path.format/1 returns opts[:path] verbatim (see
    // Elixir `lib/mix/lib/mix/scm/path.ex:15-17`), so any
    // relative-ish string with `/` or `.` and no URI scheme is a path dep.
    if tag.contains('/') || tag.contains('.') {
        return SourceTag::Path(tag.into());
    }

    SourceTag::Unknown(tag.to_string())
}

/// True when `s` looks like `scheme://...` with a syntactically valid
/// scheme that [`has_scm_uri_scheme`] does not recognize.
fn has_unrecognized_uri_scheme(s: &str) -> bool {
    let Some(idx) = s.find("://") else {
        return false;
    };
    let scheme = &s[..idx];
    let valid = !scheme.is_empty()
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid && !has_scm_uri_scheme(s)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A URI-shaped tag whose scheme is outside the recognized SCM set
    /// stays Unknown: `Mix.SCM.Git.format/1` prints its `:git` URL and
    /// `Mix.SCM.Path.format/1` prints its `:path` verbatim, so the two
    /// producers can emit the identical label and the tree alone cannot
    /// establish provenance.
    #[test]
    fn unrecognized_uri_scheme_tag_stays_unknown() {
        for tag in ["mirror://host/repo", "mirror://host/repo - 1234567"] {
            assert_eq!(
                parse_mix_source_tag(tag),
                SourceTag::Unknown(tag.to_string()),
                "URI-shaped tag must not assert Git or Path provenance"
            );
        }
        // The original local-file capture label, constructed from its
        // scheme and path so this source carries no file-scheme URI
        // literal: restoring recognition of that scheme must flip this.
        let label = format!("{}://{}/{}", "file", "srv", "repos/lib1");
        assert_eq!(
            parse_mix_source_tag(&label),
            SourceTag::Unknown(label.clone())
        );
        // Recognized SCM schemes still classify as Git.
        assert!(matches!(
            parse_mix_source_tag("https://host/repo"),
            SourceTag::Git { .. }
        ));
        // A plain relative path is still a path dep.
        assert_eq!(
            parse_mix_source_tag("../deps/lib1"),
            SourceTag::Path("../deps/lib1".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn latin1_locale_output_reaches_the_parser_as_utf8() {
        if !super::super::tests::tool_available("mix") {
            eprintln!("mix not on PATH -- skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("caf");
        let dep = dir.path().join("d\u{e9}p/lib1");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&dep).unwrap();
        std::fs::write(
            app.join("mix.exs"),
            "defmodule Caf.MixProject do\n  use Mix.Project\n  def project, do: [app: :caf, version: \"0.1.0\", deps: [{:lib1, path: \"../d\u{e9}p/lib1\"}]]\nend\n",
        )
        .unwrap();
        std::fs::write(
            dep.join("mix.exs"),
            "defmodule Lib1.MixProject do\n  use Mix.Project\n  def project, do: [app: :lib1, version: \"0.1.0\"]\nend\n",
        )
        .unwrap();

        // Under the C locale the VM writes Latin-1 unless the wrapper asks
        // for Unicode standard output.
        let mut command = mix_command();
        command.env("LC_ALL", "C").env("LANG", "C");
        let stdout = run_tool(ToolKind::Mix, command, &app).expect("mix deps.tree");
        let tree = parse_mix_deps_tree(&stdout).expect("should parse");
        assert_eq!(
            tree.roots[0].children[0].source,
            SourceTag::Path("../d\u{e9}p/lib1".into())
        );
    }
}
