//! rebar3 `tree` subprocess wrapper and parser.

use std::path::Path;
use std::process::Command;

use crate::error::{ParseError, ProbeError};
use crate::latin1_escape::decode_latin1_escapes;
use crate::types::{DepNode, DepTree, SourceTag, ToolKind, VersionSpec};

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
            // Gap in depth: skip (shouldn't happen in valid output).
            i += 1;
        }
    }

    Ok(DepNode {
        name,
        version,
        source,
        children,
    })
}

/// Build a subtree rooted at `lines[start]` with `root_depth`.
fn build_rebar3_subtree(
    lines: &[&str],
    start: usize,
    root_depth: usize,
) -> Result<DepNode, ParseError> {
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
            i += 1;
        }
    }

    Ok(DepNode {
        name,
        version,
        source,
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

/// Compute the depth of a rebar3 tree line.
///
/// rebar3 uses:
///   - Root: no indent (depth 0)
///   - Direct deps: 3-space absolute indent before branch prefix (depth 1)
///   - Each further level adds 3 more spaces + branch prefix
///
/// Branch prefixes (after decoding): `├─ ` or `└─ ` (one ─, not two).
/// Continuation: `│  ` (U+2502 + 2 spaces, 3 bytes total when decoded).
///
/// We compute depth by counting 3-char indent units before the branch glyph.
fn rebar3_line_depth(line: &str) -> usize {
    // Count leading spaces in 3-char groups.
    let leading_spaces = line.chars().take_while(|c| *c == ' ').count();
    leading_spaces / 3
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
    let content = line.trim_start_matches(' ');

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
            // No `─` separator: rebar3 always emits one in current versions,
            // so this only happens on malformed input.
            return Ok((before_paren.to_string(), VersionSpec::None, source));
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
