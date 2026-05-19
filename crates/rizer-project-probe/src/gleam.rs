//! Gleam `deps tree` and `deps list` subprocess wrappers and parsers.

use std::path::Path;
use std::process::Command;

use crate::error::{ParseError, ProbeError};
use crate::types::{DepNode, DepTree, ResolvedDep, SourceTag, ToolKind, VersionSpec};

// Depth cap: correctness bound, not a security limit (trust model: user's own
// toolchain).  Real-world dep trees top out well below this; at 128 levels the
// recursion is almost certainly a fabricated or corrupt input.
const PARSER_DEPTH_CAP: usize = 128;

// ---------------------------------------------------------------------------
// Subprocess wrappers
// ---------------------------------------------------------------------------

/// Run `gleam deps tree` in `root` and parse the output.
///
/// gleam emits real UTF-8; no ANSI stripping or Latin-1 decoding needed.
/// Progress output (`Resolving versions`) goes to stderr. If the command
/// exits non-zero, returns `ProbeError::NonZeroExit`.
pub fn gleam_deps_tree(root: &Path) -> Result<DepTree, ProbeError> {
    let output = Command::new("gleam")
        .args(["deps", "tree"])
        .current_dir(root)
        .output()
        .map_err(|e| ProbeError::Spawn {
            tool: ToolKind::Gleam,
            source: e,
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(ProbeError::NonZeroExit {
            tool: ToolKind::Gleam,
            code: output.status.code(),
            stderr,
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    parse_gleam_deps_tree(&stdout).map_err(ProbeError::from)
}

/// Run `gleam deps list` in `root` and parse the output.
///
/// Returns a flat list of all resolved packages. Progress output goes to
/// stderr. If the command exits non-zero, returns `ProbeError::NonZeroExit`.
pub fn gleam_deps_list(root: &Path) -> Result<Vec<ResolvedDep>, ProbeError> {
    let output = Command::new("gleam")
        .args(["deps", "list"])
        .current_dir(root)
        .output()
        .map_err(|e| ProbeError::Spawn {
            tool: ToolKind::Gleam,
            source: e,
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(ProbeError::NonZeroExit {
            tool: ToolKind::Gleam,
            code: output.status.code(),
            stderr,
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    parse_gleam_deps_list(&stdout).map_err(ProbeError::from)
}

// ---------------------------------------------------------------------------
// Pure parsers
// ---------------------------------------------------------------------------

/// Parse the text output of `gleam deps tree`.
///
/// gleam emits real UTF-8 box-drawing characters; no escaping needed.
/// Line format: `{indent}{prefix}── {name} v{version}` for non-root;
/// `{name} v{version}` for the root.
///
/// The Gleam tree format does not emit source information for dependencies;
/// only `name vversion` is present. All deps are therefore tagged as
/// `SourceTag::Hex` because Hex is the only package source Gleam supports.
pub fn parse_gleam_deps_tree(text: &str) -> Result<DepTree, ParseError> {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();

    if lines.is_empty() {
        return Err(ParseError {
            tool: ToolKind::Gleam,
            line: 0,
            detail: "empty input".into(),
        });
    }

    // First line: root node. Format: `name v1.0.0` (no prefix, no indent).
    let (root_name, root_version) = parse_gleam_root_line(lines[0], 1)?;

    let root_node = DepNode {
        name: root_name,
        version: VersionSpec::Pinned(root_version),
        source: SourceTag::ProjectApp,
        is_override: false,
        children: build_gleam_children(&lines, 1, 0)?,
    };

    Ok(DepTree { root: root_node })
}

/// Parse the text output of `gleam deps list`.
///
/// Table format:
/// ```text
/// Package        Version
/// -------        -------
/// gleam_stdlib   0.71.0
/// gleeunit       1.9.0
/// ```
///
/// The header line (starts with "Package") and the underline line (starts
/// with "-") are skipped. Each data line is split on the first run of 2+
/// spaces.
pub fn parse_gleam_deps_list(text: &str) -> Result<Vec<ResolvedDep>, ParseError> {
    let mut deps = Vec::new();

    for (idx, line) in text.lines().enumerate() {
        let line_num = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        // Skip header and underline.
        if line.trim_start().starts_with("Package") || line.trim_start().starts_with("-------") {
            continue;
        }

        // Split on first run of 2+ spaces.
        let parts: Vec<&str> = split_on_double_space(line);
        if parts.len() < 2 {
            return Err(ParseError {
                tool: ToolKind::Gleam,
                line: line_num,
                detail: format!("expected two columns separated by 2+ spaces in: {line:?}"),
            });
        }

        deps.push(ResolvedDep {
            name: parts[0].trim().to_string(),
            version: parts[1].trim().to_string(),
        });
    }

    Ok(deps)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Parse the root line of `gleam deps tree` output: `name vX.Y.Z`.
fn parse_gleam_root_line(line: &str, line_num: usize) -> Result<(String, String), ParseError> {
    let line = line.trim();
    // Format: `{name} v{version}` -- always emitted by gleam.
    if let Some(space_pos) = line.find(" v") {
        let name = line[..space_pos].to_string();
        let version = line[space_pos + 2..].to_string(); // skip " v"
        return Ok((name, version));
    }
    Err(ParseError {
        tool: ToolKind::Gleam,
        line: line_num,
        detail: format!("expected `name vX.Y.Z` on root line, got: {line:?}"),
    })
}

/// Recursively build children at `target_depth` starting from `start`.
/// Gleam uses 4-char indent units (`│   ` or `    `) and `├── ` / `└── `
/// prefixes (two ─).
fn build_gleam_children(
    lines: &[&str],
    start: usize,
    parent_depth: usize,
) -> Result<Vec<DepNode>, ParseError> {
    if parent_depth >= PARSER_DEPTH_CAP {
        return Err(ParseError {
            tool: ToolKind::Gleam,
            line: start + 1,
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
        let depth = gleam_line_depth(line);

        if depth < target_depth {
            break;
        }
        if depth == target_depth {
            let (name, version, source) = parse_gleam_dep_line(line, i + 1)?;
            let sub_children = build_gleam_children(lines, i + 1, target_depth)?;
            let consumed = count_gleam_subtree(lines, i + 1, target_depth);
            children.push(DepNode {
                name,
                version,
                source,
                is_override: false,
                children: sub_children,
            });
            i += 1 + consumed;
        } else {
            // Depth gap: valid gleam output never produces this shape.
            return Err(ParseError {
                tool: ToolKind::Gleam,
                line: i + 1,
                detail: format!(
                    "depth gap: expected depth {target_depth}, got {depth} at line {}: {line:?}",
                    i + 1
                ),
            });
        }
    }

    Ok(children)
}

fn count_gleam_subtree(lines: &[&str], start: usize, parent_depth: usize) -> usize {
    let mut count = 0;
    let mut i = start;
    while i < lines.len() {
        let depth = gleam_line_depth(lines[i]);
        if depth <= parent_depth {
            break;
        }
        count += 1;
        i += 1;
    }
    count
}

/// Compute depth of a gleam tree line.
///
/// gleam uses 4-char continuation units: `│   ` (U+2502 + 3 spaces) or
/// `    ` (4 spaces). The branch prefix (`├── ` or `└── `) follows.
/// Depth 1 = direct dep of root.
fn gleam_line_depth(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut depth = 0;

    loop {
        if i >= bytes.len() {
            break;
        }
        let slice = &bytes[i..];
        // `│   ` = U+2502 (3 bytes: E2 94 82) + 3 spaces = 6 bytes
        if slice.len() >= 6 && slice.starts_with(&[0xE2, 0x94, 0x82, b' ', b' ', b' ']) {
            i += 6;
            depth += 1;
            continue;
        }
        // `    ` (4 spaces)
        if slice.len() >= 4 && slice.starts_with(b"    ") {
            i += 4;
            depth += 1;
            continue;
        }
        break;
    }

    depth + 1 // +1 because depth 0 is root (no indent)
}

/// Parse a non-root gleam dep tree line.
///
/// Format: `{indent}{├── or └── }{name} v{version}`
fn parse_gleam_dep_line(
    line: &str,
    line_num: usize,
) -> Result<(String, VersionSpec, SourceTag), ParseError> {
    // Strip the indent prefix (continuation chars).
    let content = strip_gleam_indent(line);

    // Strip branch prefix.
    let after_prefix = if let Some(rest) = content.strip_prefix("├── ") {
        rest
    } else if let Some(rest) = content.strip_prefix("└── ") {
        rest
    } else {
        return Err(ParseError {
            tool: ToolKind::Gleam,
            line: line_num,
            detail: format!("expected gleam branch prefix in: {line:?}"),
        });
    };

    // Format: `name vX.Y.Z` -- gleam always emits a version.
    if let Some(pos) = after_prefix.find(" v") {
        let name = after_prefix[..pos].to_string();
        let version = after_prefix[pos + 2..].to_string();
        if version.is_empty() {
            return Err(ParseError {
                tool: ToolKind::Gleam,
                line: line_num,
                detail: format!("empty version after `v` in: {line:?}"),
            });
        }
        // Gleam's tree format carries no source information; Hex is the only
        // package source Gleam supports, so all deps are tagged as Hex.
        return Ok((name, VersionSpec::Pinned(version), SourceTag::Hex));
    }

    Err(ParseError {
        tool: ToolKind::Gleam,
        line: line_num,
        detail: format!("expected `name vX.Y.Z` in: {line:?}"),
    })
}

/// Strip gleam continuation indent from the start of a line.
fn strip_gleam_indent(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;

    loop {
        if i >= bytes.len() {
            break;
        }
        let slice = &bytes[i..];
        // U+2502 (3 bytes) + 3 spaces = 6 bytes
        if slice.len() >= 6 && slice.starts_with(&[0xE2, 0x94, 0x82, b' ', b' ', b' ']) {
            i += 6;
            continue;
        }
        // 4 spaces
        if slice.len() >= 4 && slice.starts_with(b"    ") {
            i += 4;
            continue;
        }
        break;
    }

    &line[i..]
}

/// Split a string on the first run of 2 or more consecutive spaces.
fn split_on_double_space(s: &str) -> Vec<&str> {
    // Find first position of 2+ consecutive spaces.
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b' ' && bytes[i + 1] == b' ' {
            // Found double space. Return left and trimmed right.
            let left = s[..i].trim_end();
            // Skip all spaces.
            let mut j = i;
            while j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            let right = s[j..].trim_end();
            return vec![left, right];
        }
        i += 1;
    }
    // No double space found: return single element.
    vec![s]
}
