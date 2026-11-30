//! `cargo xtask check-doc-style` -- enforce prose, ASCII, path, and naming
//! hygiene across the documentation ladder (`docs/`, `examples/`, and top-level
//! `*.md` files, including `CHANGELOG.md`).
//!
//! ## Enforced rules
//!
//! 1. **No prose `--` separators:** `--` may appear in CLI flags (`--release`),
//!    code blocks, inline code spans, table separator rules, null table cells
//!    (`| -- |`), HTML comments, and Markdown link targets, never as a prose
//!    clause separator or em-dash substitute.
//! 2. **Pure 7-bit ASCII outside fenced code blocks:** rejects bytes `>= 0x80`
//!    across prose, headings, tables, inline code spans, and indented text on
//!    the documentation ladder (including `CHANGELOG.md`; fenced code blocks
//!    and generated conformance reports are exempt).
//! 3. **No machine-local paths or `file:` URIs:** rejects `/home/`, `/Users/`,
//!    `C:\Users\`, `C:/Users/`, and `file:` URIs (`file:/...` and `file://...`)
//!    across prose, inline code spans, and code blocks, plus unbackticked `~/`
//!    shortcuts in prose (use `$HOME/`).
//! 4. **No banned refactor jargon, retired SDK identifiers, or legacy config/env
//!    names:** scans unmasked prose (including across single line breaks) for
//!    retired refactor shorthand (`micro-core`, `next-gen`, `CoreVm`,
//!    `selected runtime`, `selected process heap`, `Door A`, `Door B`, etc.),
//!    scans prose, inline code spans, and code blocks for retired public SDK
//!    identifiers (`CoreVm`, `CoreBifEnv`, `CoreDest`, `CoreNodeError`,
//!    `CoreTlsVerifyMode`, `CoreTlsConfig`, `CoreQuicConfig`, `SnapshotVm`,
//!    `FiberExit`, `ServiceStart`, `DreamVm.`) and legacy `dream.toml` /
//!    `DREAM_*` names with zero migration-snippet exemptions.
//! 5. **Calm narrative tone:** rejects prose exclamation marks (`[A-Za-z]!`
//!    outside GitHub `[!NOTE]`-style alerts) and ALL-CAPS emphasis words
//!    (`NEVER`, `ONLY`, `ALWAYS`, `WITHOUT`, `BEFORE`) in `README.md`,
//!    `docs/` `features.md`, `docs/concepts/**`, `docs/guides/**`, and
//!    `examples/**`.

use crate::workspace::workspace_root;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

const BASELINE: &str = "crates/xtask/doc-style-baseline.txt";

/// Case-insensitive phrases banned in unmasked documentation prose (matched
/// across single line breaks).
const BANNED_PROSE_JARGON: &[&str] = &[
    "micro-core",
    "micro core",
    "next-gen",
    "selected authority",
    "selected ownership",
    "selected process heap",
    "selected runtime",
    "selected composition",
    "ordinary runtime authority",
    "authority cut",
    "authority switch",
    "door a",
    "door b",
    "authoring doors",
];

/// Case-sensitive identifiers banned in unmasked documentation prose.
const BANNED_PROSE_IDENTS: &[&str] = &["CoreVm"];

/// Retired public SDK identifiers banned across prose, inline code spans, and
/// code blocks (excluding the stewardship documentation anti-pattern list).
const BANNED_RETIRED_PUBLIC_IDENTS: &[&str] = &[
    "CoreVm",
    "CoreBifEnv",
    "CoreDest",
    "CoreNodeError",
    "CoreTlsVerifyMode",
    "CoreTlsConfig",
    "CoreQuicConfig",
    "SnapshotVm",
    "FiberExit",
    "ServiceStart",
];

/// Legacy configuration and lockfile names banned in prose, code spans, and code blocks.
const BANNED_LEGACY_CONFIG_FILES: &[&str] = &[
    "dream.toml",
    "dream.build.toml",
    "dream.local.toml",
    "dream.build.lock",
];

/// ALL-CAPS emphasis tokens banned in unmasked prose of narrative documentation.
const BANNED_NARRATIVE_CAPS: &[&str] = &["NEVER", "ONLY", "ALWAYS", "WITHOUT", "BEFORE"];

/// GitHub blockquote alert markers exempted from the prose `!` check.
const GITHUB_ALERTS: &[&str] = &[
    "[!NOTE]",
    "[!TIP]",
    "[!IMPORTANT]",
    "[!WARNING]",
    "[!CAUTION]",
];

/// One style violation on the documentation ladder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub line: usize,
    pub reason: String,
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
        // Skip symlinks (AGENTS.md -> CLAUDE.md) so the target is scanned once.
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("{rel}: could not read: {e}"))?;
        let v = scan_bytes_for_file(rel, &bytes);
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
                "{rel}:{}: {}\n      {}",
                hit.line,
                hit.reason,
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
        "check-doc-style: documentation style check failed on the documentation ladder \
         (docs/, examples/, top-level *.md).\n\
         Fix prose `--` dashes, non-ASCII bytes, machine-local paths / `file:` URIs, \
         retired refactor jargon / SDK identifiers, legacy `dream.toml` / `DREAM_*` names, \
         or narrative `!` / ALL-CAPS emphasis.\n\n",
    );
    for e in &errors {
        msg.push_str("  - ");
        msg.push_str(e);
        msg.push('\n');
    }
    Err(msg)
}

/// Tracked and unstaged non-ignored markdown on the documentation ladder:
/// everything under `docs/` or `examples/`, plus top-level `*.md` files.
fn ladder_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "*.md",
        ])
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
        .filter(|s| s.starts_with("docs/") || s.starts_with("examples/") || !s.contains('/'))
        .map(str::to_string)
        .collect();
    files.retain(|rel| root.join(rel).is_file());
    files.sort();
    files.dedup();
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
        let file = file.trim();
        if map
            .insert(file.to_string(), reason.trim().to_string())
            .is_some()
        {
            return Err(format!("{BASELINE}:{}: `{file}` is listed twice", n + 1));
        }
    }
    Ok(map)
}

fn is_generated_conformance(rel: &str) -> bool {
    let otp = concat!("docs/reference/conformance/", "otp.md");
    let elixir = concat!("docs/reference/conformance/", "elixir.md");
    let phoenix = concat!("docs/reference/conformance/", "phoenix.md");
    rel == otp || rel == elixir || rel == phoenix
}

fn is_stewardship_doc_guide(rel: &str) -> bool {
    rel == concat!("docs/stewardship/", "documentation.md")
}

fn is_anti_pattern_governance_doc(rel: &str) -> bool {
    rel == "CLAUDE.md" || rel == "AGENTS.md" || is_stewardship_doc_guide(rel)
}

fn is_narrative_doc(rel: &str) -> bool {
    rel == "README.md"
        || rel == concat!("docs/", "features.md")
        || rel.starts_with("docs/concepts/")
        || rel.starts_with("docs/guides/")
        || rel.starts_with("examples/")
}

struct DocumentMasks {
    /// True on lines inside a fenced code block (including its opener/closer).
    fenced_line: Vec<bool>,
    /// True on lines inside a 4-space / tab indented code block.
    indented_line: Vec<bool>,
    /// Masks HTML comments (`<!-- ... -->`) outside code blocks and inline code spans.
    comment_masked: Vec<Vec<bool>>,
    /// Masks fenced blocks, indented code blocks, HTML comments, inline code
    /// spans, and Markdown link destinations.
    prose_masked: Vec<Vec<bool>>,
}

#[derive(Clone, Copy)]
struct FenceState {
    tok: char,
    count: usize,
    bq_depth: usize,
    max_close_indent: usize,
}

/// Build per-rule character masks with joint `(fence, indented, list_stack,
/// html_comment, inline_code)` state so an HTML comment containing ```` ``` ````
/// cannot toggle fence state, an unclosed `<!--` inside a fenced block cannot
/// hide later prose, unclosed backticks leave subsequent text unmasked,
/// blockquote/list-item code fences open and close cleanly, and CommonMark
/// list-item continuation paragraphs are distinguished from 4-space indented
/// code blocks.
fn build_masks(lines: &[&str], chars: &[Vec<char>]) -> DocumentMasks {
    let n = lines.len();
    let mut fenced_line = vec![false; n];
    let mut indented_line = vec![false; n];
    let mut comment_masked: Vec<Vec<bool>> = chars.iter().map(|r| vec![false; r.len()]).collect();
    let mut prose_masked: Vec<Vec<bool>> = chars.iter().map(|r| vec![false; r.len()]).collect();

    let mut fence: Option<FenceState> = None;
    let mut prev_blank = true;
    let mut in_paragraph = false;
    let mut prev_bq_depth = 0usize;
    let mut in_indented_code: Option<usize> = None;
    let mut list_stack: Vec<usize> = Vec::new();
    let mut in_html_comment = false;
    let mut inline_span_end: Option<(usize, usize)> = None;

    for i in 0..n {
        let line = lines[i];
        let row = &chars[i];

        // 1. Inside an open fenced code block: HTML comments do not start here;
        //    only a matching closing fence (or exiting an enclosing blockquote)
        //    ends the block.
        if let Some(fstate) = fence {
            let (inner_line, stripped_bq) = strip_n_blockquote_prefixes(line, fstate.bq_depth);
            if stripped_bq < fstate.bq_depth {
                fence = None;
                in_paragraph = false;
            } else {
                fenced_line[i] = true;
                prose_masked[i].fill(true);
                let inner_indent = line_indent_cols(inner_line);
                let inner_trimmed = inner_line.trim_start();
                if inner_indent < fstate.max_close_indent
                    && let Some((tok, count)) =
                        fence_run(inner_trimmed, '`').or_else(|| fence_run(inner_trimmed, '~'))
                    && tok == fstate.tok
                    && count >= fstate.count
                    && inner_trimmed[count..].trim().is_empty()
                {
                    fence = None;
                }
                prev_blank = false;
                in_paragraph = false;
                continue;
            }
        }

        // 2. Inside a multi-line HTML comment: consume characters until `-->`
        //    before considering any fence opener on later lines.
        let mut start_col = 0usize;
        if in_html_comment {
            if let Some(end_col) =
                mask_comment_until_close(row, 0, &mut comment_masked[i], &mut prose_masked[i])
            {
                in_html_comment = false;
                start_col = end_col;
            } else {
                prev_blank = false;
                continue;
            }
        }

        // 3. Inside a verified multi-line inline code span: mask through the
        //    pre-located `(end_line, end_col)` closing backtick run.
        if let Some((end_line, end_col)) = inline_span_end {
            if i < end_line {
                prose_masked[i].fill(true);
                prev_blank = false;
                in_paragraph = true;
                continue;
            }
            for m in prose_masked[i].iter_mut().take(end_col) {
                *m = true;
            }
            inline_span_end = None;
            start_col = end_col;
        }

        let (after_bq, bq_depth) = strip_blockquote_prefixes(line);
        let indent = line_indent_cols(after_bq);
        let trimmed = after_bq.trim_start();

        // 4. Line-start block checks apply only when line `i` was not mid-comment
        //    or mid-inline-span at column 0 (`inline_span_end.is_none()`).
        if start_col == 0 {
            if bq_depth != prev_bq_depth {
                list_stack.clear();
                in_indented_code = None;
                in_paragraph = false;
                prev_bq_depth = bq_depth;
            }

            if let Some(min_indent) = in_indented_code {
                if trimmed.is_empty() {
                    indented_line[i] = true;
                    prose_masked[i].fill(true);
                    prev_blank = true;
                    in_paragraph = false;
                    continue;
                }
                if indent >= min_indent {
                    indented_line[i] = true;
                    prose_masked[i].fill(true);
                    prev_blank = false;
                    in_paragraph = false;
                    continue;
                }
                in_indented_code = None;
            }

            if trimmed.is_empty() {
                prev_blank = true;
                in_paragraph = false;
                continue;
            }

            let parsed_list = parse_list_marker(after_bq, indent);
            if !in_paragraph
                || trimmed.starts_with('#')
                || is_thematic_break(trimmed)
                || parsed_list.is_some()
            {
                while list_stack.last().is_some_and(|&c| indent < c) {
                    list_stack.pop();
                }
            }

            let list_indent = list_stack.last().copied().unwrap_or(0);
            let code_min_indent = list_indent + 4;

            if indent < code_min_indent
                && let Some((tok, count)) =
                    fence_run(trimmed, '`').or_else(|| fence_run(trimmed, '~'))
                && (tok != '`' || !trimmed[count..].contains('`'))
            {
                fence = Some(FenceState {
                    tok,
                    count,
                    bq_depth,
                    max_close_indent: code_min_indent,
                });
                fenced_line[i] = true;
                prose_masked[i].fill(true);
                prev_blank = false;
                in_paragraph = false;
                continue;
            }

            if prev_blank && indent >= code_min_indent {
                in_indented_code = Some(code_min_indent);
                indented_line[i] = true;
                prose_masked[i].fill(true);
                prev_blank = false;
                in_paragraph = false;
                continue;
            }

            if indent < code_min_indent
                && let Some((content_col, after_marker)) = parsed_list
            {
                list_stack.push(content_col);
                let rest_indent = line_indent_cols(after_marker);
                let rest_trimmed = after_marker.trim_start();
                if rest_indent < 4
                    && let Some((tok, count)) =
                        fence_run(rest_trimmed, '`').or_else(|| fence_run(rest_trimmed, '~'))
                    && (tok != '`' || !rest_trimmed[count..].contains('`'))
                {
                    fence = Some(FenceState {
                        tok,
                        count,
                        bq_depth,
                        max_close_indent: content_col + 4,
                    });
                    fenced_line[i] = true;
                    prose_masked[i].fill(true);
                    prev_blank = false;
                    in_paragraph = false;
                    continue;
                }
            }

            in_paragraph = !trimmed.starts_with('#') && !is_thematic_break(trimmed);
        } else {
            in_paragraph = !trimmed.is_empty();
        }

        prev_blank = trimmed.is_empty();
        let active_code_min_indent = list_stack.last().copied().unwrap_or(0) + 4;

        // 5. Scan inline `<!-- ... -->` comments and verified `` `...` `` spans
        //    across the remainder of line `i`.
        let mut j = start_col;
        while j < row.len() {
            if row[j] == '`' {
                let ticks = (j..row.len()).take_while(|&k| row[k] == '`').count();
                if let Some((end_line, end_col)) = find_closing_backticks(
                    lines,
                    chars,
                    i,
                    j + ticks,
                    ticks,
                    bq_depth,
                    active_code_min_indent,
                ) {
                    if end_line == i {
                        for m in prose_masked[i].iter_mut().take(end_col).skip(j) {
                            *m = true;
                        }
                        j = end_col;
                    } else {
                        for m in prose_masked[i].iter_mut().skip(j) {
                            *m = true;
                        }
                        inline_span_end = Some((end_line, end_col));
                        break;
                    }
                } else {
                    // Unclosed backtick run: leave literal backticks and
                    // subsequent paragraph text unmasked.
                    j += ticks;
                }
            } else if matches_at(row, j, "<!--") {
                if let Some(end_col) =
                    mask_comment_until_close(row, j, &mut comment_masked[i], &mut prose_masked[i])
                {
                    j = end_col;
                } else {
                    in_html_comment = true;
                    break;
                }
            } else {
                j += 1;
            }
        }
    }

    // 6. Mask Markdown inline link targets `](...)` (including multiline) and
    //    reference link target definitions `^[label]: dest` in `prose_masked`.
    mask_link_targets(
        lines,
        chars,
        &fenced_line,
        &indented_line,
        &mut prose_masked,
    );

    DocumentMasks {
        fenced_line,
        indented_line,
        comment_masked,
        prose_masked,
    }
}

/// Look ahead across the current paragraph (`lines[start_line..]`, stopping at
/// blank lines, blockquote changes, or line-start code fence openers) for a
/// matching `ticks`-length backtick run.
fn find_closing_backticks(
    lines: &[&str],
    chars: &[Vec<char>],
    start_line: usize,
    start_col: usize,
    ticks: usize,
    start_bq_depth: usize,
    code_min_indent: usize,
) -> Option<(usize, usize)> {
    for (line_idx, row) in chars.iter().enumerate().skip(start_line) {
        if line_idx > start_line {
            let (after_bq, bq_depth) = strip_blockquote_prefixes(lines[line_idx]);
            if bq_depth != start_bq_depth {
                return None;
            }
            let t = after_bq.trim_start();
            if t.is_empty() {
                return None;
            }
            if line_indent_cols(after_bq) < code_min_indent
                && let Some((tok, count)) = fence_run(t, '`').or_else(|| fence_run(t, '~'))
                && (tok != '`' || !t[count..].contains('`'))
            {
                return None;
            }
        }
        let mut k = if line_idx == start_line { start_col } else { 0 };
        while k < row.len() {
            if row[k] == '`' {
                let run = (k..row.len()).take_while(|&n| row[n] == '`').count();
                if run == ticks {
                    return Some((line_idx, k + run));
                }
                k += run;
            } else {
                k += 1;
            }
        }
    }
    None
}

fn mask_comment_until_close(
    row: &[char],
    from: usize,
    comment_masked: &mut [bool],
    prose_masked: &mut [bool],
) -> Option<usize> {
    let search_from = if matches_at(row, from, "<!--") {
        for k in from..from + 4 {
            comment_masked[k] = true;
            prose_masked[k] = true;
        }
        from + 4
    } else {
        from
    };
    let mut k = search_from;
    while k < row.len() {
        if matches_at(row, k, "-->") {
            for idx in k..k + 3 {
                comment_masked[idx] = true;
                prose_masked[idx] = true;
            }
            return Some(k + 3);
        }
        comment_masked[k] = true;
        prose_masked[k] = true;
        k += 1;
    }
    None
}

fn matches_at(row: &[char], idx: usize, literal: &str) -> bool {
    literal
        .chars()
        .enumerate()
        .all(|(off, ch)| row.get(idx + off) == Some(&ch))
}

fn mask_link_targets(
    lines: &[&str],
    chars: &[Vec<char>],
    fenced_line: &[bool],
    indented_line: &[bool],
    prose_masked: &mut [Vec<bool>],
) {
    for (i, line) in lines.iter().enumerate() {
        if fenced_line[i] || indented_line[i] {
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with('[')
            && let Some(colon_rel) = trimmed.find("]:")
        {
            let lead_chars = line.chars().count() - trimmed.chars().count();
            let prefix_chars = trimmed[..colon_rel + 2].chars().count();
            if !prose_masked[i].get(lead_chars).copied().unwrap_or(true) {
                for m in prose_masked[i].iter_mut().skip(lead_chars + prefix_chars) {
                    *m = true;
                }
            }
        }
    }

    let flat: Vec<(usize, usize, char)> = chars
        .iter()
        .enumerate()
        .flat_map(|(i, row)| row.iter().enumerate().map(move |(j, c)| (i, j, *c)))
        .filter(|(i, j, _)| !prose_masked[*i][*j])
        .collect();
    let at = |k: usize| flat.get(k).map(|t| t.2);

    let mut k = 0;
    while k < flat.len() {
        if at(k) == Some(']')
            && at(k + 1) == Some('(')
            && flat[k].0 == flat[k + 1].0
            && flat[k].1 + 1 == flat[k + 1].1
            && let Some(end) = find_paren_close(&flat, k + 2).map(|e| e + 1)
        {
            for item in flat.iter().take(end).skip(k) {
                prose_masked[item.0][item.1] = true;
            }
            k = end;
        } else {
            k += 1;
        }
    }
}

fn find_paren_close(flat: &[(usize, usize, char)], from: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut in_angles = false;
    let mut quote: Option<char> = None;
    let mut prev_ws = true;
    let mut prev_line = flat.get(from.saturating_sub(1)).map_or(0, |t| t.0);
    let mut idx = from;
    while idx < flat.len() {
        let item = flat[idx];
        if item.0 > prev_line + 1 {
            // Blank line breaks an unclosed inline link destination.
            return None;
        }
        let line_jumped = item.0 > prev_line;
        prev_line = item.0;
        let ws_before = prev_ws || line_jumped;
        prev_ws = item.2.is_ascii_whitespace();
        if let Some(q) = quote {
            if item.2 == '\\' {
                idx += 2;
                continue;
            }
            if item.2 == q {
                quote = None;
            }
            idx += 1;
            continue;
        }
        match item.2 {
            '\\' => {
                idx += 2;
                continue;
            }
            '<' => in_angles = true,
            '>' => in_angles = false,
            '"' | '\'' if !in_angles && depth == 1 && ws_before => {
                quote = Some(item.2);
            }
            '(' if !in_angles => depth += 1,
            ')' if !in_angles => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
        idx += 1;
    }
    None
}

/// Scan raw bytes of a ladder file so invalid UTF-8 and non-ASCII bytes outside
/// fenced code blocks are reported alongside structural Markdown checks.
pub fn scan_bytes_for_file(rel: &str, bytes: &[u8]) -> Vec<Violation> {
    let mut out = Vec::new();

    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().collect();
    let chars: Vec<Vec<char>> = lines.iter().map(|l| l.chars().collect()).collect();
    let masks = build_masks(&lines, &chars);

    // Generated conformance reports (`docs/reference/conformance/{otp,elixir,phoenix}.md`)
    // skip prose `--`, non-ASCII corpus test strings, refactor jargon, narrative
    // exclamation marks, and retired-ident checks while still enforcing
    // `scan_local_paths` (machine-local paths and `file:` URIs).
    if is_generated_conformance(rel) {
        scan_local_paths(
            &lines,
            &chars,
            &masks.comment_masked,
            &masks.prose_masked,
            &mut out,
        );
        out.sort_by_key(|v| v.line);
        return out;
    }

    for (idx, raw_line) in bytes.split(|&b| b == b'\n').enumerate() {
        if masks.fenced_line.get(idx).copied().unwrap_or(false) {
            continue;
        }
        let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if let Some(&bad) = raw_line.iter().find(|&&b| b >= 0x80) {
            out.push(Violation {
                line: idx + 1,
                reason: format!(
                    "non-ASCII byte 0x{bad:02x} outside fenced code block (prose must be pure 7-bit ASCII)"
                ),
                text: String::from_utf8_lossy(raw_line).into_owned(),
            });
        }
    }

    scan_prose_dashes(&lines, &chars, &masks.prose_masked, &mut out);

    scan_local_paths(
        &lines,
        &chars,
        &masks.comment_masked,
        &masks.prose_masked,
        &mut out,
    );
    if !is_anti_pattern_governance_doc(rel) {
        scan_refactor_jargon(&lines, &chars, &masks, &mut out);
    }
    scan_legacy_config_env_and_retired_idents(rel, &lines, &chars, &masks.comment_masked, &mut out);
    if is_narrative_doc(rel) {
        scan_narrative_tone(&lines, &chars, &masks, &mut out);
    }

    out.sort_by_key(|v| v.line);
    out
}

/// Scan a prose/reference Markdown document with default non-generated rules
/// (used by unit tests).
#[cfg(test)]
pub fn scan(text: &str) -> Vec<Violation> {
    let sample = concat!("docs/reference/", "sample.md");
    scan_bytes_for_file(sample, text.as_bytes())
}

/// Scan a narrative Markdown document (`README.md`, `docs/concepts/**`,
/// `docs/guides/**`, `examples/**`).
#[cfg(test)]
pub fn scan_narrative(text: &str) -> Vec<Violation> {
    let sample = concat!("docs/guides/", "sample.md");
    scan_bytes_for_file(sample, text.as_bytes())
}

fn scan_prose_dashes(
    lines: &[&str],
    chars: &[Vec<char>],
    prose_masked: &[Vec<bool>],
    out: &mut Vec<Violation>,
) {
    for (i, row) in chars.iter().enumerate() {
        if !has_prose_dash(row, &prose_masked[i]) {
            continue;
        }
        let visible: String = row
            .iter()
            .zip(&prose_masked[i])
            .filter(|(_, m)| !**m)
            .map(|(c, _)| *c)
            .collect();
        if is_rule_row(&visible) {
            continue;
        }
        let mut j = 0;
        while j < row.len() {
            if prose_masked[i][j] || row[j] != '-' {
                j += 1;
                continue;
            }
            let start = j;
            while j < row.len() && row[j] == '-' && !prose_masked[i][j] {
                j += 1;
            }
            if j - start < 2 {
                continue;
            }
            if is_cli_flag(row, j) || is_null_cell(row, &prose_masked[i], start, j) {
                continue;
            }
            out.push(Violation {
                line: i + 1,
                reason: "`--` used as a separator or em-dash substitute".to_string(),
                text: lines[i].to_string(),
            });
        }
    }
}

fn scan_local_paths(
    lines: &[&str],
    chars: &[Vec<char>],
    comment_masked: &[Vec<bool>],
    prose_masked: &[Vec<bool>],
    out: &mut Vec<Violation>,
) {
    for (i, row) in chars.iter().enumerate() {
        let full_vis = visible_string(row, &comment_masked[i], ' ');
        let full_lower = full_vis.to_ascii_lowercase();

        for prefix in ["/home/", "/Users/"] {
            if contains_path_prefix(&full_vis, prefix) {
                out.push(Violation {
                    line: i + 1,
                    reason: format!(
                        "machine-local path `{prefix}...` is forbidden (use `$HOME/` or a relative path)"
                    ),
                    text: lines[i].to_string(),
                });
            }
        }
        for win_prefix in ["c:\\users\\", "c:/users/"] {
            if full_lower.contains(win_prefix) {
                out.push(Violation {
                    line: i + 1,
                    reason:
                        "machine-local Windows user path is forbidden (use a portable relative path)"
                            .to_string(),
                    text: lines[i].to_string(),
                });
            }
        }
        if contains_file_uri(&full_lower) {
            out.push(Violation {
                line: i + 1,
                reason: "`file:` URI scheme is forbidden in repository Markdown".to_string(),
                text: lines[i].to_string(),
            });
        }

        let prose_vis = visible_string(row, &prose_masked[i], ' ');
        if contains_tilde_shortcut(&prose_vis) {
            out.push(Violation {
                line: i + 1,
                reason: "prose `~/` home shortcut is forbidden (use `$HOME/`)".to_string(),
                text: lines[i].to_string(),
            });
        }
    }
}

/// Scan unmasked prose for banned refactor jargon, normalizing single line
/// breaks and runs of spaces so `"selected\nruntime"` cannot bypass
/// `"selected runtime"`.
fn scan_refactor_jargon(
    lines: &[&str],
    chars: &[Vec<char>],
    masks: &DocumentMasks,
    out: &mut Vec<Violation>,
) {
    let mut norm_bytes: Vec<u8> = Vec::new();
    let mut norm_lines: Vec<usize> = Vec::new();

    for (i, row) in chars.iter().enumerate() {
        let line_no = i + 1;
        if masks.fenced_line[i] || masks.indented_line[i] {
            norm_bytes.push(b'\n');
            norm_lines.push(line_no);
            continue;
        }
        let vis = visible_string(row, &masks.prose_masked[i], ' ');
        if vis.trim().is_empty() {
            norm_bytes.push(b'\n');
            norm_lines.push(line_no);
            continue;
        }
        for ch in vis.chars() {
            if ch == ' ' || ch == '\t' {
                if !matches!(norm_bytes.last(), Some(b' ' | b'\n')) {
                    norm_bytes.push(b' ');
                    norm_lines.push(line_no);
                }
            } else {
                let mut buf = [0u8; 4];
                for &b in ch.encode_utf8(&mut buf).as_bytes() {
                    norm_bytes.push(b.to_ascii_lowercase());
                    norm_lines.push(line_no);
                }
            }
        }
        // Single line break normalizes to a single space between consecutive
        // prose lines inside the same paragraph.
        if !matches!(norm_bytes.last(), Some(b' ' | b'\n')) {
            norm_bytes.push(b' ');
            norm_lines.push(line_no);
        }
    }

    let norm_str = String::from_utf8_lossy(&norm_bytes);
    for &phrase in BANNED_PROSE_JARGON {
        for start in find_word_bounded_offsets(&norm_str, phrase) {
            let line_no = norm_lines.get(start).copied().unwrap_or(1);
            out.push(Violation {
                line: line_no,
                reason: format!("banned refactor jargon or indirect metaphor `{phrase}` in prose"),
                text: lines.get(line_no - 1).copied().unwrap_or("").to_string(),
            });
        }
    }

    for (i, row) in chars.iter().enumerate() {
        let prose_vis = visible_string(row, &masks.prose_masked[i], ' ');
        for &ident in BANNED_PROSE_IDENTS {
            if contains_ident_bounded(&prose_vis, ident) {
                out.push(Violation {
                    line: i + 1,
                    reason: format!("banned internal refactor identifier `{ident}` in prose"),
                    text: lines[i].to_string(),
                });
            }
        }
    }
}

fn scan_legacy_config_env_and_retired_idents(
    rel: &str,
    lines: &[&str],
    chars: &[Vec<char>],
    comment_masked: &[Vec<bool>],
    out: &mut Vec<Violation>,
) {
    let check_retired_idents = !is_anti_pattern_governance_doc(rel);

    for (i, row) in chars.iter().enumerate() {
        let vis = visible_string(row, &comment_masked[i], ' ');
        if vis.trim().is_empty() {
            continue;
        }
        let vis_lower = vis.to_ascii_lowercase();
        for &legacy in BANNED_LEGACY_CONFIG_FILES {
            if contains_filename_bounded(&vis_lower, legacy) {
                out.push(Violation {
                    line: i + 1,
                    reason: format!(
                        "legacy filename `{legacy}` is forbidden (use `dreamvm.toml` / `dreamvm.local.toml` / `Cargo.lock`)"
                    ),
                    text: lines[i].to_string(),
                });
            }
        }

        for tok in find_legacy_dream_env_tokens(&vis) {
            out.push(Violation {
                line: i + 1,
                reason: format!(
                    "legacy `{tok}` environment variable is forbidden (use the canonical `DREAMVM_*` prefix)"
                ),
                text: lines[i].to_string(),
            });
        }

        if check_retired_idents {
            for &ident in BANNED_RETIRED_PUBLIC_IDENTS {
                if contains_ident_bounded(&vis, ident) {
                    out.push(Violation {
                        line: i + 1,
                        reason: format!(
                            "retired public SDK identifier `{ident}` is forbidden in documentation"
                        ),
                        text: lines[i].to_string(),
                    });
                }
            }
            if contains_dreamvm_mixed_case_prefix(&vis) {
                out.push(Violation {
                    line: i + 1,
                    reason: "non-canonical `DreamVm.` module casing is forbidden (use `DreamVM.`)"
                        .to_string(),
                    text: lines[i].to_string(),
                });
            }
        }
    }
}

fn scan_narrative_tone(
    lines: &[&str],
    chars: &[Vec<char>],
    masks: &DocumentMasks,
    out: &mut Vec<Violation>,
) {
    for (i, row) in chars.iter().enumerate() {
        if is_table_header_row(i, chars, masks) {
            continue;
        }
        let mut line_mask = masks.prose_masked[i].clone();
        mask_github_alerts(row, &mut line_mask);
        let vis = visible_string(row, &line_mask, ' ');
        if vis.trim().is_empty() {
            continue;
        }

        let vis_bytes = vis.as_bytes();
        let has_bang = vis_bytes
            .windows(2)
            .any(|w| w[0].is_ascii_alphabetic() && w[1] == b'!');
        if has_bang {
            out.push(Violation {
                line: i + 1,
                reason: "exclamation mark in narrative prose (use a period or wrap macro names in backticks)".to_string(),
                text: lines[i].to_string(),
            });
        }

        for &cap in BANNED_NARRATIVE_CAPS {
            if contains_ident_bounded(&vis, cap) {
                out.push(Violation {
                    line: i + 1,
                    reason: format!(
                        "ALL-CAPS emphasis `{cap}` in narrative prose (state requirements calmly in lowercase)"
                    ),
                    text: lines[i].to_string(),
                });
            }
        }
    }
}

/// True when line `i` is a Markdown table header row (contains `|` and is
/// immediately followed by a `| --- |` table delimiter row).
fn is_table_header_row(i: usize, chars: &[Vec<char>], masks: &DocumentMasks) -> bool {
    if i + 1 >= chars.len()
        || masks.fenced_line[i]
        || masks.indented_line[i]
        || masks.fenced_line[i + 1]
        || masks.indented_line[i + 1]
    {
        return false;
    }
    let header_vis = visible_string(&chars[i], &masks.prose_masked[i], ' ');
    if !header_vis.contains('|') {
        return false;
    }
    let delim_vis = visible_string(&chars[i + 1], &masks.prose_masked[i + 1], ' ');
    is_table_delimiter_row(&delim_vis)
}

fn is_table_delimiter_row(vis: &str) -> bool {
    let (after_bq, _) = strip_blockquote_prefixes(vis);
    let t = after_bq.trim();
    if !t.contains('|') || !t.contains('-') {
        return false;
    }
    if !t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t')) {
        return false;
    }
    let inner = t.strip_prefix('|').unwrap_or(t);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let cells: Vec<&str> = inner.split('|').collect();
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let c = cell.trim();
            let c = c.strip_prefix(':').unwrap_or(c);
            let c = c.strip_suffix(':').unwrap_or(c);
            !c.is_empty() && c.bytes().all(|b| b == b'-')
        })
}

fn find_legacy_dream_env_tokens(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut hits = Vec::new();
    let mut pos = 0;
    while let Some(rel) = s[pos..].find("DREAM_") {
        let start = pos + rel;
        let before_ok = start == 0 || !is_ident(bytes[start - 1]);
        let after_prefix = start + "DREAM_".len();
        if before_ok && after_prefix < bytes.len() && bytes[after_prefix] == b'*' {
            let end = after_prefix + 1;
            let after_ok = end == bytes.len() || !is_ident(bytes[end]);
            if after_ok {
                let candidate = &s[start..end];
                if !hits.contains(&candidate) {
                    hits.push(candidate);
                }
                pos = end;
                continue;
            }
        }
        if before_ok && after_prefix < bytes.len() && bytes[after_prefix].is_ascii_uppercase() {
            let mut end = after_prefix + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_uppercase()
                    || bytes[end].is_ascii_digit()
                    || bytes[end] == b'_')
            {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b'*' {
                end += 1;
            }
            let after_ok = end == bytes.len() || !is_ident(bytes[end]);
            if after_ok {
                let candidate = &s[start..end];
                if !hits.contains(&candidate) {
                    hits.push(candidate);
                }
                pos = end;
                continue;
            }
        }
        pos = start + 1;
    }
    hits
}

fn contains_dreamvm_mixed_case_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = 0;
    while let Some(rel) = s[pos..].find("DreamVm.") {
        let start = pos + rel;
        if start == 0 || !is_ident(bytes[start - 1]) {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn visible_string(row: &[char], mask: &[bool], replacement: char) -> String {
    row.iter()
        .zip(mask)
        .map(|(&c, &m)| if m { replacement } else { c })
        .collect()
}

fn contains_path_prefix(s: &str, prefix: &str) -> bool {
    let bytes = s.as_bytes();
    let mut pos = 0;
    while let Some(rel) = s[pos..].find(prefix) {
        let start = pos + rel;
        let before_ok = start == 0
            || !matches!(
                bytes[start - 1],
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.'
            );
        if before_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn contains_file_uri(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("file:") {
        let start = pos + rel;
        let before_ok = start == 0
            || !matches!(
                bytes[start - 1],
                b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b':'
            );
        let tail = &lower[start + "file:".len()..];
        // Catch `file:/...` and `file://...` anywhere (prose, inline code, or
        // fenced code blocks) plus `[...](file:...)` / `<file:...>` links,
        // without matching Erlang `file:open/2` calls.
        let is_link_open = (start >= 2 && &bytes[start - 2..start] == b"](")
            || (start >= 1 && bytes[start - 1] == b'<');
        if before_ok && (tail.starts_with('/') || is_link_open) {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn contains_tilde_shortcut(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut pos = 0;
    while let Some(rel) = s[pos..].find("~/") {
        let start = pos + rel;
        let before_ok = start == 0
            || !matches!(bytes[start - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'~');
        if before_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn find_word_bounded_offsets(haystack_lower: &str, needle_lower: &str) -> Vec<usize> {
    let bytes = haystack_lower.as_bytes();
    let nbytes = needle_lower.as_bytes();
    let mut matches = Vec::new();
    if nbytes.is_empty() || nbytes.len() > bytes.len() {
        return matches;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = 0;
    while let Some(rel) = haystack_lower[pos..].find(needle_lower) {
        let start = pos + rel;
        let end = start + nbytes.len();
        let before_ok = start == 0 || !is_word(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_word(bytes[end]);
        if before_ok && after_ok {
            matches.push(start);
            pos = end;
        } else {
            pos = start + 1;
        }
    }
    matches
}

fn contains_ident_bounded(haystack: &str, ident: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nbytes = ident.as_bytes();
    if nbytes.is_empty() || nbytes.len() > bytes.len() {
        return false;
    }
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = 0;
    while let Some(rel) = haystack[pos..].find(ident) {
        let start = pos + rel;
        let end = start + nbytes.len();
        let before_ok = start == 0 || !is_ident(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_ident(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn contains_filename_bounded(haystack_lower: &str, filename: &str) -> bool {
    let bytes = haystack_lower.as_bytes();
    let nbytes = filename.as_bytes();
    if nbytes.is_empty() || nbytes.len() > bytes.len() {
        return false;
    }
    let is_name_char = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut pos = 0;
    while let Some(rel) = haystack_lower[pos..].find(filename) {
        let start = pos + rel;
        let end = start + nbytes.len();
        let before_ok = start == 0 || !is_name_char(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_name_char(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn mask_github_alerts(row: &[char], mask: &mut [bool]) {
    let s: String = row.iter().collect();
    let trimmed = s.trim_start();
    if !trimmed.starts_with('>') {
        return;
    }
    for alert in GITHUB_ALERTS {
        let mut pos = 0;
        while let Some(rel) = s[pos..].find(alert) {
            let start_byte = pos + rel;
            let end_byte = start_byte + alert.len();
            let start_char = s[..start_byte].chars().count();
            let end_char = s[..end_byte].chars().count();
            for m in mask.iter_mut().take(end_char).skip(start_char) {
                *m = true;
            }
            pos = end_byte;
        }
    }
}

fn fence_run(trimmed: &str, ch: char) -> Option<(char, usize)> {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    (count >= 3).then_some((ch, count))
}

fn line_indent_cols(line: &str) -> usize {
    let mut cols = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += 4 - (cols % 4),
            _ => break,
        }
    }
    cols
}

fn is_thematic_break(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        match ch {
            '-' | '*' | '_' => {
                if let Some(m) = marker {
                    if m != ch {
                        return false;
                    }
                } else {
                    marker = Some(ch);
                }
                count += 1;
            }
            ' ' | '\t' => {}
            _ => return false,
        }
    }
    count >= 3
}

fn strip_n_blockquote_prefixes(mut line: &str, max_depth: usize) -> (&str, usize) {
    let mut depth = 0usize;
    while depth < max_depth {
        let bytes = line.as_bytes();
        let mut spaces = 0usize;
        while spaces < bytes.len() && spaces < 3 && bytes[spaces] == b' ' {
            spaces += 1;
        }
        if spaces < bytes.len() && bytes[spaces] == b'>' {
            let mut next = spaces + 1;
            if next < bytes.len() && bytes[next] == b' ' {
                next += 1;
            }
            line = &line[next..];
            depth += 1;
        } else {
            break;
        }
    }
    (line, depth)
}

fn strip_blockquote_prefixes(line: &str) -> (&str, usize) {
    strip_n_blockquote_prefixes(line, usize::MAX)
}

/// Return the CommonMark `(content_col, rest_after_marker_spaces)` for a bullet
/// or ordered list marker, or `None` when the line does not begin with a valid
/// list marker.
fn parse_list_marker(line: &str, indent: usize) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    if trimmed.is_empty() || is_thematic_break(trimmed) {
        return None;
    }
    let marker_len = if trimmed.starts_with(['-', '*', '+']) {
        1usize
    } else {
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if (1..=9).contains(&digits) && matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')'))
        {
            digits + 1
        } else {
            return None;
        }
    };

    let after_marker = &trimmed[marker_len..];
    if after_marker.is_empty() {
        return Some((indent + marker_len + 1, ""));
    }
    if !after_marker.starts_with([' ', '\t']) {
        return None;
    }

    let mut col = indent + marker_len;
    let mut rest_idx = 0usize;
    for (idx, ch) in after_marker.char_indices() {
        match ch {
            ' ' => {
                col += 1;
                rest_idx = idx + 1;
            }
            '\t' => {
                col += 4 - (col % 4);
                rest_idx = idx + 1;
            }
            _ => break,
        }
    }

    if after_marker[rest_idx..].is_empty() {
        Some((indent + marker_len + 1, ""))
    } else if col - (indent + marker_len) > 4 {
        Some((indent + marker_len + 1, &after_marker[1..]))
    } else {
        Some((col, &after_marker[rest_idx..]))
    }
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
    fn indented_code_block_masks_across_multiple_consecutive_lines() {
        let doc = concat!(
            "prose here\n\n",
            "    dreamvm daemon -- -mode embedded\n",
            "    -flag -- second line in block\n\n",
            "    third line after internal blank -- still code\n\n",
            "prose -- flagged\n"
        );
        assert_eq!(hits(doc), [8]);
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
    fn html_comments_are_exempt_and_cannot_toggle_code_fences() {
        assert!(hits("<!-- GENERATED by a tool. DO NOT EDIT. -->\n").is_empty());
        let fence_in_comment = "<!--\n```\n-->\nprose -- still checked\n";
        assert_eq!(hits(fence_in_comment), [4]);
        let comment_in_fence = "```html\n<!-- unclosed in code\n```\nprose -- still checked\n";
        assert_eq!(hits(comment_in_fence), [4]);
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

    #[test]
    fn rejects_non_ascii_in_prose_and_changelog_while_exempting_fenced_code() {
        let changelog = "# Changelog\n\n- em\u{2014}dash\n";
        let ch_hits = scan_bytes_for_file("CHANGELOG.md", changelog.as_bytes());
        assert_eq!(ch_hits.len(), 1);
        assert_eq!(ch_hits[0].line, 3);

        let fenced_utf8 = "Plain ASCII prose.\n\n```text\nbox \u{2500} diagram\n```\n";
        assert!(scan(fenced_utf8).is_empty());
    }

    #[test]
    fn rejects_machine_local_paths_and_file_uris_in_fences_and_prose() {
        let bad = concat!(
            "```sh\nexport PATH=/home/alice/bin\ncurl file:/tmp/out\n```\n",
            "See [spec](file:///tmp/spec.md) or ~/notes.txt.\n"
        );
        let v = scan(bad);
        assert_eq!(
            v.iter().map(|h| h.line).collect::<Vec<_>>(),
            vec![2, 3, 5, 5]
        );

        let good = "Call `file:read_file/1` with `$HOME/config` or `/tmp/scratch` and `~/.erlang.cookie`.\n";
        assert!(scan(good).is_empty());
    }

    #[test]
    fn rejects_multiline_banned_jargon_and_retired_public_idents_in_code_spans() {
        let wrapped_jargon = "Runs on the selected\n  runtime and Door\nA today.\n";
        assert_eq!(hits(wrapped_jargon), [1, 2]);

        let code_retired =
            "Use `CoreBifEnv`, `FiberExit`, `SnapshotVm`, `ServiceStart`, or `DreamVm.Grain`.\n";
        assert_eq!(hits(code_retired), [1, 1, 1, 1, 1]);

        let stewardship_doc = concat!("docs/stewardship/", "documentation.md");
        let anti_pattern =
            "Avoid `\"selected runtime\"`, `\"Door A\"`, `CoreVm`, and `CoreBifEnv`.\n";
        assert!(scan_bytes_for_file(stewardship_doc, anti_pattern.as_bytes()).is_empty());
    }

    #[test]
    fn rejects_legacy_dream_toml_and_all_dream_env_tokens_without_contributing_carveout() {
        let doc = concat!(
            "Configure `dream.toml` and `dream.local.toml`.\n",
            "```sh\nDREAM_COOKIE=secret dreamvm daemon\n```\n",
            "Canonical `dreamvm.toml`, `dreamvm.local.toml`, and `DREAMVM_COOKIE=secret` pass.\n"
        );
        assert_eq!(hits(doc), [1, 1, 3]);

        let contributing = "```sh\nDREAM_CLI_BIN=x DREAM_ACCEPTANCE_STRICT=1 cargo test\n```\n";
        let contrib_hits = scan_bytes_for_file("CONTRIBUTING.md", contributing.as_bytes());
        assert_eq!(contrib_hits.len(), 2);
    }

    #[test]
    fn narrative_docs_reject_prose_bang_and_all_caps_but_allow_alerts_and_backticks() {
        let bad = "This is fast! You must NEVER block the scheduler.\n";
        let v: Vec<usize> = scan_narrative(bad).into_iter().map(|h| h.line).collect();
        assert_eq!(v, vec![1, 1]);

        let good = "> [!NOTE]\n> Call `mfa!(\"erlang\", \"abs\", 1)` on `HONORED` flags.\n";
        assert!(scan_narrative(good).is_empty());
    }

    #[test]
    fn conformance_reports_exempt_corpus_text_but_reject_machine_local_paths() {
        let root = workspace_root().expect("workspace root");
        let elixir_rel = concat!("docs/reference/conformance/", "elixir.md");
        let real_elixir = std::fs::read(root.join(elixir_rel)).expect("elixir.md");
        assert!(
            scan_bytes_for_file(elixir_rel, &real_elixir).is_empty(),
            "docs/reference/conformance/elixir.md must pass check-doc-style"
        );

        let generated = "Elixir corpus -- baseline \u{2014} `CoreVm` and `DREAM_FOO`.\n";
        assert!(scan_bytes_for_file(elixir_rel, generated.as_bytes()).is_empty());

        let leaked_local = "Generated from /Users/alice/foo and file:///tmp/report.json.\n";
        let local_hits = scan_bytes_for_file(elixir_rel, leaked_local.as_bytes());
        assert_eq!(local_hits.len(), 2);
    }

    #[test]
    fn masks_list_item_and_blockquote_code_fences_without_swallowing_later_prose() {
        let doc = concat!(
            "- ```text\n",
            "  box \u{2500} diagram -- inside list fence\n",
            "  ```\n",
            "prose after list fence -- flagged\n\n",
            "> ```text\n",
            "> quoted \u{2500} diagram -- inside blockquote fence\n",
            "> ```\n",
            "> quoted prose -- flagged\n",
            "plain prose -- flagged\n"
        );
        assert_eq!(hits(doc), [4, 9, 10]);
    }

    #[test]
    fn exempts_table_header_rows_from_narrative_all_caps_while_checking_body_rows() {
        let table = concat!(
            "| BEFORE | AFTER |\n",
            "| --- | --- |\n",
            "| calm cell | You must NEVER block |\n"
        );
        let v: Vec<usize> = scan_narrative(table).into_iter().map(|h| h.line).collect();
        assert_eq!(v, vec![3]);
    }

    #[test]
    fn claude_and_agents_governance_docs_pass_while_keeping_ascii_dash_and_env_checks() {
        let root = workspace_root().expect("workspace root");
        let claude_bytes = std::fs::read(root.join("CLAUDE.md")).expect("CLAUDE.md");
        assert!(
            scan_bytes_for_file("CLAUDE.md", &claude_bytes).is_empty(),
            "CLAUDE.md must pass check-doc-style"
        );

        let governance =
            "Never leak `CoreBifEnv`, `CoreVm`, or selected authority into public docs.\n";
        assert!(scan_bytes_for_file("CLAUDE.md", governance.as_bytes()).is_empty());
        assert!(scan_bytes_for_file("AGENTS.md", governance.as_bytes()).is_empty());

        let still_checked = "Bad prose -- dash and `DREAM_*` in governance.\n";
        let hits_claude = scan_bytes_for_file("CLAUDE.md", still_checked.as_bytes());
        assert_eq!(hits_claude.len(), 2);
    }

    #[test]
    fn unclosed_backticks_list_continuations_top_level_cli_blocks_and_dream_glob() {
        // (a) Unclosed literal backtick must not mask banned jargon or prose dashes.
        let unclosed = "Literal ` tick before selected runtime and prose -- dash.\n";
        assert_eq!(hits(unclosed), [1, 1]);

        // (b) 4-space continuation paragraph inside a `  - ` or `10. ` list item is prose.
        let list_cont = concat!(
            "  - outer bullet\n\n",
            "    continuation paragraph -- still prose\n\n",
            "10. numbered item\n\n",
            "    numbered continuation -- also prose\n"
        );
        assert_eq!(hits(list_cont), [3, 7]);

        // (c) Top-level 4-space indented CLI block starting with `--` or `-` is code.
        let cli_block = concat!(
            "Pass arguments after the separator:\n\n",
            "    --release -- application arguments\n",
            "    -v -- verbose flag\n"
        );
        assert!(hits(cli_block).is_empty());

        // (d) Literal `DREAM_*` glob is rejected alongside concrete `DREAM_<UPPER>`.
        let glob_doc = "Export `DREAM_*` variables.\n";
        assert_eq!(hits(glob_doc), [1]);
    }

    #[test]
    fn a_repeated_ledger_path_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join(BASELINE);
        std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        std::fs::write(&ledger, "a.md # one\na.md # again\n").unwrap();
        let error = read_baseline(dir.path()).unwrap_err();
        assert!(error.contains(":2:") && error.contains("a.md"), "{error}");
    }
}
