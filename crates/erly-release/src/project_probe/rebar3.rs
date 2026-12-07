//! rebar3 `tree` subprocess wrapper and parser.

use std::borrow::Cow;
use std::path::Path;
use std::process::Command;

use super::error::{ParseError, ProbeError};
use super::scm_url::has_scm_uri_scheme;
use super::types::{DepNode, DepTree, SourceTag, ToolKind, VersionSpec};
use super::{Line, clean_lines, numbered_lines, run_tool};

const REBAR3_EMPTY_INPUT_DETAIL: &str = "empty input (possibly not a rebar3 project)";

// Depth cap: correctness bound, not a security limit (trust model: user's own
// toolchain).  Real-world dep trees top out well below this; at 128 levels the
// recursion is almost certainly a fabricated or corrupt input.
const PARSER_DEPTH_CAP: usize = 128;

// ---------------------------------------------------------------------------
// Subprocess wrapper
// ---------------------------------------------------------------------------

/// Run `rebar3 tree` in `root` and parse the output.
///
/// ANSI colour codes are stripped from stdout before parsing. Progress lines
/// (`===> ...`) are filtered out. If stdout (after stripping) is empty,
/// returns `ProbeError::NotARebar3Project` because rebar3 exits 0 even when
/// the directory is not a rebar3 project; the absence of the project-app root
/// line is the distinguishing signal.
///
/// This runs the non-verbose form: git and hg deps carry a `git repo` /
/// `hg repo` marker (classified as [`SourceTag::Git`] / [`SourceTag::Hg`]) but
/// no URL. Use [`rebar3_tree_verbose`] when you need the SCM URL instead.
pub fn rebar3_tree(root: &Path) -> Result<DepTree, ProbeError> {
    run_rebar3_tree(root, false)
}

/// Run `rebar3 tree --verbose` in `root` and parse the output.
///
/// Identical to [`rebar3_tree`] except it passes `--verbose`, which makes
/// rebar3 print the bare source URL for git and hg deps in place of the
/// `git repo` / `hg repo` marker (see `rebar_prv_deps_tree:type/2`). The URL
/// populates [`SourceTag::Git`]`.url`.
///
/// Trade-off: verbose output carries the URL but drops the VCS-kind marker, so
/// an hg dep is indistinguishable from a git dep and is reported as
/// [`SourceTag::Git`] (never [`SourceTag::Hg`]); the ref is not emitted either,
/// so `ref_` stays `None`. Callers needing the git-vs-hg distinction use the
/// non-verbose [`rebar3_tree`]; callers needing SCM URLs use this.
pub fn rebar3_tree_verbose(root: &Path) -> Result<DepTree, ProbeError> {
    run_rebar3_tree(root, true)
}

fn run_rebar3_tree(root: &Path, verbose: bool) -> Result<DepTree, ProbeError> {
    let raw = run_tool(ToolKind::Rebar3, rebar3_command(verbose), root)?;

    // Delegate all strip+decode+filter work to parse_rebar3_tree (single source
    // of truth). The "not a rebar3 project" signal is exit-zero-with-empty-
    // stdout; parse_rebar3_tree surfaces this as ParseError{detail: "empty
    // input ..."}. We intercept that specific case and convert it to
    // NotARebar3Project, which carries the root path for diagnosis. All other
    // parse errors propagate as ProbeError::Parse.
    parse_rebar3_tree(&raw).map_err(|e| {
        if is_empty_rebar3_input(&e) {
            ProbeError::NotARebar3Project {
                root: root.to_path_buf(),
            }
        } else {
            ProbeError::from(e)
        }
    })
}

fn rebar3_command(verbose: bool) -> Command {
    let mut command = Command::new("rebar3");
    command.arg("tree");
    if verbose {
        command.arg("--verbose");
    }
    command
}

// ---------------------------------------------------------------------------
// Pure parser
// ---------------------------------------------------------------------------

/// Parse the text output of `rebar3 tree`.
///
/// ANSI colour codes are stripped, `===>` progress lines are filtered, and
/// `\x{NNNN}` Latin-1 escape sequences are decoded to UTF-8 codepoints
/// before grammar matching. Real UTF-8 box-drawing characters in the input
/// pass through unchanged.
pub fn parse_rebar3_tree(text: &str) -> Result<DepTree, ParseError> {
    let cleaned = clean_lines(text);
    let lines = numbered_lines(cleaned.iter().map(String::as_str), |l| {
        !l.trim_start().starts_with("===>") && !l.trim().is_empty()
    });

    if lines.is_empty() {
        return Err(ParseError {
            tool: ToolKind::Rebar3,
            line: 0,
            detail: REBAR3_EMPTY_INPUT_DETAIL.into(),
        });
    }

    // rebar3 prints one unindented row per project app, each followed by its
    // indented children, then the project's own dependencies one level in
    // (`rebar_prv_deps_tree:print_deps_tree/3`). A project with no app of its
    // own prints only those dependency rows, which become the roots.
    let has_project_app = lines.iter().any(|line| rebar3_line_depth(line.text) == 0);
    let root_depth = if has_project_app { 0 } else { 1 };
    let mut roots = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let depth = rebar3_line_depth(lines[i].text);
        if depth != root_depth {
            return Err(ParseError {
                tool: ToolKind::Rebar3,
                line: lines[i].number,
                detail: format!(
                    "expected a top-level row at depth {root_depth}, got depth {depth}: {:?}",
                    lines[i].text
                ),
            });
        }
        let (root, next) = build_rebar3_subtree(&lines, i, root_depth)?;
        roots.push(root);
        i = next;
    }
    Ok(DepTree { roots })
}

/// Build a subtree rooted at `lines[start]` with `root_depth`.
fn build_rebar3_subtree(
    lines: &[Line<'_>],
    start: usize,
    root_depth: usize,
) -> Result<(DepNode, usize), ParseError> {
    if root_depth >= PARSER_DEPTH_CAP {
        return Err(ParseError {
            tool: ToolKind::Rebar3,
            line: lines[start].number,
            detail: format!(
                "nesting depth limit exceeded ({PARSER_DEPTH_CAP}): input is likely \
                 corrupt or artificially constructed"
            ),
        });
    }
    let root_line = lines[start];
    let (name, version, source) = parse_rebar3_node_line(root_line.text, root_line.number)?;

    let mut children = Vec::new();
    let mut i = start + 1;

    while i < lines.len() {
        let line = lines[i];
        let depth = rebar3_line_depth(line.text);

        if depth <= root_depth {
            break;
        }
        if depth == root_depth + 1 {
            let (child, next) = build_rebar3_subtree(lines, i, depth)?;
            children.push(child);
            i = next;
        } else {
            // Depth gap: valid rebar3 output never produces this shape.
            return Err(ParseError {
                tool: ToolKind::Rebar3,
                line: line.number,
                detail: format!(
                    "depth gap: expected depth {}, got {depth}: {:?}",
                    root_depth + 1,
                    line.text
                ),
            });
        }
    }

    Ok((
        DepNode {
            name,
            version,
            source,
            is_override: false,
            children,
        },
        i,
    ))
}

/// Strip the leading indent from a rebar3 tree line, returning the branch
/// prefix and body.
///
/// The indent is a sequence of 3-char units: `   ` (3 spaces) or `│  `
/// (U+2502 + 2 spaces). The branch prefix (`├─ ` or `└─ `) follows the last
/// indent unit, or the root line has no indent or prefix at all.
fn strip_rebar3_indent(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;

    loop {
        if i >= bytes.len() {
            break;
        }
        let slice = &bytes[i..];

        // Three ASCII spaces.
        if slice.len() >= 3 && &slice[..3] == b"   " {
            i += 3;
            continue;
        }
        // `│  ` = U+2502 (3 bytes: E2 94 82) + 2 spaces = 5 bytes.
        if slice.len() >= 5 && &slice[..3] == b"\xe2\x94\x82" && &slice[3..5] == b"  " {
            i += 5;
            continue;
        }
        break;
    }

    // Safety: i is always on a char boundary because we advance by full
    // multi-byte sequences (3 spaces or E2 94 82 + 2 spaces).
    &line[i..]
}

/// Compute the depth of a rebar3 tree line.
///
/// rebar3 uses 3-char indent units (after latin1 decoding):
///   - Root: no indent (depth 0).
///   - Direct deps: `   ` (3 spaces) before branch prefix (depth 1).
///   - Each further level adds one 3-char unit before the branch prefix.
///
/// 3-char units come in two forms:
///   - `   ` (3 ASCII spaces) -- sibling slot, or no sibling
///   - `│  ` (U+2502, 5 bytes UTF-8 + 2 spaces = 3 chars) -- continuation
///
/// Branch prefixes (after decoding): `├─ ` or `└─ ` (no prefix on root).
fn rebar3_line_depth(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut depth = 0;

    loop {
        if i >= bytes.len() {
            break;
        }
        let slice = &bytes[i..];

        // Three ASCII spaces.
        if slice.len() >= 3 && &slice[..3] == b"   " {
            i += 3;
            depth += 1;
            continue;
        }
        // `│  ` = U+2502 (3 bytes: E2 94 82) + 2 spaces = 5 bytes, 3 chars.
        if slice.len() >= 5 && &slice[..3] == b"\xe2\x94\x82" && &slice[3..5] == b"  " {
            i += 5;
            depth += 1;
            continue;
        }
        break;
    }

    depth
}

/// Parse a single rebar3 tree line, returning (name, version, source).
///
/// Line formats (after \x{NNNN} decode):
///   `└─ name─version (tag)` (root/last child)
///   `   ├─ name─version (tag)` (with indent stripped by caller)
fn parse_rebar3_node_line(
    line: &str,
    line_num: usize,
) -> Result<(String, VersionSpec, SourceTag), ParseError> {
    // Strip the indent: alternating `   ` (3 spaces) and `│  ` (U+2502 + 2
    // spaces) continuation units, followed by the branch prefix.
    let content = strip_rebar3_indent(line);

    // Strip branch prefix: `└─ `, `├─ `, or root line (no prefix).
    let body = if let Some(rest) = content.strip_prefix("└─ ") {
        rest
    } else if let Some(rest) = content.strip_prefix("├─ ") {
        rest
    } else if content.starts_with("└") || content.starts_with("├") {
        return Err(ParseError {
            tool: ToolKind::Rebar3,
            line: line_num,
            detail: format!("expected rebar3 branch prefix in: {line:?}"),
        });
    } else {
        // Root line has no prefix.
        content
    };

    // Find the source tag in parens at end.
    if let (Some(paren_start), Some(paren_end)) = (body.rfind('('), body.rfind(')'))
        && paren_start < paren_end
    {
        let tag_str = &body[paren_start + 1..paren_end];
        let before_paren = body[..paren_start].trim_end();
        let source = parse_rebar3_source_tag(tag_str);

        // Name and version separated by U+2500 (─).
        let sep = '─'; // U+2500
        if let Some(sep_pos) = before_paren.find(sep) {
            let name = before_paren[..sep_pos].to_string();
            let version = before_paren[sep_pos + sep.len_utf8()..].to_string();
            return Ok((name, VersionSpec::Pinned(version), source));
        } else {
            // No `─` separator: rebar3 always emits one on valid output.
            // Malformed input gets a typed error rather than a fabricated node.
            return Err(ParseError {
                tool: ToolKind::Rebar3,
                line: line_num,
                detail: format!("missing `─` separator between name and version in: {line:?}"),
            });
        }
    }

    Err(ParseError {
        tool: ToolKind::Rebar3,
        line: line_num,
        detail: format!("could not parse rebar3 tree line: {line:?}"),
    })
}

fn parse_rebar3_source_tag(tag: &str) -> SourceTag {
    match tag {
        "project app" => SourceTag::ProjectApp,
        "checkout app" => SourceTag::CheckoutApp,
        "hex package" => SourceTag::Hex,
        // Non-verbose markers: the VCS kind is known but the URL is not emitted.
        "git repo" => SourceTag::Git {
            url: None,
            ref_: None,
        },
        // `rebar_git_subdir_resource` sources are `{git_subdir, Url, Ref, Dir}`
        // and `type/2` prints their kind: `git_subdir repo`.
        "git_subdir repo" => SourceTag::Git {
            url: None,
            ref_: None,
        },
        "hg repo" => SourceTag::Hg {
            url: None,
            ref_: None,
        },
        // `rebar3 tree --verbose` replaces the `git repo` / `hg repo` marker
        // with the bare source URL: `rebar_prv_deps_tree:type/2` emits
        // `io_lib:format("~ts", [element(2, Source)])` for both git and hg
        // sources, printing only `element(2, Source)` (the URL). The VCS-kind
        // atom (`element(1, Source)`) and the ref tuple (`element(3, Source)`,
        // e.g. `{branch, _}` / `{tag, _}` / `{ref, _}`) are dropped, so verbose
        // output carries the URL but neither the git-vs-hg distinction nor the
        // ref. A URL-shaped tag therefore populates `Git { url, ref_: None }`:
        // git is rebar3's dominant SCM, and this matches the `SourceTag::Git`
        // doc, which folds "rebar3 verbose mode for git/hg" into this variant.
        // An hg dep under `--verbose` is indistinguishable from git and lands
        // here too; the `hg repo` (non-verbose) marker remains the only signal
        // that classifies as `SourceTag::Hg`.
        other if has_scm_uri_scheme(other) => SourceTag::Git {
            url: Some(other.to_string()),
            ref_: None,
        },
        other => SourceTag::Unknown(other.to_string()),
    }
}

fn is_empty_rebar3_input(e: &ParseError) -> bool {
    e.tool == ToolKind::Rebar3 && e.line == 0 && e.detail == REBAR3_EMPTY_INPUT_DETAIL
}

// ---------------------------------------------------------------------------
// ANSI escape code stripper
// ---------------------------------------------------------------------------

/// Strip ANSI escape sequences from `s` using a simple state machine.
///
/// Recognises `ESC [ ... <letter>` sequences (SGR and cursor-control).
/// Anything outside an escape sequence is passed through unchanged.
///
/// Returns [`Cow::Borrowed`] when `s` contains no `ESC` at all, which is
/// every non-interactive `rebar3 tree` / `mix deps.tree` run and every
/// committed fixture. Only text that actually carries colour codes pays
/// for a copy.
pub fn strip_ansi(s: &str) -> Cow<'_, str> {
    if !s.contains('\x1b') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            // Start of an escape sequence. Expect '[' next.
            if chars.peek() == Some(&'[') {
                chars.next(); // consume '['
                // Consume until we hit a letter (the final byte of a CSI sequence).
                while let Some(&c) = chars.peek() {
                    chars.next();
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            // ESC not followed by '[': skip the ESC itself.
        } else {
            out.push(ch);
        }
    }

    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_strip_basic() {
        let input = "\x1b[0;32m===> Verifying dependencies...\x1b[0m";
        assert_eq!(strip_ansi(input), "===> Verifying dependencies...");
    }

    #[test]
    fn ansi_strip_no_escape() {
        let input = "hello world";
        assert_eq!(strip_ansi(input), "hello world");
        // Escape-free text -- every non-interactive tool run and every
        // committed fixture -- is handed straight back, not copied.
        assert!(matches!(strip_ansi(input), Cow::Borrowed(_)));
    }

    #[cfg(unix)]
    #[test]
    fn latin1_locale_output_reaches_the_parser_as_utf8() {
        if !super::super::tests::tool_available("rebar3") {
            eprintln!("rebar3 not on PATH -- skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("rebar.config"), "{deps, []}.\n").unwrap();
        std::fs::write(
            dir.path().join("src/r.app.src"),
            "{application, r, [{vsn, \"1.0-caf\u{e9}\"}, {applications, [kernel, stdlib]}]}.\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("src/r.erl"), "-module(r).\n").unwrap();

        // Under the C locale the VM writes Latin-1 unless the wrapper asks
        // for Unicode standard output.
        let mut command = rebar3_command(false);
        command.env("LC_ALL", "C").env("LANG", "C");
        let stdout = run_tool(ToolKind::Rebar3, command, dir.path()).expect("rebar3 tree");
        let tree = parse_rebar3_tree(&stdout).expect("should parse");
        assert_eq!(
            tree.roots[0].version,
            VersionSpec::Pinned("1.0-caf\u{e9}".into())
        );
    }

    #[test]
    fn ansi_strip_preserves_payload() {
        let input = "\x1b[32mgreen text\x1b[0m and normal";
        assert_eq!(strip_ansi(input), "green text and normal");
    }
}
