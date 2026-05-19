//! rebar3 `tree` subprocess wrapper and parser.

use std::path::Path;
use std::process::Command;

use crate::error::{ParseError, ProbeError};
use crate::latin1_escape::decode_latin1_escapes;
use crate::types::{DepNode, DepTree, SourceTag, ToolKind, VersionSpec};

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
pub fn rebar3_tree(root: &Path) -> Result<DepTree, ProbeError> {
    let output = Command::new("rebar3")
        .arg("tree")
        .current_dir(root)
        .output()
        .map_err(|e| ProbeError::Spawn {
            tool: ToolKind::Rebar3,
            source: e,
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(ProbeError::NonZeroExit {
            tool: ToolKind::Rebar3,
            code: output.status.code(),
            stderr,
        });
    }

    let raw = String::from_utf8_lossy(&output.stdout).into_owned();

    // Probe for "is this a rebar3 project at all" before delegating to the
    // parser: the parser cannot distinguish empty-from-non-project from
    // empty-from-malformed, and rebar3's "not a project" signal is
    // exit-zero-with-empty-stdout (after stripping ANSI / progress lines).
    // The parser performs the same cleanup itself; we pass `raw` so a
    // consumer reading the parser's error gets the original line numbers.
    let stripped = strip_ansi(&raw);
    let decoded = decode_latin1_escapes(&stripped);
    let tree_lines: Vec<&str> = decoded
        .lines()
        .filter(|l| !l.trim_start().starts_with("===>"))
        .filter(|l| !l.trim().is_empty())
        .collect();
    if tree_lines.is_empty() {
        return Err(ProbeError::NotARebar3Project {
            root: root.to_path_buf(),
        });
    }

    parse_rebar3_tree(&raw).map_err(ProbeError::from)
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
    let stripped = strip_ansi(text);
    let decoded = decode_latin1_escapes(&stripped);

    let lines: Vec<&str> = decoded
        .lines()
        .filter(|l| !l.trim_start().starts_with("===>"))
        .filter(|l| !l.trim().is_empty())
        .collect();

    if lines.is_empty() {
        return Err(ParseError {
            tool: ToolKind::Rebar3,
            line: 0,
            detail: "empty input (possibly not a rebar3 project)".into(),
        });
    }

    // rebar3 tree: root line has no indent, then children are indented.
    // The root is always the project app.
    let root_node = build_rebar3_tree(&lines, 0)?;
    Ok(DepTree { root: root_node })
}

/// Build a DepNode subtree from `lines` starting at `start`.
/// The first line is the root of this subtree; its children follow.
fn build_rebar3_tree(lines: &[&str], start: usize) -> Result<DepNode, ParseError> {
    if lines.is_empty() {
        return Err(ParseError {
            tool: ToolKind::Rebar3,
            line: start + 1,
            detail: "no lines to parse".into(),
        });
    }

    let root_line = lines[start];
    let root_depth = rebar3_line_depth(root_line);
    let (name, version, source) = parse_rebar3_node_line(root_line, start + 1)?;

    let mut children = Vec::new();
    let mut i = start + 1;

    while i < lines.len() {
        let line = lines[i];
        let depth = rebar3_line_depth(line);

        if depth <= root_depth {
            // Back to same or shallower level: stop.
            break;
        }
        if depth == root_depth + 1 {
            // Direct child of root.
            let child = build_rebar3_subtree(lines, i, depth)?;
            // Count how many lines this child's subtree consumed.
            let consumed = count_rebar3_subtree(lines, i + 1, depth);
            children.push(child);
            i += 1 + consumed;
        } else {
            // Depth gap: a line deeper than root_depth+1 with no parent at
            // root_depth+1 to attach it to. Valid rebar3 output never produces
            // this shape; surface a typed error so format drift is detectable.
            return Err(ParseError {
                tool: ToolKind::Rebar3,
                line: i + 1,
                detail: format!(
                    "depth gap: expected depth {}, got {depth} at line {}: {:?}",
                    root_depth + 1,
                    i + 1,
                    lines[i]
                ),
            });
        }
    }

    Ok(DepNode {
        name,
        version,
        source,
        is_override: false,
        children,
    })
}

/// Build a subtree rooted at `lines[start]` with `root_depth`.
fn build_rebar3_subtree(
    lines: &[&str],
    start: usize,
    root_depth: usize,
) -> Result<DepNode, ParseError> {
    if root_depth >= PARSER_DEPTH_CAP {
        return Err(ParseError {
            tool: ToolKind::Rebar3,
            line: start + 1,
            detail: format!(
                "nesting depth limit exceeded ({PARSER_DEPTH_CAP}): input is likely \
                 corrupt or artificially constructed"
            ),
        });
    }
    let root_line = lines[start];
    let (name, version, source) = parse_rebar3_node_line(root_line, start + 1)?;

    let mut children = Vec::new();
    let mut i = start + 1;

    while i < lines.len() {
        let line = lines[i];
        let depth = rebar3_line_depth(line);

        if depth <= root_depth {
            break;
        }
        if depth == root_depth + 1 {
            let child = build_rebar3_subtree(lines, i, depth)?;
            let consumed = count_rebar3_subtree(lines, i + 1, depth);
            children.push(child);
            i += 1 + consumed;
        } else {
            // Depth gap: valid rebar3 output never produces this shape.
            return Err(ParseError {
                tool: ToolKind::Rebar3,
                line: i + 1,
                detail: format!(
                    "depth gap: expected depth {}, got {depth} at line {}: {:?}",
                    root_depth + 1,
                    i + 1,
                    lines[i]
                ),
            });
        }
    }

    Ok(DepNode {
        name,
        version,
        source,
        is_override: false,
        children,
    })
}

/// Count lines that belong to the subtree rooted at `root_depth`.
fn count_rebar3_subtree(lines: &[&str], start: usize, root_depth: usize) -> usize {
    let mut count = 0;
    let mut i = start;
    while i < lines.len() {
        let depth = rebar3_line_depth(lines[i]);
        if depth <= root_depth {
            break;
        }
        count += 1;
        i += 1;
    }
    count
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
        // Fallback: strip until first space after the branch chars
        content.trim_start_matches(|c: char| !c.is_alphabetic() && c != '_')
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
        "git repo" => SourceTag::Git {
            url: None,
            ref_: None,
        },
        "hg repo" => SourceTag::Hg {
            url: None,
            ref_: None,
        },
        other => SourceTag::Unknown(other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// ANSI escape code stripper
// ---------------------------------------------------------------------------

/// Strip ANSI escape sequences from `s` using a simple state machine.
///
/// Recognises `ESC [ ... <letter>` sequences (SGR and cursor-control).
/// Anything outside an escape sequence is passed through unchanged.
pub fn strip_ansi(s: &str) -> String {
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

    out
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
    }

    #[test]
    fn ansi_strip_preserves_payload() {
        let input = "\x1b[32mgreen text\x1b[0m and normal";
        assert_eq!(strip_ansi(input), "green text and normal");
    }
}
