//! Shared CommonMark block/inline masking for `check-doc-links` and `check-doc-style`.
//!
//! Tracks fenced code blocks (including inside list items and blockquotes),
//! CommonMark 4-space/tab indented code blocks, HTML comments (`<!-- ... -->`),
//! and verified multi-line inline backtick spans in one joint pass so:
//!
//! - an HTML comment containing ```` ``` ```` cannot toggle fence state;
//! - an unclosed `<!--` inside a fenced block cannot hide later prose;
//! - unclosed backticks do not mask subsequent text;
//! - blockquote and list-item code fences open and close cleanly; and
//! - list continuation paragraphs are distinguished from indented code blocks.

/// Per-line and per-character masks computed in one CommonMark pass.
pub(crate) struct MarkdownMasks {
    /// True on lines inside a fenced code block (including its opener/closer).
    pub(crate) fenced_line: Vec<bool>,
    /// True on lines inside a 4-space / tab indented code block.
    pub(crate) indented_line: Vec<bool>,
    /// Masks HTML comments (`<!-- ... -->`) outside code blocks and inline code spans.
    pub(crate) comment_masked: Vec<Vec<bool>>,
    /// Masks fenced blocks, indented code blocks, HTML comments, and verified
    /// inline code spans.
    pub(crate) masked: Vec<Vec<bool>>,
}

#[derive(Clone, Copy)]
struct FenceState {
    tok: char,
    count: usize,
    bq_depth: usize,
    max_close_indent: usize,
}

/// Build joint `(fence, indented, list_stack, html_comment, inline_code)` masks
/// for `lines` and their pre-split `chars`.
pub(crate) fn mask_lines(lines: &[&str], chars: &[Vec<char>]) -> MarkdownMasks {
    let n = lines.len();
    let mut fenced_line = vec![false; n];
    let mut indented_line = vec![false; n];
    let mut comment_masked: Vec<Vec<bool>> = chars.iter().map(|r| vec![false; r.len()]).collect();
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

        // 2. Inside a multi-line HTML comment: consume characters until `-->`
        //    before considering any fence opener on later lines.
        let mut start_col = 0usize;
        if in_html_comment {
            if let Some(end_col) =
                mask_comment_until_close(row, 0, &mut comment_masked[i], &mut masked[i])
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

        // 4. Line-start block checks apply only when line `i` was not mid-comment
        //    or mid-inline-span at column 0.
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
                    // Unclosed backtick run: leave literal backticks and
                    // subsequent paragraph text unmasked.
                    j += ticks;
                }
            } else if matches_at(row, j, "<!--") {
                if let Some(end_col) =
                    mask_comment_until_close(row, j, &mut comment_masked[i], &mut masked[i])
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

    MarkdownMasks {
        fenced_line,
        indented_line,
        comment_masked,
        masked,
    }
}

/// Replace masked characters with ASCII spaces while preserving line structure.
pub(crate) fn visible_lines(chars: &[Vec<char>], masked: &[Vec<bool>]) -> Vec<String> {
    chars
        .iter()
        .zip(masked)
        .map(|(row, m)| {
            row.iter()
                .zip(m)
                .map(|(&c, &is_m)| if is_m { ' ' } else { c })
                .collect()
        })
        .collect()
}

/// Strip leading CommonMark blockquote markers (`>` with up to 3 leading spaces
/// and one optional space after `>`), returning `(remaining_line, depth)`.
pub(crate) fn strip_blockquote_prefixes(line: &str) -> (&str, usize) {
    strip_n_blockquote_prefixes(line, usize::MAX)
}

/// Match `literal` at character offset `idx` in `row`.
fn matches_at(row: &[char], idx: usize, literal: &str) -> bool {
    literal
        .chars()
        .enumerate()
        .all(|(off, ch)| row.get(idx + off) == Some(&ch))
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

fn mask_comment_until_close(
    row: &[char],
    from: usize,
    comment_masked: &mut [bool],
    masked: &mut [bool],
) -> Option<usize> {
    let search_from = if matches_at(row, from, "<!--") {
        for k in from..from + 4 {
            comment_masked[k] = true;
            masked[k] = true;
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
                masked[idx] = true;
            }
            return Some(k + 3);
        }
        comment_masked[k] = true;
        masked[k] = true;
        k += 1;
    }
    None
}

fn fence_run(trimmed: &str, ch: char) -> Option<(char, usize)> {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    (count >= 3).then_some((ch, count))
}

pub(crate) fn line_indent_cols(line: &str) -> usize {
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

pub(crate) fn is_thematic_break(trimmed: &str) -> bool {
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

/// Return the CommonMark `(content_col, rest_after_marker_spaces)` for a bullet
/// or ordered list marker, or `None` when the line does not begin with a valid
/// list marker.
pub(crate) fn parse_list_marker(line: &str, indent: usize) -> Option<(usize, &str)> {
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
