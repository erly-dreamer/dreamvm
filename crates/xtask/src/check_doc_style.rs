//! `cargo xtask check-doc-style` -- enforce the double-hyphen rule on the
//! documentation ladder.
//!
//! ## Background
//!
//! `docs/stewardship/documentation.md` says, for the documentation ladder
//! (`docs/`, `README.md`, and user-facing guide prose):
//!
//! > Do not use `--` as a separator or em-dash substitute. Use a single `-`
//! > for list item separators, and reword sentences to avoid inline dashes
//! > (use commas, periods, colons, or parentheses instead). `--` appears only
//! > as part of CLI flag names.
//!
//! The rule is scoped to that tier deliberately. Inside `crates/`, ` -- ` is
//! the established convention and is explicitly allowed; the scope was
//! narrowed to the tier that actually observes the rule rather than the rule
//! being dropped or ~14,600 Rust comment sites being reworded.
//!
//! Before this check existed the ladder had accumulated about 1,680
//! violations. They were swept in one pass. This check is what keeps the
//! sweep from having to happen again.
//!
//! ## What this check does
//!
//! Scans every tracked markdown file on the ladder (anything under `docs/`,
//! plus the top-level `*.md` files) and reports each `--` that is prose
//! rather than one of the collision modes below.
//!
//! ## Collision modes, all exempt
//!
//! Every one of these was enumerated against the real corpus before the
//! sweep ran, because a check that flags a command example teaches people to
//! ignore it:
//!
//! 1. Fenced code blocks (```` ``` ```` and `~~~`). Code is code.
//! 2. Inline code spans, including spans that wrap across a line break.
//! 3. Indented code blocks (four or more spaces after a blank line).
//! 4. CLI flag names: `--watch`, `--release`, `--workspace`, and every other
//!    flag, whether or not it sits inside a code span.
//! 5. The `cmd -- args` argument separator, which reaches this check only
//!    inside a code block or span and is covered by those.
//! 6. Markdown table separator rows and horizontal rules (`|---|`, `-----`,
//!    and the `+`-jointed ASCII form).
//! 7. Table cells whose whole content is `--` used as a no-data marker.
//! 8. HTML comments, whose delimiters contain `--` by construction.
//! 9. Markdown link targets, including heading anchors that slugify a `/`
//!    into `--`.
//!
//! ## Baseline
//!
//! `crates/xtask/doc-style-baseline.txt` carries the files that are allowed
//! to still have violations, each with a reason. The ledger only shrinks: a
//! baselined file that has been cleaned fails the check until its line is
//! deleted, so a fixed file cannot quietly regress.
//!
//! ## Wired into `just gate`
//!
//! `cargo xtask check-doc-style` runs in `just gate` and in `just preflight`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const BASELINE: &str = "crates/xtask/doc-style-baseline.txt";

/// One prose `--` on the documentation ladder.
pub struct Violation {
    pub line: usize,
    pub text: String,
}

/// Entry point for `cargo xtask check-doc-style`.
pub fn cmd_check_doc_style() -> Result<(), String> {
    let root = workspace_root()?;
    let files = ladder_files(&root)?;
    let baseline = read_baseline(&root)?;

    let mut offenders: BTreeMap<String, Vec<Violation>> = BTreeMap::new();
    for rel in &files {
        let path = root.join(rel);
        // A ladder entry can be a symlink to another ladder entry (AGENTS.md
        // points at CLAUDE.md); scanning the target twice would double-report.
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{rel}: could not read: {e}"))?;
        let v = scan(&text);
        if !v.is_empty() {
            offenders.insert(rel.clone(), v);
        }
    }

    let mut errors: Vec<String> = Vec::new();

    for (rel, v) in &offenders {
        if baseline.contains_key(rel) {
            continue;
        }
        for hit in v {
            errors.push(format!(
                "{rel}:{}: `--` used as a separator or em-dash substitute\n      {}",
                hit.line,
                hit.text.trim()
            ));
        }
    }

    for (rel, reason) in &baseline {
        if !offenders.contains_key(rel) {
            errors.push(format!(
                "{BASELINE}: `{rel}` is clean now, so delete its line (carried as: {reason})"
            ));
        }
    }

    if errors.is_empty() {
        println!(
            "check-doc-style: {} ladder files scanned, {} carried in the baseline",
            files.len(),
            baseline.len()
        );
        return Ok(());
    }

    let mut msg = String::from(
        "check-doc-style: the documentation ladder (docs/, top-level *.md) does not use `--` \
         as a separator or em-dash substitute.\n\
         Reword the sentence: a comma, a colon, a period, or parentheses. Do not substitute \
         a single `-` or an em-dash.\n\
         CLI flags, code blocks, code spans, table rules and link targets are already exempt.\n\n",
    );
    for e in &errors {
        msg.push_str("  - ");
        msg.push_str(e);
        msg.push('\n');
    }
    Err(msg)
}

/// Locate the workspace root by walking up from the xtask manifest directory.
fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_string())
        .map(|p| p.to_path_buf())
}

/// Tracked markdown on the documentation ladder: everything under `docs/`,
/// plus the top-level `*.md` files.
fn ladder_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "*.md"])
        .output()
        .map_err(|e| format!("could not run `git ls-files`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git ls-files` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let mut files: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|s| !s.is_empty())
        .filter(|s| s.starts_with("docs/") || !s.contains('/'))
        .map(str::to_string)
        .collect();
    files.sort();
    Ok(files)
}

/// Read the shrink-only ledger of files allowed to still carry violations.
fn read_baseline(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let path = root.join(BASELINE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{BASELINE}: could not read: {e}")),
    };
    let mut map = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (file, reason) = line
            .split_once('#')
            .ok_or_else(|| format!("{BASELINE}:{}: entry needs `<path> # <reason>`", n + 1))?;
        map.insert(file.trim().to_string(), reason.trim().to_string());
    }
    Ok(map)
}

/// Report every prose `--` in one markdown document.
///
/// Works by masking each collision mode out of the text, then reading what is
/// left. Masking rather than skipping keeps line numbers exact and lets a
/// construct that wraps across a line break (an inline code span, an HTML
/// comment) be excluded as one unit.
pub fn scan(text: &str) -> Vec<Violation> {
    let lines: Vec<&str> = text.lines().collect();
    // `masked[i][j]` is true where character j of line i is not prose.
    let chars: Vec<Vec<char>> = lines.iter().map(|l| l.chars().collect()).collect();
    let mut masked: Vec<Vec<bool>> = chars.iter().map(|l| vec![false; l.len()]).collect();

    mask_blocks(&lines, &mut masked);
    mask_spans(&chars, &mut masked);

    let mut out = Vec::new();
    for (i, row) in chars.iter().enumerate() {
        if !has_prose_dash(row, &masked[i]) {
            continue;
        }
        let visible: String = row
            .iter()
            .zip(&masked[i])
            .filter(|(_, m)| !**m)
            .map(|(c, _)| *c)
            .collect();
        if is_rule_row(&visible) {
            continue;
        }
        let mut j = 0;
        while j < row.len() {
            if masked[i][j] || row[j] != '-' {
                j += 1;
                continue;
            }
            let start = j;
            while j < row.len() && row[j] == '-' && !masked[i][j] {
                j += 1;
            }
            if j - start < 2 {
                continue;
            }
            if is_cli_flag(row, j) || is_null_cell(row, &masked[i], start, j) {
                continue;
            }
            out.push(Violation {
                line: i + 1,
                text: lines[i].to_string(),
            });
        }
    }
    out
}

/// Mask fenced code blocks and indented code blocks, which are line-shaped.
fn mask_blocks(lines: &[&str], masked: &mut [Vec<bool>]) {
    let mut fence: Option<char> = None;
    let mut prev_blank = true;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let opener = trimmed
            .starts_with("```")
            .then_some('`')
            .or_else(|| trimmed.starts_with("~~~").then_some('~'));
        if let Some(tok) = opener {
            match fence {
                None => fence = Some(tok),
                Some(open) if open == tok => fence = None,
                Some(_) => {}
            }
            masked[i].iter_mut().for_each(|m| *m = true);
            prev_blank = false;
            continue;
        }
        if fence.is_some() {
            masked[i].iter_mut().for_each(|m| *m = true);
            prev_blank = false;
            continue;
        }
        let indented_code = prev_blank
            && line.starts_with("    ")
            && !line.trim_start().starts_with(['-', '*', '+'])
            && !starts_ordered_item(line.trim_start());
        if indented_code {
            masked[i].iter_mut().for_each(|m| *m = true);
            prev_blank = false;
            continue;
        }
        prev_blank = line.trim().is_empty();
    }
}

/// True for `1. ` / `2) ` style list markers, which are prose, not code.
fn starts_ordered_item(s: &str) -> bool {
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && matches!(s.chars().nth(digits), Some('.') | Some(')'))
}

/// Mask inline code spans, HTML comments and link targets. Each may wrap
/// across a line break, so this walks the document as one stream.
fn mask_spans(chars: &[Vec<char>], masked: &mut [Vec<bool>]) {
    // Flatten to (line, col) so a construct can span a newline. Characters
    // already masked as code blocks are dropped rather than carried, so a
    // span opened in prose cannot close on a backtick inside a fence.
    let flat: Vec<(usize, usize, char)> = chars
        .iter()
        .enumerate()
        .flat_map(|(i, row)| row.iter().enumerate().map(move |(j, c)| (i, j, *c)))
        .filter(|(i, j, _)| !masked[*i][*j])
        .collect();
    let at = |k: usize| flat.get(k).map(|t| t.2);

    let mut k = 0;
    while k < flat.len() {
        let close: Option<usize> = if at(k) == Some('`') {
            let ticks = (k..flat.len()).take_while(|&n| at(n) == Some('`')).count();
            find_backtick_close(&flat, k + ticks, ticks).map(|end| end + ticks)
        } else if starts_with(&flat, k, "<!--") {
            find_literal(&flat, k + 4, "-->").map(|end| end + 3)
        } else if at(k) == Some(']') && at(k + 1) == Some('(') {
            find_literal(&flat, k + 2, ")").map(|end| end + 1)
        } else {
            None
        };
        match close {
            Some(end) => {
                for item in flat.iter().take(end).skip(k) {
                    masked[item.0][item.1] = true;
                }
                k = end;
            }
            None => k += 1,
        }
    }
}

/// Find the run of `ticks` backticks that closes a span opened at `from`.
fn find_backtick_close(flat: &[(usize, usize, char)], from: usize, ticks: usize) -> Option<usize> {
    let mut k = from;
    while k < flat.len() {
        if flat[k].2 == '`' {
            let run = (k..flat.len()).take_while(|&n| flat[n].2 == '`').count();
            if run == ticks {
                return Some(k);
            }
            k += run;
        } else {
            k += 1;
        }
    }
    None
}

/// Find the start index of `needle` at or after `from`.
fn find_literal(flat: &[(usize, usize, char)], from: usize, needle: &str) -> Option<usize> {
    (from..flat.len()).find(|&k| starts_with(flat, k, needle))
}

fn starts_with(flat: &[(usize, usize, char)], k: usize, needle: &str) -> bool {
    needle
        .chars()
        .enumerate()
        .all(|(n, c)| flat.get(k + n).map(|t| t.2) == Some(c))
}

fn has_prose_dash(row: &[char], masked: &[bool]) -> bool {
    row.windows(2)
        .enumerate()
        .any(|(j, w)| w == ['-', '-'] && !masked[j] && !masked[j + 1])
}

/// A table separator row or a horizontal rule: nothing but rule characters.
fn is_rule_row(visible: &str) -> bool {
    let t = visible.trim();
    !t.is_empty() && t.chars().all(|c| matches!(c, '|' | '+' | '-' | ':' | ' '))
}

/// `--flag`: a CLI flag name, exempt wherever it appears.
fn is_cli_flag(row: &[char], after: usize) -> bool {
    matches!(row.get(after), Some(c) if c.is_ascii_alphanumeric())
}

/// `| -- |`: a table cell used as a no-data marker, which is tabular data.
fn is_null_cell(row: &[char], masked: &[bool], start: usize, end: usize) -> bool {
    let visible: String = row
        .iter()
        .zip(masked)
        .filter(|(_, m)| !**m)
        .map(|(c, _)| *c)
        .collect();
    if !visible.contains('|') {
        return false;
    }
    let clear = |range: &mut dyn Iterator<Item = usize>| {
        for j in range {
            if masked[j] {
                continue;
            }
            match row[j] {
                '|' => return true,
                c if c.is_whitespace() => {}
                _ => return false,
            }
        }
        true
    };
    clear(&mut (0..start).rev()) && clear(&mut (end..row.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(text: &str) -> Vec<usize> {
        scan(text).into_iter().map(|v| v.line).collect()
    }

    #[test]
    fn plain_prose_dash_is_a_violation() {
        assert_eq!(hits("the hot send path -- per-message cost matters\n"), [1]);
    }

    #[test]
    fn cli_flags_are_exempt() {
        assert!(hits("run cargo test --workspace --no-fail-fast first\n").is_empty());
    }

    #[test]
    fn fenced_code_is_exempt() {
        let doc = "prose\n\n```sh\ncargo run -- --mode a -- b\n```\n\nmore prose\n";
        assert!(hits(doc).is_empty());
    }

    #[test]
    fn tilde_fence_is_exempt() {
        assert!(hits("~~~\ndreamvm daemon -- -mode embedded\n~~~\n").is_empty());
    }

    #[test]
    fn inline_code_span_is_exempt() {
        assert!(hits("call `dreamvm daemon -- -mode embedded` to start\n").is_empty());
    }

    #[test]
    fn inline_code_span_wrapping_a_line_break_is_exempt() {
        assert!(hits("run `cargo test -p x\n-- --nocapture` and read it\n").is_empty());
    }

    #[test]
    fn indented_code_block_is_exempt() {
        assert!(hits("prose here\n\n    dreamvm daemon -- -mode embedded\n\nmore\n").is_empty());
    }

    #[test]
    fn indented_list_continuation_is_still_prose() {
        assert_eq!(hits("prose\n\n  - item\n    a gloss -- an aside\n"), [4]);
    }

    #[test]
    fn table_rules_are_exempt() {
        assert!(hits("| a | b |\n| --- | --- |\n| 1 | 2 |\n").is_empty());
        assert!(hits("  ------+------+------\n").is_empty());
        assert!(hits("-----\n").is_empty());
    }

    #[test]
    fn table_null_cells_are_exempt() {
        assert!(hits("| sieve | -- | 448 | -- |\n").is_empty());
    }

    #[test]
    fn table_cell_prose_is_still_a_violation() {
        assert_eq!(hits("| sieve | holds -- at the floor | 448 |\n"), [1]);
    }

    #[test]
    fn html_comments_are_exempt() {
        assert!(hits("<!-- GENERATED by a tool. DO NOT EDIT. -->\n").is_empty());
    }

    #[test]
    fn link_targets_are_exempt() {
        assert!(hits("see [break mode](#5-break--signal-mode) below\n").is_empty());
    }

    #[test]
    fn link_text_is_still_prose() {
        assert_eq!(hits("see [break -- signal](#anchor) below\n"), [1]);
    }

    #[test]
    fn several_dashes_on_one_line_report_once_each() {
        assert_eq!(hits("a -- b -- c\n"), [1, 1]);
    }

    #[test]
    fn a_rule_row_inside_a_fence_does_not_toggle_it() {
        let doc = "```\n| --- |\n```\nprose -- with a dash\n";
        assert_eq!(hits(doc), [4]);
    }

    #[test]
    fn em_dash_style_triple_hyphen_in_prose_is_a_violation() {
        assert_eq!(hits("the verdict --- unchanged --- still holds\n"), [1, 1]);
    }
}
