//! Text parser for eprof analysis output.
//!
//! Entry point: [`parse_text`]. The parsing strategy is line-oriented:
//! split on `\n`, assign 1-based line numbers, then walk the slice.
//!
//! Row-splitting strategy: whitespace-split the whole line, then
//! anchor from the right tail:
//!   last token    = `[<float>]`   (us_per_call wrapped in `[...]`)
//!   second-to-last = time_us      (integer)
//!   third-to-last  = pct or "100.00%"  (float with optional %)
//!   fourth-to-last = calls         (integer)
//!   everything before those four  = MFA token
//!
//! This tail-anchored approach handles any column width and any
//! amount of internal padding without needing column position math.

use rizer_symbols::Atom;

use crate::error::EprofError;
use crate::types::{
    EprofAnalysis, EprofMfa, EprofMode, EprofPid, EprofProcess, EprofRow, EprofTotalRow,
};

/// Parse eprof analysis text (sans-io).
pub(crate) fn parse_text(text: &str) -> Result<EprofAnalysis, EprofError> {
    // Empty input: nothing_to_analyze case. Mode undecidable; use Procs.
    if text.trim().is_empty() {
        return Ok(EprofAnalysis {
            path: None,
            mode: EprofMode::Procs,
            processes: Vec::new(),
        });
    }

    // Find the first non-blank line to determine mode.
    let first_non_blank = text
        .lines()
        .enumerate()
        .find(|(_, l)| !l.trim().is_empty())
        .map(|(_, l)| l);

    let mode = match first_non_blank {
        Some(l) if l.trim_start().starts_with("****** Process ") => EprofMode::Procs,
        Some(l) if l.trim_start().starts_with("FUNCTION") => EprofMode::Total,
        Some(l) => {
            // Line number: find it properly.
            let line_no = text
                .lines()
                .enumerate()
                .find(|(_, ln)| !ln.trim().is_empty())
                .map(|(i, _)| i + 1)
                .unwrap_or(1);
            return Err(EprofError::Malformed {
                line: line_no,
                detail: format!("expected `****** Process` or `FUNCTION` header, got: {l:?}"),
            });
        }
        None => {
            // All whitespace -- treated as empty above, but be safe.
            return Ok(EprofAnalysis {
                path: None,
                mode: EprofMode::Procs,
                processes: Vec::new(),
            });
        }
    };

    // Enumerate lines with 1-based line numbers.
    let numbered: Vec<(usize, &str)> = text.lines().enumerate().map(|(i, l)| (i + 1, l)).collect();

    match mode {
        EprofMode::Procs => parse_procs(&numbered),
        EprofMode::Total => parse_total(&numbered),
    }
}

// ---------------------------------------------------------------------------
// Procs mode
// ---------------------------------------------------------------------------

fn parse_procs(lines: &[(usize, &str)]) -> Result<EprofAnalysis, EprofError> {
    // Split into blocks at each `****** Process ` boundary.
    // The leading blank line(s) before each block are consumed by skipping
    // non-header, non-blank preamble lines.
    let mut processes = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (lineno, line) = lines[i];
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if !trimmed.starts_with("****** Process ") {
            return Err(EprofError::Malformed {
                line: lineno,
                detail: format!("expected `****** Process` header or blank line, got: {line:?}"),
            });
        }
        // Parse the process header.
        let (pid, pct) = parse_process_header(lineno, line)?;
        i += 1;

        // Collect lines for this block up to (but not including) the
        // next `****** Process` or end of file.
        let block_start = i;
        while i < lines.len() {
            let (_, bl) = lines[i];
            if bl.trim_start().starts_with("****** Process ") {
                break;
            }
            i += 1;
        }
        let block = &lines[block_start..i];
        let proc = parse_block(block, Some(pid), Some(pct))?;
        processes.push(proc);
    }

    Ok(EprofAnalysis {
        path: None,
        mode: EprofMode::Procs,
        processes,
    })
}

// ---------------------------------------------------------------------------
// Total mode
// ---------------------------------------------------------------------------

fn parse_total(lines: &[(usize, &str)]) -> Result<EprofAnalysis, EprofError> {
    // Skip leading blank lines, then parse the single block.
    let start = lines
        .iter()
        .position(|(_, l)| !l.trim().is_empty())
        .unwrap_or(0);
    let block = &lines[start..];
    let proc = parse_block(block, None, None)?;
    Ok(EprofAnalysis {
        path: None,
        mode: EprofMode::Total,
        processes: vec![proc],
    })
}

// ---------------------------------------------------------------------------
// Block parser (column header + top sep + data rows + bottom sep + total)
// ---------------------------------------------------------------------------

fn parse_block(
    lines: &[(usize, &str)],
    pid: Option<EprofPid>,
    pct_of_total: Option<f64>,
) -> Result<EprofProcess, EprofError> {
    // Skip leading blank lines inside the block.
    let mut pos = 0;
    while pos < lines.len() && lines[pos].1.trim().is_empty() {
        pos += 1;
    }

    if pos >= lines.len() {
        let lineno = lines.first().map(|(n, _)| *n).unwrap_or(1);
        return Err(EprofError::Malformed {
            line: lineno,
            detail: "block is empty; expected column header".into(),
        });
    }

    // Column header: starts with "FUNCTION".
    {
        let (lineno, line) = lines[pos];
        if !line.trim_start().starts_with("FUNCTION") {
            return Err(EprofError::Malformed {
                line: lineno,
                detail: format!("expected column header (FUNCTION), got: {line:?}"),
            });
        }
    }
    pos += 1;

    // Top separator: first non-blank character is '-'.
    if pos >= lines.len() {
        let lineno = lines[pos.saturating_sub(1)].0;
        return Err(EprofError::Malformed {
            line: lineno,
            detail: "block ended after column header; expected top separator".into(),
        });
    }
    {
        let (lineno, line) = lines[pos];
        if !line.trim_start().starts_with('-') {
            return Err(EprofError::Malformed {
                line: lineno,
                detail: format!("expected top separator (---), got: {line:?}"),
            });
        }
    }
    pos += 1;

    // Data rows, bottom separator, and Total row.
    // We collect lines until we see the bottom separator; the Total row
    // must follow immediately.
    // Edge case: filtered-empty has two consecutive separator lines.
    let mut rows = Vec::new();
    let mut found_bottom_sep = false;

    while pos < lines.len() {
        let (lineno, line) = lines[pos];
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            // Blank line after a block's content -- block is done.
            break;
        }
        if trimmed.starts_with('-') {
            // This is the bottom separator.
            found_bottom_sep = true;
            pos += 1;
            break;
        }
        // Data row.
        let row = parse_data_row(lineno, line)?;
        rows.push(row);
        pos += 1;
    }

    if !found_bottom_sep {
        let lineno = lines
            .get(pos.saturating_sub(1))
            .map(|(n, _)| *n)
            .unwrap_or(1);
        return Err(EprofError::Malformed {
            line: lineno,
            detail: "block ended without bottom separator".into(),
        });
    }

    // Skip blank lines before the Total row (shouldn't appear in practice,
    // but be defensive).
    while pos < lines.len() && lines[pos].1.trim().is_empty() {
        pos += 1;
    }

    if pos >= lines.len() {
        let lineno = lines.last().map(|(n, _)| *n).unwrap_or(1);
        return Err(EprofError::Malformed {
            line: lineno,
            detail: "block ended after bottom separator; expected Total row".into(),
        });
    }

    let total = {
        let (lineno, line) = lines[pos];
        let trimmed = line.trim_start();
        if !trimmed.starts_with("Total:") {
            return Err(EprofError::Malformed {
                line: lineno,
                detail: format!("expected `Total:` row after bottom separator, got: {line:?}"),
            });
        }
        parse_total_row(lineno, line)?
    };

    Ok(EprofProcess {
        pid,
        pct_of_total,
        rows,
        total,
    })
}

// ---------------------------------------------------------------------------
// Process header parser
// ---------------------------------------------------------------------------

/// Parse `****** Process <Pid>    -- <pct> % of profiled time *** `
fn parse_process_header(lineno: usize, line: &str) -> Result<(EprofPid, f64), EprofError> {
    // Extract the part after "****** Process ".
    let rest =
        line.trim()
            .strip_prefix("****** Process ")
            .ok_or_else(|| EprofError::Malformed {
                line: lineno,
                detail: format!("process header missing `****** Process ` prefix: {line:?}"),
            })?;

    // Split on " -- " to get pid and the rest.
    let sep = " -- ";
    let sep_pos = rest.find(sep).ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("process header missing ` -- ` separator: {line:?}"),
    })?;

    let pid_str = rest[..sep_pos].trim();
    let after_sep = rest[sep_pos + sep.len()..].trim();

    // Extract the percentage: `<pct> % of profiled time ...`
    let pct_end = after_sep.find(" %").ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("process header missing ` %` in pct part: {line:?}"),
    })?;
    let pct_str = after_sep[..pct_end].trim();

    let pid = parse_pid(lineno, pid_str)?;
    let pct: f64 = pct_str.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "pct_of_total",
        value: pct_str.to_string(),
    })?;

    Ok((pid, pct))
}

// ---------------------------------------------------------------------------
// Row parsers
// ---------------------------------------------------------------------------

/// Parse a data row using a tail-anchored strategy.
///
/// The last column is `[<float>]` (always wrapped in brackets) and may
/// contain internal spaces due to right-alignment padding within the
/// brackets (e.g. `[      0.00]`). We locate it by finding the last
/// `[` ... `]` pair in the raw line, extract the inner float, then
/// tokenise the remainder to find the four preceding columns:
///   time_us  pct  calls  MFA
fn parse_data_row(lineno: usize, line: &str) -> Result<EprofRow, EprofError> {
    // Locate the last bracketed column: find the last `]` and the
    // matching `[` before it.
    let bracket_end = line.rfind(']').ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("data row has no `[...]` column: {line:?}"),
    })?;
    let bracket_start = line[..bracket_end]
        .rfind('[')
        .ok_or_else(|| EprofError::Malformed {
            line: lineno,
            detail: format!("data row has no matching `[` for `]` in: {line:?}"),
        })?;

    let inner_float = line[bracket_start + 1..bracket_end].trim();
    let us_per_call: f64 = inner_float.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "uS/CALLS",
        value: inner_float.to_string(),
    })?;

    // Everything before the `[` is the row prefix: MFA, calls, pct, time_us.
    let prefix = line[..bracket_start].trim_end();
    let tokens: Vec<&str> = prefix.split_whitespace().collect();
    // Need at least 4 tokens: MFA + calls + pct + time_us.
    if tokens.len() < 4 {
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("data row prefix has fewer than 4 tokens: {prefix:?}"),
        });
    }

    let n = tokens.len();

    // time_us (rightmost of the prefix tokens)
    let time_tok = tokens[n - 1];
    let time_us: u64 = time_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "time_us",
        value: time_tok.to_string(),
    })?;

    // pct (no `%` sign in data rows)
    let pct_tok = tokens[n - 2];
    let pct: f64 = pct_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "pct",
        value: pct_tok.to_string(),
    })?;

    // calls
    let calls_tok = tokens[n - 3];
    let calls: u64 = calls_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "calls",
        value: calls_tok.to_string(),
    })?;

    // MFA: must be a single token (`module:function/arity` has no internal
    // whitespace in real eprof output -- see scope-doc Open questions for
    // the quoted-atom-with-space edge case).
    let mfa_parts = &tokens[..n - 3];
    if mfa_parts.len() != 1 {
        return Err(EprofError::InvalidMfa {
            line: lineno,
            value: mfa_parts.join(" "),
        });
    }
    let mfa = parse_mfa(lineno, mfa_parts[0])?;

    Ok(EprofRow {
        mfa,
        calls,
        pct,
        time_us,
        us_per_call,
    })
}

/// Parse the `Total:` row.
///
/// Shape: `Total:  <calls>  100.00%  <time_us>  [<us_per_call>]`
///
/// Uses the same bracket-extraction strategy as `parse_data_row` to
/// handle internal spaces in the `[...]` column.
fn parse_total_row(lineno: usize, line: &str) -> Result<EprofTotalRow, EprofError> {
    // Extract the bracketed us_per_call column.
    let bracket_end = line.rfind(']').ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("Total row has no `[...]` column: {line:?}"),
    })?;
    let bracket_start = line[..bracket_end]
        .rfind('[')
        .ok_or_else(|| EprofError::Malformed {
            line: lineno,
            detail: format!("Total row has no matching `[` for `]` in: {line:?}"),
        })?;

    let inner_float = line[bracket_start + 1..bracket_end].trim();
    let us_per_call: f64 = inner_float.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "Total:uS/CALLS",
        value: inner_float.to_string(),
    })?;

    // Prefix tokens: Total: <calls> 100.00% <time_us>
    let prefix = line[..bracket_start].trim_end();
    let tokens: Vec<&str> = prefix.split_whitespace().collect();
    if tokens.len() < 4 {
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("Total row prefix has fewer than 4 tokens: {prefix:?}"),
        });
    }

    let n = tokens.len();

    // time_us (rightmost prefix token)
    let time_tok = tokens[n - 1];
    let time_us: u64 = time_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "Total:time_us",
        value: time_tok.to_string(),
    })?;

    // pct -- must be "100.00%"
    let pct_tok = tokens[n - 2];
    if pct_tok != "100.00%" {
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("Total row pct slot expected `100.00%`, got: {pct_tok:?}"),
        });
    }

    // calls
    let calls_tok = tokens[n - 3];
    let calls: u64 = calls_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "Total:calls",
        value: calls_tok.to_string(),
    })?;

    // Label: everything before the three trailing tokens must be "Total:".
    let label_parts = &tokens[..n - 3];
    let label = label_parts.join("");
    if label != "Total:" {
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("Total row label expected `Total:`, got: {label:?}"),
        });
    }

    Ok(EprofTotalRow {
        calls,
        time_us,
        us_per_call,
    })
}

// ---------------------------------------------------------------------------
// Field parsers
// ---------------------------------------------------------------------------

/// Parse `module:function/arity` -> [`EprofMfa`].
///
/// Single-quoted atoms (e.g. `erl_eval:'-expr/6-fun-3-'/1`) are handled
/// by stripping one matched pair of single quotes from each side.
fn parse_mfa(lineno: usize, s: &str) -> Result<EprofMfa, EprofError> {
    // Find the colon that separates module from function/arity.
    // Module atoms: Erlang atoms are either bare (no quotes) or
    // single-quoted. We need to find the colon that comes after the
    // full module atom, handling the quoted case.
    //
    // Strategy: find the first ':' that is not inside single quotes.
    let colon_pos = find_mfa_colon(s).ok_or_else(|| EprofError::InvalidMfa {
        line: lineno,
        value: s.to_string(),
    })?;

    let module_raw = &s[..colon_pos];
    let after_colon = &s[colon_pos + 1..];

    // Find the last '/' for the arity separator.
    // The function atom itself may contain '/' (e.g. `'-expr/6-fun-3-'`),
    // so we anchor from the right while respecting quotes.
    let slash_pos = find_mfa_arity_slash(after_colon).ok_or_else(|| EprofError::InvalidMfa {
        line: lineno,
        value: s.to_string(),
    })?;

    let function_raw = &after_colon[..slash_pos];
    let arity_str = &after_colon[slash_pos + 1..];

    let arity: u32 = arity_str.parse().map_err(|_| EprofError::InvalidMfa {
        line: lineno,
        value: s.to_string(),
    })?;

    let module = atom_from_str(lineno, module_raw)?;
    let function = atom_from_str(lineno, function_raw)?;

    Ok(EprofMfa {
        module,
        function,
        arity,
    })
}

/// Find the position of the module-separating colon in an MFA string.
/// Skips colons that are inside single-quoted atoms.
fn find_mfa_colon(s: &str) -> Option<usize> {
    let mut in_quote = false;
    let mut prev_backslash = false;
    let mut byte_pos = 0usize;
    for c in s.chars() {
        let char_len = c.len_utf8();
        if in_quote {
            if c == '\'' && !prev_backslash {
                in_quote = false;
            }
            prev_backslash = c == '\\' && !prev_backslash;
        } else if c == '\'' {
            in_quote = true;
            prev_backslash = false;
        } else if c == ':' {
            return Some(byte_pos);
        }
        byte_pos += char_len;
    }
    None
}

/// Find the position of the arity-separating '/' in the function+arity
/// part of an MFA. The function atom may be quoted (containing '/')
/// so we find the LAST '/' that is not inside a quoted atom.
fn find_mfa_arity_slash(s: &str) -> Option<usize> {
    // Walk forward tracking quote state; collect positions of bare slashes.
    let mut in_quote = false;
    let mut prev_backslash = false;
    let mut last_bare_slash: Option<usize> = None;
    let mut byte_pos = 0usize;
    for c in s.chars() {
        let char_len = c.len_utf8();
        if in_quote {
            if c == '\'' && !prev_backslash {
                in_quote = false;
            }
            prev_backslash = c == '\\' && !prev_backslash;
        } else if c == '\'' {
            in_quote = true;
            prev_backslash = false;
        } else if c == '/' {
            last_bare_slash = Some(byte_pos);
        }
        byte_pos += char_len;
    }
    last_bare_slash
}

/// Convert a raw atom string (possibly single-quoted) to an [`Atom`].
///
/// When the string is wrapped in single quotes (as produced by OTP's `~w`
/// and `~tw` format specifiers for atoms that require quoting), the outer
/// quotes are stripped and the standard Erlang backslash escape sequences
/// inside the quoted form are decoded:
///
/// | Escape   | Character |
/// |----------|-----------|
/// | `\'`     | `'`       |
/// | `\\`     | `\`       |
/// | `\n`     | LF        |
/// | `\r`     | CR        |
/// | `\t`     | HT        |
/// | `\v`     | VT        |
/// | `\b`     | BS        |
/// | `\f`     | FF        |
/// | `\e`     | ESC       |
/// | `\d`     | DEL       |
/// | `\NNN`   | octal     |
/// | `\xHH`   | one byte 0..=255 (two hex digits)                |
/// | `\x{H..}`| Unicode scalar (one or more hex digits, braces)  |
///
/// `~w`'s `unicode_as_latin1` emitter (lib/stdlib/src/io_lib.erl:1175-1178)
/// writes codepoints `>= $\377` as `\x{HEX}`; module atoms in eprof's
/// `~w:~tw/~w` format string (lib/tools/src/eprof.erl:779) route through
/// `~w`, so a Unicode module atom shows up here as `\x{HEX}` escapes,
/// not as raw UTF-8 bytes. The `\xHH` two-digit form (lib/stdlib/src/
/// erl_scan.erl:1735-1747) is accepted for completeness with the
/// scanner's canonical set even though io_lib does not emit it for
/// atoms.
///
/// Reference: OTP `io_lib.erl` `string_char/4` and `needs_escape/2`.
fn atom_from_str(lineno: usize, raw: &str) -> Result<Atom, EprofError> {
    let name = if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        let inner = &raw[1..raw.len() - 1];
        unescape_atom(inner).map_err(|_| EprofError::InvalidMfa {
            line: lineno,
            value: raw.to_string(),
        })?
    } else {
        raw.to_string()
    };
    Atom::from_utf8(name.as_bytes()).map_err(|_| EprofError::InvalidMfa {
        line: lineno,
        value: raw.to_string(),
    })
}

/// Decode Erlang backslash escape sequences inside a single-quoted atom body
/// (the content between the outer `'` delimiters, after they have been
/// stripped by the caller).
///
/// The canonical escape set is the one OTP's scanner accepts
/// (`lib/stdlib/src/erl_scan.erl:1735-1747`). Sequences outside that set
/// (a backslash followed by a non-escape character such as `\g`) pass
/// through as-is; the io_lib emitter never produces these, so a stray
/// backslash either means user-quoted source the eprof output is echoing
/// verbatim or surfaces as a later `Atom::from_utf8` error if the result
/// is not valid UTF-8.
///
/// `\x{HEX}` and `\xHH` escapes that *are* malformed (non-hex digit,
/// missing `}`, or a value outside the Unicode scalar range) surface
/// `Err(())` here so the caller can produce a typed `InvalidMfa` error.
/// io_lib guarantees well-formed `\x{HEX}` output for `~w`, so malformed
/// hex escapes indicate real corruption, not an alternative encoding to
/// pass through.
fn unescape_atom(s: &str) -> Result<String, ()> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\'') => out.push('\''),
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('v') => out.push('\x0B'),
            Some('b') => out.push('\x08'),
            Some('f') => out.push('\x0C'),
            Some('e') => out.push('\x1B'),
            Some('d') => out.push('\x7F'),
            // Hex: `\x{HEX}` (one or more hex digits, brace-delimited)
            // or `\xHH` (exactly two hex digits).
            Some('x') => out.push(decode_hex_escape(&mut chars)?),
            // Octal: \NNN (one to three octal digits, 0-7).
            Some(d1) if d1.is_ascii_digit() && d1 <= '7' => {
                let mut val = d1 as u32 - '0' as u32;
                for _ in 0..2 {
                    let remaining = chars.as_str();
                    match remaining.chars().next() {
                        Some(d) if d.is_ascii_digit() && d <= '7' => {
                            val = val * 8 + (d as u32 - '0' as u32);
                            chars.next();
                        }
                        _ => break,
                    }
                }
                out.push(char::from_u32(val).unwrap_or('\u{FFFD}'));
            }
            // Unknown escape: pass through as-is (backslash + char).
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            // Trailing backslash with no following char: pass through.
            None => out.push('\\'),
        }
    }
    Ok(out)
}

/// Decode the body of a `\x` escape after the `\x` prefix has been
/// consumed. Accepts both the braced (`{HEX}`, one or more hex digits,
/// any value in the Unicode scalar range) and bare (`HH`, exactly two
/// hex digits, byte 0..=255) forms per `lib/stdlib/src/erl_scan.erl
/// :1735-1747`. Returns `Err(())` on a malformed body so the caller
/// can surface a typed error rather than fabricate output.
fn decode_hex_escape(chars: &mut std::str::Chars<'_>) -> Result<char, ()> {
    match chars.next() {
        Some('{') => {
            let mut val: u32 = 0;
            let mut digits = 0u32;
            loop {
                match chars.next() {
                    Some('}') if digits > 0 => return char::from_u32(val).ok_or(()),
                    Some(d) if d.is_ascii_hexdigit() => {
                        // Guard against overflow before shifting.
                        if digits >= 8 && val > 0 {
                            return Err(());
                        }
                        val = val
                            .checked_mul(16)
                            .and_then(|v| v.checked_add(d.to_digit(16).unwrap()))
                            .ok_or(())?;
                        digits += 1;
                        if val > 0x10FFFF {
                            return Err(());
                        }
                    }
                    _ => return Err(()),
                }
            }
        }
        Some(d1) if d1.is_ascii_hexdigit() => {
            let d2 = chars.next().ok_or(())?;
            if !d2.is_ascii_hexdigit() {
                return Err(());
            }
            // Two-digit form fits in a byte, always a valid scalar.
            let val = d1.to_digit(16).unwrap() * 16 + d2.to_digit(16).unwrap();
            Ok(char::from_u32(val).unwrap())
        }
        _ => Err(()),
    }
}

/// Parse a pid string of the form `<N.N.N>`.
fn parse_pid(lineno: usize, s: &str) -> Result<EprofPid, EprofError> {
    let inner = s
        .strip_prefix('<')
        .and_then(|r| r.strip_suffix('>'))
        .ok_or_else(|| EprofError::InvalidPid {
            line: lineno,
            value: s.to_string(),
        })?;
    let mut parts = inner.splitn(3, '.');
    let node_index: u32 = parts
        .next()
        .ok_or_else(|| EprofError::InvalidPid {
            line: lineno,
            value: s.to_string(),
        })?
        .parse()
        .map_err(|_| EprofError::InvalidPid {
            line: lineno,
            value: s.to_string(),
        })?;
    let id: u32 = parts
        .next()
        .ok_or_else(|| EprofError::InvalidPid {
            line: lineno,
            value: s.to_string(),
        })?
        .parse()
        .map_err(|_| EprofError::InvalidPid {
            line: lineno,
            value: s.to_string(),
        })?;
    let serial: u32 = parts
        .next()
        .ok_or_else(|| EprofError::InvalidPid {
            line: lineno,
            value: s.to_string(),
        })?
        .parse()
        .map_err(|_| EprofError::InvalidPid {
            line: lineno,
            value: s.to_string(),
        })?;
    Ok(EprofPid {
        node_index,
        id,
        serial,
    })
}
