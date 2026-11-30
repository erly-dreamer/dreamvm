//! `cargo xtask check-doc-links`: validates documentation link hygiene.
//!
//! 1. Scans tracked non-markdown sources for `docs/**.md` references that must exist.
//! 2. Validates outgoing Markdown link destinations, `#anchor` fragments,
//!    workspace-root containment, and machine-local / `file:` URI bans across
//!    `README.md`, `CONTRIBUTING.md`, `docs/**.md`, and `examples/**.md`.
//! 3. Validates reachability from `docs/README.md` to every `docs/**.md` page.
//!
//! Using `git ls-files` with `--cached --others --exclude-standard` discovers
//! tracked and unstaged files while respecting `.gitignore`. Checking `is_file()`
//! handles unstaged deletions cleanly.
//!
//! The ledger at `crates/xtask/doc-links-baseline.txt` only shrinks. Clean a
//! listed file and the check fails until its line is deleted.

use crate::workspace::workspace_root;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const BASELINE: &str = "crates/xtask/doc-links-baseline.txt";

/// One reference to a `docs/**.md` path that does not exist.
pub struct Dangling {
    pub line: usize,
    pub target: String,
}

/// One extracted Markdown link destination with its 1-based starting line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedLink {
    pub line: usize,
    pub dest: String,
}

/// Entry point for `cargo xtask check-doc-links`.
pub fn cmd_check_doc_links() -> Result<(), String> {
    let root = workspace_root()?;
    let files = source_files(&root)?;
    let baseline = read_baseline(&root)?;

    let mut offenders: BTreeMap<String, Vec<Dangling>> = BTreeMap::new();
    let mut scanned = 0usize;
    for rel in &files {
        let path = root.join(rel);
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        // A binary or non-UTF-8 file has no text to scan.
        let Some(text) = read_text(&path)? else {
            continue;
        };
        scanned += 1;
        let hits = scan(&text, &root);
        if !hits.is_empty() {
            offenders.insert(rel.clone(), hits);
        }
    }

    let mut errors: Vec<String> = Vec::new();

    for (rel, hits) in &offenders {
        if baseline.contains_key(rel) {
            continue;
        }
        for hit in hits {
            errors.push(format!(
                "{rel}:{}: `{}` does not exist",
                hit.line, hit.target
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

    // --- Markdown validation: destinations, anchors, and reachability ---
    let md_files = markdown_files(&root)?;
    let verified_count = check_markdown_docs(&root, &md_files, &mut errors)?;

    if errors.is_empty() {
        println!(
            "check-doc-links: {} source files scanned, {} ladder docs verified, {} carried in the baseline",
            scanned,
            verified_count,
            baseline.len()
        );
        return Ok(());
    }

    let mut msg = String::from(
        "check-doc-links: documentation hygiene check failed.\n\
         Fix broken references, destinations, anchors, workspace-escaping links, `file:` / local-path links, or unreachable pages.\n\n",
    );
    for e in &errors {
        msg.push_str("  - ");
        msg.push_str(e);
        msg.push('\n');
    }
    Err(msg)
}

/// Tracked and added non-markdown sources that can name a documentation path.
fn source_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "*.rs",
            "*.sh",
            "*.py",
            "*.toml",
            "*.erl",
            "*.escript",
            "*.hrl",
            "*.ex",
            "*.exs",
            "justfile",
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
        .map(str::to_string)
        .collect();
    files.retain(|rel| root.join(rel).is_file());
    files.sort();
    files.dedup();
    Ok(files)
}

/// Tracked and added markdown files across the workspace.
fn markdown_files(root: &Path) -> Result<Vec<String>, String> {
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
        .map(str::to_string)
        .collect();
    files.retain(|rel| root.join(rel).is_file());
    files.sort();
    files.dedup();
    Ok(files)
}

/// Read the shrink-only ledger of files allowed to still carry dangling refs.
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

/// The text of `path`, or `None` for a file that is not UTF-8. Any other read
/// failure is an error: an unreadable page must not read as a clean one.
fn read_text(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Ok(None),
        Err(e) => Err(format!("{}: could not read: {e}", path.display())),
    }
}

/// Report every `docs/**.md` reference in one source file that does not resolve.
pub fn scan(text: &str, root: &Path) -> Vec<Dangling> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut rest = line;
        while let Some(at) = rest.find("docs/") {
            let tail = &rest[at..];
            let end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')))
                .unwrap_or(tail.len());
            // A sentence-final period belongs to the prose, not the path.
            let candidate = tail[..end].trim_end_matches('.');
            if candidate.ends_with(".md") && !root.join(candidate).exists() {
                out.push(Dangling {
                    line: i + 1,
                    target: candidate.to_string(),
                });
            }
            rest = &tail[end.max(1)..];
        }
    }
    out
}

/// Normalize path components by resolving `.` and `..` lexically without
/// dereferencing symlinks.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                components.pop();
            }
            c => components.push(c),
        }
    }
    components.iter().collect()
}

/// Percent-decode `%XX` byte sequences in a local Markdown link path (such as
/// `%20` for spaces), preserving invalid escape sequences verbatim.
pub fn percent_decode_path(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Normalize a raw Markdown link destination (`<dest>` vs `dest "title"`),
/// unescaping CommonMark backslash-escaped ASCII punctuation (`\(`, `\)`, `\\`).
pub fn normalize_link_dest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(after_open) = trimmed.strip_prefix('<') {
        let mut inner = String::new();
        let mut chars = after_open.chars().peekable();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            if ch == '\\'
                && let Some(&next_ch) = chars.peek()
                && next_ch.is_ascii_punctuation()
            {
                inner.push(chars.next().unwrap());
                continue;
            }
            if ch == '>' {
                closed = true;
                break;
            }
            inner.push(ch);
        }
        if closed {
            let clean = inner.trim();
            return (!clean.is_empty()).then(|| clean.to_string());
        }
    }

    let mut dest = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next_ch) = chars.peek()
            && next_ch.is_ascii_punctuation()
        {
            dest.push(chars.next().unwrap());
            continue;
        }
        if ch.is_ascii_whitespace() {
            break;
        }
        dest.push(ch);
    }
    (!dest.is_empty()).then_some(dest)
}

#[cfg(test)]
fn extract_links_from_line(line: &str) -> Vec<String> {
    extract_links_from_markdown(line)
        .into_iter()
        .map(|l| l.dest)
        .collect()
}

struct MaskedDoc {
    fenced_line: Vec<bool>,
    indented_line: Vec<bool>,
    /// Masked lines where fenced blocks, indented code blocks, HTML comments,
    /// and inline code spans are replaced by spaces while preserving line count.
    visible_lines: Vec<String>,
}

#[derive(Clone, Copy)]
struct FenceState {
    tok: char,
    count: usize,
    bq_depth: usize,
    max_close_indent: usize,
}

/// Mask HTML comments, fenced code blocks (including inside list items and
/// blockquotes), CommonMark indented code blocks, and verified inline code
/// spans in one joint pass so `<!-- \n ``` \n -->` never toggles fence state,
/// unclosed backticks do not mask subsequent links, list continuation
/// paragraphs remain unmasked, and `id="..."` or `[link](...)` inside
/// code/comments are ignored.
fn mask_markdown(content: &str) -> MaskedDoc {
    let lines: Vec<&str> = content.lines().collect();
    let chars: Vec<Vec<char>> = lines.iter().map(|l| l.chars().collect()).collect();
    let n = lines.len();
    let mut fenced_line = vec![false; n];
    let mut indented_line = vec![false; n];
    let mut masked: Vec<Vec<bool>> = chars.iter().map(|r| vec![false; r.len()]).collect();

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

        if let Some(fstate) = fence {
            let (inner_line, stripped_bq) = strip_n_blockquote_prefixes(line, fstate.bq_depth);
            if stripped_bq < fstate.bq_depth {
                fence = None;
                in_paragraph = false;
            } else {
                fenced_line[i] = true;
                masked[i].fill(true);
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

        let mut start_col = 0usize;
        if in_html_comment {
            if let Some(end_col) = mask_comment_row(row, 0, &mut masked[i]) {
                in_html_comment = false;
                start_col = end_col;
            } else {
                prev_blank = false;
                continue;
            }
        }

        if let Some((end_line, end_col)) = inline_span_end {
            if i < end_line {
                masked[i].fill(true);
                prev_blank = false;
                in_paragraph = true;
                continue;
            }
            for m in masked[i].iter_mut().take(end_col) {
                *m = true;
            }
            inline_span_end = None;
            start_col = end_col;
        }

        let (after_bq, bq_depth) = strip_blockquote_prefixes(line);
        let indent = line_indent_cols(after_bq);
        let trimmed = after_bq.trim_start();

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
                    masked[i].fill(true);
                    prev_blank = true;
                    in_paragraph = false;
                    continue;
                }
                if indent >= min_indent {
                    indented_line[i] = true;
                    masked[i].fill(true);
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
                masked[i].fill(true);
                prev_blank = false;
                in_paragraph = false;
                continue;
            }

            if prev_blank && indent >= code_min_indent {
                in_indented_code = Some(code_min_indent);
                indented_line[i] = true;
                masked[i].fill(true);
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
                    masked[i].fill(true);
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

        let mut j = start_col;
        while j < row.len() {
            if row[j] == '`' {
                let ticks = (j..row.len()).take_while(|&k| row[k] == '`').count();
                if let Some((end_line, end_col)) = find_closing_backticks(
                    &lines,
                    &chars,
                    i,
                    j + ticks,
                    ticks,
                    bq_depth,
                    active_code_min_indent,
                ) {
                    if end_line == i {
                        for m in masked[i].iter_mut().take(end_col).skip(j) {
                            *m = true;
                        }
                        j = end_col;
                    } else {
                        for m in masked[i].iter_mut().skip(j) {
                            *m = true;
                        }
                        inline_span_end = Some((end_line, end_col));
                        break;
                    }
                } else {
                    j += ticks;
                }
            } else if matches_at(row, j, "<!--") {
                if let Some(end_col) = mask_comment_row(row, j, &mut masked[i]) {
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

    let visible_lines = chars
        .iter()
        .zip(&masked)
        .map(|(row, m)| {
            row.iter()
                .zip(m)
                .map(|(&c, &is_m)| if is_m { ' ' } else { c })
                .collect()
        })
        .collect();

    MaskedDoc {
        fenced_line,
        indented_line,
        visible_lines,
    }
}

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

fn mask_comment_row(row: &[char], from: usize, masked: &mut [bool]) -> Option<usize> {
    let search_from = if matches_at(row, from, "<!--") {
        for m in masked.iter_mut().take(from + 4).skip(from) {
            *m = true;
        }
        from + 4
    } else {
        from
    };
    let mut k = search_from;
    while k < row.len() {
        if matches_at(row, k, "-->") {
            for m in masked.iter_mut().take(k + 3).skip(k) {
                *m = true;
            }
            return Some(k + 3);
        }
        masked[k] = true;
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

/// Extract all reference, inline (including nested image/inline links inside
/// `[label]`), and `<file:...>` autolink destinations outside fenced blocks,
/// indented code blocks, HTML comments, and inline code spans.
pub fn extract_links_from_markdown(content: &str) -> Vec<ExtractedLink> {
    let doc = mask_markdown(content);
    let mut out = Vec::new();

    // 1. Reference link definitions `^[label]: dest` (supporting destination on
    //    the same line or the immediately following non-blank line).
    let mut i = 0;
    while i < doc.visible_lines.len() {
        if !doc.fenced_line[i] && !doc.indented_line[i] {
            let (after_bq, _) = strip_blockquote_prefixes(&doc.visible_lines[i]);
            let trimmed = after_bq.trim();
            if trimmed.starts_with('[')
                && !trimmed.contains("](")
                && let Some(idx) = trimmed.find("]:")
            {
                let rest = trimmed[idx + 2..].trim();
                if !rest.is_empty() {
                    if let Some(dest) = normalize_link_dest(rest) {
                        out.push(ExtractedLink { line: i + 1, dest });
                    }
                } else if i + 1 < doc.visible_lines.len()
                    && !doc.fenced_line[i + 1]
                    && !doc.indented_line[i + 1]
                {
                    let (next_after_bq, _) = strip_blockquote_prefixes(&doc.visible_lines[i + 1]);
                    let next_trimmed = next_after_bq.trim();
                    if let Some(dest) = normalize_link_dest(next_trimmed) {
                        out.push(ExtractedLink { line: i + 2, dest });
                        i += 2;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }

    // 2. Inline links `[label](dest "title")`, nested image/inline links inside
    //    `[label]`, and `<file:...>` autolinks across the masked stream.
    let mut stream: Vec<(usize, char)> = Vec::new();
    for (idx, line) in doc.visible_lines.iter().enumerate() {
        let line_no = idx + 1;
        if doc.fenced_line[idx] || doc.indented_line[idx] || line.trim().is_empty() {
            stream.push((line_no, '\n'));
            stream.push((line_no, '\n'));
            continue;
        }
        for ch in line.chars() {
            stream.push((line_no, ch));
        }
        stream.push((line_no, '\n'));
    }

    let mut ranges: Vec<(usize, usize)> = vec![(0, stream.len())];
    while let Some((range_start, range_end)) = ranges.pop() {
        let sub = &stream[..range_end];
        let mut k = range_start;
        while k < range_end {
            if sub[k].1 == '['
                && let Some(close_b) = find_bracket_close(sub, k + 1)
                && close_b + 1 < range_end
                && sub[close_b + 1].1 == '('
                && let Some((dest, close_p)) = parse_inline_link_dest(sub, close_b + 2)
            {
                let link_line = sub[close_b + 1].0;
                if !dest.is_empty() {
                    out.push(ExtractedLink {
                        line: link_line,
                        dest,
                    });
                }
                if k + 1 < close_b {
                    ranges.push((k + 1, close_b));
                }
                k = close_p + 1;
                continue;
            }
            if sub[k].1 == '<'
                && let Some((autolink, close_a)) = parse_file_autolink(sub, k + 1)
            {
                out.push(ExtractedLink {
                    line: sub[k].0,
                    dest: autolink,
                });
                k = close_a + 1;
                continue;
            }
            k += 1;
        }
    }

    out.sort_by_key(|l| l.line);
    out
}

fn parse_file_autolink(stream: &[(usize, char)], start: usize) -> Option<(String, usize)> {
    let mut inner = String::new();
    let mut j = start;
    while j < stream.len() {
        let ch = stream[j].1;
        if ch == '>' {
            if inner.len() > 5 && inner[..5].eq_ignore_ascii_case("file:") {
                return Some((inner, j));
            }
            return None;
        }
        if ch.is_ascii_whitespace() || ch == '<' || ch == '\n' {
            return None;
        }
        inner.push(ch);
        j += 1;
    }
    None
}

fn is_blank_break(stream: &[(usize, char)], idx: usize) -> bool {
    stream[idx].1 == '\n' && idx + 1 < stream.len() && stream[idx + 1].1 == '\n'
}

/// Parse a CommonMark inline link `( destination "optional title" )` starting
/// immediately after the opening `'('` at `start`, returning `(dest, close_paren_idx)`.
fn parse_inline_link_dest(stream: &[(usize, char)], start: usize) -> Option<(String, usize)> {
    let mut pos = start;
    while pos < stream.len() && stream[pos].1.is_ascii_whitespace() {
        if is_blank_break(stream, pos) {
            return None;
        }
        pos += 1;
    }
    if pos >= stream.len() {
        return None;
    }
    if stream[pos].1 == ')' {
        return Some((String::new(), pos));
    }

    let mut dest = String::new();
    if stream[pos].1 == '<' {
        pos += 1;
        let mut closed = false;
        while pos < stream.len() {
            let ch = stream[pos].1;
            if ch == '\n' || ch == '<' {
                return None;
            }
            if ch == '\\' && pos + 1 < stream.len() && stream[pos + 1].1.is_ascii_punctuation() {
                dest.push(stream[pos + 1].1);
                pos += 2;
                continue;
            }
            if ch == '>' {
                pos += 1;
                closed = true;
                break;
            }
            dest.push(ch);
            pos += 1;
        }
        if !closed {
            return None;
        }
        dest = dest.trim().to_string();
    } else {
        let mut paren_depth = 0usize;
        while pos < stream.len() {
            if is_blank_break(stream, pos) {
                return None;
            }
            let ch = stream[pos].1;
            if ch == '\\' && pos + 1 < stream.len() && stream[pos + 1].1.is_ascii_punctuation() {
                dest.push(stream[pos + 1].1);
                pos += 2;
                continue;
            }
            if ch.is_ascii_whitespace() {
                if paren_depth != 0 {
                    return None;
                }
                break;
            }
            if ch == '(' {
                paren_depth += 1;
                dest.push('(');
                pos += 1;
                continue;
            }
            if ch == ')' {
                if paren_depth == 0 {
                    return Some((dest, pos));
                }
                paren_depth -= 1;
                dest.push(')');
                pos += 1;
                continue;
            }
            dest.push(ch);
            pos += 1;
        }
    }

    let ws_start = pos;
    while pos < stream.len() && stream[pos].1.is_ascii_whitespace() {
        if is_blank_break(stream, pos) {
            return None;
        }
        pos += 1;
    }
    if pos >= stream.len() {
        return None;
    }
    if stream[pos].1 == ')' {
        return Some((dest, pos));
    }
    if pos == ws_start {
        return None;
    }

    // Optional link title (`"..."`, `'...'`, or `(...)`) separated by whitespace.
    let open_title = stream[pos].1;
    let close_title = match open_title {
        '"' => '"',
        '\'' => '\'',
        '(' => ')',
        _ => return None,
    };
    pos += 1;
    let mut closed_title = false;
    while pos < stream.len() {
        if is_blank_break(stream, pos) {
            return None;
        }
        let ch = stream[pos].1;
        if ch == '\\' && pos + 1 < stream.len() {
            pos += 2;
            continue;
        }
        if open_title == '(' && ch == '(' {
            return None;
        }
        if ch == close_title {
            pos += 1;
            closed_title = true;
            break;
        }
        pos += 1;
    }
    if !closed_title {
        return None;
    }

    while pos < stream.len() && stream[pos].1.is_ascii_whitespace() {
        if is_blank_break(stream, pos) {
            return None;
        }
        pos += 1;
    }
    (pos < stream.len() && stream[pos].1 == ')').then_some((dest, pos))
}

fn find_bracket_close(stream: &[(usize, char)], start: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut j = start;
    while j < stream.len() {
        if is_blank_break(stream, j) {
            return None;
        }
        match stream[j].1 {
            '\\' => {
                j += 2;
                continue;
            }
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

/// Strip markdown links `[text](url)` -> `text` from a string, supporting
/// balanced nested `[...]` in labels and optional link titles in URLs.
pub fn strip_markdown_links(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let stream: Vec<(usize, char)> = chars.iter().map(|&c| (1, c)).collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '['
            && let Some(close_b) = find_bracket_close(&stream, i + 1)
            && close_b + 1 < chars.len()
            && chars[close_b + 1] == '('
            && let Some((_dest, close_p)) = parse_inline_link_dest(&stream, close_b + 2)
        {
            let inner: String = chars[i + 1..close_b].iter().collect();
            out.push_str(&strip_markdown_links(&inner));
            i = close_p + 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Generate a GitHub-style slug for a heading.
pub fn github_slug(heading: &str) -> String {
    let text = strip_markdown_links(heading);
    let text = text.replace(['`', '*'], "");
    let text = text.to_lowercase();
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch.is_ascii_whitespace() {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// Collect all valid ATX (`#`) and Setext (`===` / `---`) heading slugs and
/// explicit HTML start-tag `id`/`name` attributes outside code blocks, HTML
/// comments, and inline code spans.
pub fn collect_anchors(content: &str) -> BTreeSet<String> {
    let doc = mask_markdown(content);
    let raw_lines: Vec<&str> = content.lines().collect();
    let mut anchors = BTreeSet::new();
    let mut slug_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut heading_slugs: BTreeSet<String> = BTreeSet::new();
    let mut para_lines: Vec<&str> = Vec::new();

    for (i, raw_line) in raw_lines.iter().enumerate() {
        if doc.fenced_line[i] || doc.indented_line[i] {
            para_lines.clear();
            continue;
        }
        let vis_line = &doc.visible_lines[i];
        if vis_line.trim().is_empty() {
            para_lines.clear();
            continue;
        }

        // Setext heading underline (`===+` or `---+` immediately following a
        // non-blank paragraph).
        if !para_lines.is_empty() && is_setext_underline(vis_line, raw_line) {
            let joined = para_lines.join(" ");
            register_heading_anchor(&joined, &mut anchors, &mut heading_slugs, &mut slug_counts);
            para_lines.clear();
            continue;
        }

        // Explicit HTML `id="..."` / `name="..."` attributes are extracted ONLY
        // from actual unmasked HTML opening tags (`<a id="...">`, `<span id="...">`,
        // `<div name="...">`, `<h1..h6 id="...">`).
        extract_html_tag_anchors(vis_line, &mut anchors);

        // ATX `#` heading text uses `raw_line` (when `#` is unmasked in `vis_line`)
        // so inline code inside headings (`## Manual `Encode` impls`) still
        // contributes to the GitHub slug.
        let vis_trimmed = vis_line.trim_start();
        let raw_trimmed = raw_line.trim_start();
        let indent = line_indent_cols(raw_line);
        let hash_count = vis_trimmed.chars().take_while(|&c| c == '#').count();
        if indent < 4 && (1..=6).contains(&hash_count) && raw_trimmed.starts_with('#') {
            let rest = &raw_trimmed[hash_count..];
            if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
                register_heading_anchor(
                    rest.trim(),
                    &mut anchors,
                    &mut heading_slugs,
                    &mut slug_counts,
                );
                para_lines.clear();
                continue;
            }
        }

        if vis_trimmed.starts_with('>')
            || vis_trimmed.starts_with('|')
            || is_thematic_break(vis_trimmed)
            || parse_list_marker(raw_line, indent).is_some()
        {
            para_lines.clear();
        } else {
            para_lines.push(raw_line.trim());
        }
    }

    anchors
}

fn is_setext_underline(vis_line: &str, raw_line: &str) -> bool {
    if line_indent_cols(raw_line) >= 4 {
        return false;
    }
    let vt = vis_line.trim();
    let rt = raw_line.trim();
    !vt.is_empty() && vt == rt && (vt.bytes().all(|b| b == b'=') || vt.bytes().all(|b| b == b'-'))
}

fn register_heading_anchor(
    raw_heading: &str,
    anchors: &mut BTreeSet<String>,
    heading_slugs: &mut BTreeSet<String>,
    slug_counts: &mut BTreeMap<String, usize>,
) {
    let mut heading = raw_heading.trim();
    if let Some(brace_start) = heading.rfind("{#")
        && heading.ends_with('}')
    {
        let custom_id = heading[brace_start + 2..heading.len() - 1].trim();
        if !custom_id.is_empty() {
            anchors.insert(custom_id.to_string());
        }
        heading = heading[..brace_start].trim();
    }
    let slug = github_slug(heading);
    if !slug.is_empty() {
        // A generated suffix can land on a slug another heading already has
        // (`a`, `a`, `a-1`), so count up to the first one no heading holds.
        // Explicit anchors do not take part: they are separate ids.
        let next = slug_counts.entry(slug.clone()).or_insert(1);
        let mut final_slug = slug.clone();
        while heading_slugs.contains(&final_slug) {
            final_slug = format!("{slug}-{next}");
            *next += 1;
        }
        heading_slugs.insert(final_slug.clone());
        anchors.insert(final_slug);
    }
}

fn extract_html_tag_anchors(vis_line: &str, anchors: &mut BTreeSet<String>) {
    let bytes = vis_line.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if i + 1 >= len || !bytes[i + 1].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let mut j = i + 2;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        if j >= len || !(bytes[j].is_ascii_whitespace() || bytes[j] == b'>' || bytes[j] == b'/') {
            i = j;
            continue;
        }

        let tag_name = &vis_line[i + 1..j];
        let mut pending_ids: Vec<&str> = Vec::new();
        let mut valid_tag = false;
        while j < len {
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= len {
                break;
            }
            if bytes[j] == b'>' {
                valid_tag = true;
                j += 1;
                break;
            }
            if bytes[j] == b'/' && j + 1 < len && bytes[j + 1] == b'>' {
                valid_tag = true;
                j += 2;
                break;
            }
            if !(bytes[j].is_ascii_alphabetic() || bytes[j] == b'_' || bytes[j] == b':') {
                break;
            }
            let attr_start = j;
            j += 1;
            while j < len
                && (bytes[j].is_ascii_alphanumeric()
                    || matches!(bytes[j], b'_' | b'.' | b':' | b'-'))
            {
                j += 1;
            }
            let attr_name = &vis_line[attr_start..j];
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && bytes[j] == b'=' {
                j += 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= len {
                    break;
                }
                let val_opt = if bytes[j] == b'"' || bytes[j] == b'\'' {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    if let Some(rel_end) = vis_line[val_start..].find(quote as char) {
                        j = val_start + rel_end + 1;
                        Some(&vis_line[val_start..val_start + rel_end])
                    } else {
                        break;
                    }
                } else {
                    let val_start = j;
                    while j < len
                        && !bytes[j].is_ascii_whitespace()
                        && !matches!(bytes[j], b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
                    {
                        j += 1;
                    }
                    (j > val_start).then_some(&vis_line[val_start..j])
                };
                let Some(val) = val_opt else {
                    break;
                };
                // `name` is a fragment target only on an anchor element.
                if (attr_name.eq_ignore_ascii_case("id")
                    || (attr_name.eq_ignore_ascii_case("name")
                        && tag_name.eq_ignore_ascii_case("a")))
                    && !val.is_empty()
                    && !val.contains(char::is_whitespace)
                {
                    pending_ids.push(val);
                }
            }
        }

        if valid_tag {
            for id_val in pending_ids {
                anchors.insert(id_val.to_string());
            }
            i = j;
        } else {
            i += 1;
        }
    }
}

fn fence_run(trimmed: &str, ch: char) -> Option<(char, usize)> {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    (count >= 3).then_some((ch, count))
}

fn is_checked_ladder_markdown(rel: &str) -> bool {
    rel == "README.md"
        || rel == "CONTRIBUTING.md"
        || rel.starts_with("docs/")
        || rel.starts_with("examples/")
}

fn is_local_user_path(dest: &str) -> bool {
    let lower = dest.to_ascii_lowercase();
    dest.starts_with("/home/")
        || dest.starts_with("/Users/")
        || dest.starts_with("~/")
        || lower.starts_with("c:\\users\\")
        || lower.starts_with("c:/users/")
}

/// Validate outgoing destinations, workspace-root containment, and `#anchor`
/// fragments across `README.md`, `CONTRIBUTING.md`, `docs/**.md`, and
/// `examples/**.md`, plus BFS reachability from `docs/README.md` across
/// `docs/**.md`.
pub fn check_markdown_docs(
    root: &Path,
    all_md_files: &[String],
    errors: &mut Vec<String>,
) -> Result<usize, String> {
    let norm_root = normalize_path(root);
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| norm_root.clone());
    let mut file_anchors: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for rel in all_md_files {
        let abs = norm_root.join(rel);
        if let Some(content) = read_text(&abs)? {
            file_anchors.insert(abs, collect_anchors(&content));
        }
    }

    let docs_list: Vec<PathBuf> = all_md_files
        .iter()
        .filter(|p| p.starts_with("docs/"))
        .map(PathBuf::from)
        .collect();

    let ladder_list: Vec<PathBuf> = all_md_files
        .iter()
        .filter(|p| is_checked_ladder_markdown(p))
        .map(PathBuf::from)
        .collect();

    let docs_set: BTreeSet<PathBuf> = docs_list.iter().cloned().collect();
    let mut doc_graph: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for doc in &docs_list {
        doc_graph.insert(doc.clone(), BTreeSet::new());
    }

    let mut scanned = 0usize;
    for rel_doc in &ladder_list {
        let abs_doc = norm_root.join(rel_doc);
        if std::fs::symlink_metadata(&abs_doc)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        let doc_dir = abs_doc.parent().unwrap_or(&norm_root);
        let Some(content) = read_text(&abs_doc)? else {
            continue;
        };
        scanned += 1;

        for ExtractedLink {
            line: line_no,
            dest,
        } in extract_links_from_markdown(&content)
        {
            let lower = dest.to_ascii_lowercase();
            if lower.starts_with("file:") {
                errors.push(format!(
                    "{}:{}: `file:` URI link `{dest}` is forbidden",
                    rel_doc.display(),
                    line_no
                ));
                continue;
            }
            if lower.starts_with("http:")
                || lower.starts_with("https:")
                || lower.starts_with("mailto:")
            {
                continue;
            }
            if is_local_user_path(&dest) {
                errors.push(format!(
                    "{}:{}: machine-local path link `{dest}` is forbidden",
                    rel_doc.display(),
                    line_no
                ));
                continue;
            }
            // Skip inline template segments such as `dir/<name>.md`.
            if dest.contains('<') || dest.contains('>') {
                continue;
            }

            let (raw_target, fragment) = match dest.split_once('#') {
                Some((t, f)) => (t, Some(f)),
                None => (dest.as_str(), None),
            };

            let decoded_target = percent_decode_path(raw_target);
            let target_path = if decoded_target.is_empty() {
                abs_doc.clone()
            } else {
                normalize_path(&doc_dir.join(&decoded_target))
            };

            if !target_path.starts_with(&norm_root) {
                errors.push(format!(
                    "{}:{}: destination `{dest}` escapes workspace root",
                    rel_doc.display(),
                    line_no
                ));
                continue;
            }

            if !target_path.exists() {
                errors.push(format!(
                    "{}:{}: destination `{dest}` does not exist",
                    rel_doc.display(),
                    line_no
                ));
            } else {
                if let Ok(canon_target) = std::fs::canonicalize(&target_path)
                    && !canon_target.starts_with(&canon_root)
                {
                    errors.push(format!(
                        "{}:{}: destination `{dest}` escapes workspace root",
                        rel_doc.display(),
                        line_no
                    ));
                    continue;
                }

                if docs_set.contains(rel_doc)
                    && let Ok(rel_target) = target_path.strip_prefix(&norm_root)
                {
                    let candidate = if target_path.is_dir() {
                        rel_target.join("README.md")
                    } else {
                        rel_target.to_path_buf()
                    };
                    if docs_set.contains(&candidate)
                        && let Some(edges) = doc_graph.get_mut(rel_doc)
                    {
                        edges.insert(candidate);
                    }
                }

                if let Some(fragment) = fragment {
                    let decoded_fragment = percent_decode_path(fragment);
                    let anchor_target = if target_path.is_dir() {
                        let dir_readme = target_path.join("README.md");
                        dir_readme.is_file().then_some(dir_readme)
                    } else if target_path.extension().and_then(|s| s.to_str()) == Some("md") {
                        Some(target_path.clone())
                    } else {
                        None
                    };

                    if let Some(md_target) = anchor_target {
                        if !file_anchors.contains_key(&md_target)
                            && let Some(text) = read_text(&md_target)?
                        {
                            file_anchors.insert(md_target.clone(), collect_anchors(&text));
                        }
                        if let Some(anchors) = file_anchors.get(&md_target)
                            && !anchors.contains(decoded_fragment.as_str())
                        {
                            let rel_target_disp = md_target
                                .strip_prefix(&norm_root)
                                .unwrap_or(&md_target)
                                .display();
                            errors.push(format!(
                                "{}:{}: heading anchor `#{fragment}` not found in `{rel_target_disp}`",
                                rel_doc.display(),
                                line_no
                            ));
                        }
                    }
                }
            }
        }
    }

    // Reachability BFS starting from docs/README.md for `docs/**.md`
    let readme_rel = PathBuf::from("docs/README.md");
    if !norm_root.join(&readme_rel).is_file() {
        errors.push("docs/README.md does not exist".to_string());
    } else {
        let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
        let mut queue: VecDeque<PathBuf> = VecDeque::new();
        visited.insert(readme_rel.clone());
        queue.push_back(readme_rel);

        while let Some(curr) = queue.pop_front() {
            if let Some(neighbors) = doc_graph.get(&curr) {
                for neighbor in neighbors {
                    if visited.insert(neighbor.clone()) {
                        queue.push_back(neighbor.clone());
                    }
                }
            }
        }

        for doc in &docs_list {
            if !visited.contains(doc) {
                errors.push(format!(
                    "{}: document unreachable from docs/README.md",
                    doc.display()
                ));
            }
        }
    }

    Ok(scanned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn missing(name: &str) -> String {
        format!("docs/{name}.md")
    }

    #[test]
    fn doc_check_sources_contain_no_dangling_docs_paths() {
        let root = workspace_root().expect("workspace root");
        for rel in [
            "crates/xtask/src/check_doc_style.rs",
            "crates/xtask/src/check_doc_links.rs",
        ] {
            let src = std::fs::read_to_string(root.join(rel)).expect(rel);
            let hits = scan(&src, &root);
            assert!(
                hits.is_empty(),
                "{rel} contains dangling docs/*.md literal(s): {:?}",
                hits.iter().map(|h| (h.line, &h.target)).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn finds_a_dangling_reference_and_ignores_a_live_one() {
        let root = workspace_root().expect("workspace root");
        let text = format!(
            "//! see {} for detail\n//! and docs/README.md which exists\n",
            missing("definitely-not-here-9f2c")
        );
        let hits = scan(&text, &root);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].target, missing("definitely-not-here-9f2c"));
    }

    #[test]
    fn reads_a_path_out_of_its_surroundings() {
        let root = workspace_root().expect("workspace root");
        let text = format!("`{}`, ({}).\n", missing("nope-a1"), missing("nope-b2"));
        let mut hits = scan(&text, &root);
        hits.sort_by(|a, b| a.target.cmp(&b.target));
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].target, missing("nope-a1"));
        assert_eq!(hits[1].target, missing("nope-b2"));
    }

    #[test]
    fn name_attributes_are_anchors_only_on_a_elements() {
        let anchors =
            collect_anchors("<a name=\"real\"></a>\n<details name=\"ghost\"></details>\n");
        assert!(anchors.contains("real"));
        assert!(!anchors.contains("ghost"));
    }

    #[test]
    fn explicit_anchors_do_not_push_headings_to_a_suffix() {
        let anchors = collect_anchors("<a name=\"a\"></a>\n\n# A\n");
        assert!(anchors.contains("a"));
        assert!(!anchors.contains("a-1"));
    }

    #[test]
    fn an_unreadable_page_is_an_error_not_a_clean_scan() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("page.md");
        std::fs::write(&page, "# T\n").unwrap();
        std::fs::set_permissions(&page, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A superuser reads through the mode, so only assert when it applies.
        if std::fs::read(&page).is_err() {
            assert!(read_text(&page).is_err());
        }
        std::fs::write(dir.path().join("bin.md"), [0xff, 0xfe]).unwrap();
        assert_eq!(read_text(&dir.path().join("bin.md")), Ok(None));
    }

    #[test]
    fn a_repeated_ledger_path_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join(BASELINE);
        std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        std::fs::write(&ledger, "a.rs # one\nb.rs # two\na.rs # again\n").unwrap();
        let error = read_baseline(dir.path()).unwrap_err();
        assert!(error.contains(":3:") && error.contains("a.rs"), "{error}");
    }

    #[test]
    fn a_sentence_final_period_does_not_hide_a_missing_page() {
        let root = workspace_root().expect("workspace root");
        let target = concat!("docs/", "no-such-page.md");
        let hits = scan(&format!("See {target}.\n"), &root);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].target, target);
    }

    #[test]
    fn a_generated_heading_suffix_never_reuses_an_existing_slug() {
        let anchors = collect_anchors("# A\n\n# A\n\n# A 1\n\n# A\n");
        for expected in ["a", "a-1", "a-1-1", "a-2"] {
            assert!(anchors.contains(expected), "{expected} in {anchors:?}");
        }
        assert_eq!(anchors.len(), 4);
    }

    #[test]
    fn ignores_a_docs_path_that_is_not_markdown() {
        let root = workspace_root().expect("workspace root");
        assert!(scan("scripts/perf-rigs/pingpong.escript\n", &root).is_empty());
    }

    #[test]
    fn extracts_inline_angle_wrapped_bare_angle_multiline_and_reference_links() {
        let line = "See [intro](intro.md), [wrapped](<./dir/page.md#sec>), [bare](<missing>), and [external](https://example.com).";
        let links = extract_links_from_line(line);
        assert_eq!(
            links,
            vec![
                "intro.md",
                "./dir/page.md#sec",
                "missing",
                "https://example.com"
            ]
        );

        let multiline = "See [wrapped\nlabel](\n  sub%20dir/target.md#sec\n) and\n\n    [indented_code](ignored.md)\n";
        let extracted = extract_links_from_markdown(multiline);
        assert_eq!(
            extracted,
            vec![ExtractedLink {
                line: 2,
                dest: "sub%20dir/target.md#sec".to_string(),
            }]
        );

        let ref_def = "[myref]: <target.md#heading>";
        let links2 = extract_links_from_line(ref_def);
        assert_eq!(links2, vec!["target.md#heading"]);
    }

    #[test]
    fn html_comment_fence_cannot_hide_subsequent_broken_links() {
        let doc = "<!--\n```\n-->\nSee [broken](nope.md).\n";
        let extracted = extract_links_from_markdown(doc);
        assert_eq!(
            extracted,
            vec![ExtractedLink {
                line: 4,
                dest: "nope.md".to_string(),
            }]
        );
    }

    #[test]
    fn ignores_links_in_single_and_double_backtick_code_spans() {
        let line = "Ignore `` `[x](nope.md)` `` and `[ignored](nope.md)`, parse [valid](yes.md).";
        let links = extract_links_from_line(line);
        assert_eq!(links, vec!["yes.md"]);
    }

    #[test]
    fn slugifies_headings_with_github_rules() {
        assert_eq!(
            github_slug("## `get_parameter/2` fidelity (OTP 29 oracle-verified)"),
            "get_parameter2-fidelity-otp-29-oracle-verified"
        );
        assert_eq!(
            github_slug("Allocation totals under `call_memory`"),
            "allocation-totals-under-call_memory"
        );
        assert_eq!(
            github_slug("5. Break / signal mode"),
            "5-break--signal-mode"
        );
    }

    #[test]
    fn collects_heading_slugs_and_explicit_html_ids_but_ignores_backticked_ids() {
        let doc = r#"
# Main Title
## Duplicate
## Duplicate
### Custom {#my-custom-anchor}
<a id="explicit-link"></a>
<a name="another-anchor"></a>
Pass `id="not-a-real-anchor"` and ``name='also-fake'`` in prose.
```
# In code fence (should be ignored)
<a id="fenced-fake"></a>
```
"#;
        let anchors = collect_anchors(doc);
        assert!(anchors.contains("main-title"));
        assert!(anchors.contains("duplicate"));
        assert!(anchors.contains("duplicate-1"));
        assert!(anchors.contains("my-custom-anchor"));
        assert!(anchors.contains("explicit-link"));
        assert!(anchors.contains("another-anchor"));
        assert!(!anchors.contains("not-a-real-anchor"));
        assert!(!anchors.contains("also-fake"));
        assert!(!anchors.contains("fenced-fake"));
        assert!(!anchors.contains("in-code-fence-should-be-ignored"));
    }

    #[test]
    fn strips_markdown_links_from_headings() {
        assert_eq!(
            strip_markdown_links("See [link 1](url1) and [link 2](url2) here"),
            "See link 1 and link 2 here"
        );
        assert_eq!(strip_markdown_links("[foo]"), "[foo]");
    }

    #[test]
    fn full_ladder_validation_catches_escape_percent20_angle_missing_and_code_id() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let outer = std::env::temp_dir().join(format!("dreamvm-doc-links-test-{stamp}"));
        let tmp = outer.join("ws");
        std::fs::create_dir_all(tmp.join("docs/my dir")).unwrap();
        std::fs::create_dir_all(tmp.join("examples/demo")).unwrap();
        // File outside workspace root to verify `..` traversal rejection even when
        // the outside path exists on disk!
        std::fs::write(outer.join("outside.md"), "# Outside\n").unwrap();

        let guide_rel = missing("guide");
        let space_rel = format!("docs/{}", "my dir/space page.md");
        let absent_rel = missing("missing");

        std::fs::write(
            tmp.join("docs/README.md"),
            "# Docs\n\nSee [Guide](guide.md#intro) and [Space](my%20dir/space%20page.md#ok).\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join(&guide_rel),
            "# Guide\n\n## Intro\n\nInline `id=\"fake-id\"` in code.\n",
        )
        .unwrap();
        std::fs::write(tmp.join(&space_rel), "# Space\n\n## Ok\n").unwrap();
        std::fs::write(
            tmp.join("README.md"),
            format!(
                "# Root\n\nBroken [m]({absent_rel}), [bare](<missing>), [escape](../outside.md), and [local](file:///tmp/x.md).\n"
            ),
        )
        .unwrap();
        std::fs::write(
            tmp.join("examples/demo/README.md"),
            format!(
                "# Demo\n\nBroken [fake](../../{guide_rel}#fake-id) and [home](/home/user/a.md).\n"
            ),
        )
        .unwrap();

        let md_files = vec![
            "README.md".to_string(),
            "docs/README.md".to_string(),
            guide_rel,
            space_rel,
            "examples/demo/README.md".to_string(),
        ];
        let mut errors = Vec::new();
        let count = check_markdown_docs(&tmp, &md_files, &mut errors).unwrap();
        let _ = std::fs::remove_dir_all(&outer);

        assert_eq!(count, 5);
        assert_eq!(errors.len(), 6, "unexpected errors: {errors:?}");
        assert!(errors.iter().any(|e| e.contains(&absent_rel)));
        assert!(
            errors
                .iter()
                .any(|e| e.contains("destination `missing` does not exist"))
        );
        assert!(errors.iter().any(|e| e.contains("escapes workspace root")));
        assert!(errors.iter().any(|e| e.contains("file:")));
        assert!(errors.iter().any(|e| e.contains("#fake-id")));
        assert!(errors.iter().any(|e| e.contains("/home/user/a.md")));
    }

    #[test]
    fn unclosed_backticks_list_continuations_and_top_level_cli_blocks_behave_per_commonmark() {
        // (a) Unclosed literal backtick must not hide a broken link on the same or next line.
        let unclosed =
            "Literal ` tick before [broken](missing.md)\nand [second](also-missing.md).\n";
        assert_eq!(
            extract_links_from_markdown(unclosed),
            vec![
                ExtractedLink {
                    line: 1,
                    dest: "missing.md".to_string(),
                },
                ExtractedLink {
                    line: 2,
                    dest: "also-missing.md".to_string(),
                },
            ]
        );

        // (b) 4-space continuation paragraph inside a `  - ` or `10. ` list item is prose.
        let list_cont = concat!(
            "  - outer item\n\n",
            "    continuation with [broken](missing.md)\n\n",
            "10. ordered item\n\n",
            "    ordered continuation with [broken2](missing2.md)\n"
        );
        assert_eq!(
            extract_links_from_markdown(list_cont),
            vec![
                ExtractedLink {
                    line: 3,
                    dest: "missing.md".to_string(),
                },
                ExtractedLink {
                    line: 7,
                    dest: "missing2.md".to_string(),
                },
            ]
        );

        // (c) Top-level 4-space indented CLI block starting with `--` is code, not a list.
        let cli_block = concat!(
            "Arguments:\n\n",
            "    --release -- [ignored](nope.md)\n",
            "    -flag [also-ignored](nope2.md)\n"
        );
        assert!(extract_links_from_markdown(cli_block).is_empty());
    }

    #[test]
    fn supports_nested_bracket_labels_escaped_and_balanced_parens_setext_and_html_tags() {
        let links = extract_links_from_line(
            "See [label [nested]](nested.md), [Read](with\\(parens\\).md), [Bal](dir(1)/p.md), and [Esc](a\\\\b.md).",
        );
        assert_eq!(
            links,
            vec!["nested.md", "with(parens).md", "dir(1)/p.md", "a\\b.md"]
        );

        let doc = concat!(
            "Setext Title\n",
            "============\n\n",
            "Setext `Sub` Section\n",
            "--------------------\n\n",
            "<span id=\"real-span\"></span>\n",
            "<h3 id='real-h3'>Heading</h3>\n",
            "Plain prose mentioning name=\"made-up\" and id=\"prose-fake\" outside tags.\n",
            "Inline code `<a id=\"code-fake\"></a>` is ignored.\n"
        );
        let anchors = collect_anchors(doc);
        assert!(anchors.contains("setext-title"));
        assert!(anchors.contains("setext-sub-section"));
        assert!(anchors.contains("real-span"));
        assert!(anchors.contains("real-h3"));
        assert!(!anchors.contains("made-up"));
        assert!(!anchors.contains("prose-fake"));
        assert!(!anchors.contains("code-fake"));
    }

    #[test]
    fn masks_list_item_and_blockquote_code_fences_without_hiding_later_links() {
        let doc = concat!(
            "- ```text\n",
            "  [ignored_in_list_fence](nope1.md)\n",
            "  ```\n",
            "See [after_list_fence](real1.md).\n\n",
            "> ```text\n",
            "> [ignored_in_bq_fence](nope2.md)\n",
            "> ```\n",
            "> See [in_bq_prose](real2.md).\n",
            "See [after_bq](real3.md).\n"
        );
        assert_eq!(
            extract_links_from_markdown(doc),
            vec![
                ExtractedLink {
                    line: 4,
                    dest: "real1.md".to_string(),
                },
                ExtractedLink {
                    line: 9,
                    dest: "real2.md".to_string(),
                },
                ExtractedLink {
                    line: 10,
                    dest: "real3.md".to_string(),
                },
            ]
        );
    }

    #[test]
    fn handles_titles_with_parens_nested_images_file_autolinks_percent_fragments_and_symlinks() {
        // 1..3: Title with unmatched `(`, nested `[![Preview](absent.png)](...)`, and `<file:...>`.
        let doc = concat!(
            "See [Broken](missing.md \"A title with (\"),\n",
            "[![Preview](absent.png)](README.md),\n",
            "and <file:///tmp/secret.md>.\n"
        );
        let mut links = extract_links_from_markdown(doc);
        links.sort_by(|a, b| (a.line, &a.dest).cmp(&(b.line, &b.dest)));
        assert_eq!(
            links,
            vec![
                ExtractedLink {
                    line: 1,
                    dest: "missing.md".to_string(),
                },
                ExtractedLink {
                    line: 2,
                    dest: "README.md".to_string(),
                },
                ExtractedLink {
                    line: 2,
                    dest: "absent.png".to_string(),
                },
                ExtractedLink {
                    line: 3,
                    dest: "file:///tmp/secret.md".to_string(),
                },
            ]
        );

        // 4..5: Percent-decoded `#check%65d` anchor lookup and symlink containment.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let outer = std::env::temp_dir().join(format!("dreamvm-doc-links-r4-{stamp}"));
        let tmp = outer.join("ws");
        std::fs::create_dir_all(tmp.join("docs")).unwrap();
        std::fs::write(outer.join("outside-secret.md"), "# Secret\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outer.join("outside-secret.md"),
            tmp.join(missing("escape-link")),
        )
        .unwrap();

        std::fs::write(
            tmp.join("docs/README.md"),
            "# Docs\n\n## Checked\n\nValid [ok](#check%65d), broken [![Preview](absent.png)](#checked), <file:///tmp/x.md>, and [sym](escape-link.md).\n",
        )
        .unwrap();

        let md_files = vec!["docs/README.md".to_string()];
        let mut errors = Vec::new();
        check_markdown_docs(&tmp, &md_files, &mut errors).unwrap();
        let _ = std::fs::remove_dir_all(&outer);

        assert!(
            !errors.iter().any(|e| e.contains("check%65d")),
            "`#check%65d` should resolve `#checked`: {errors:?}"
        );
        assert!(errors.iter().any(|e| e.contains("absent.png")));
        assert!(errors.iter().any(|e| e.contains("file:///tmp/x.md")));
        #[cfg(unix)]
        assert!(
            errors
                .iter()
                .any(|e| e.contains("escape-link.md") && e.contains("escapes workspace root")),
            "expected symlink escape error in {errors:?}"
        );
    }
}
