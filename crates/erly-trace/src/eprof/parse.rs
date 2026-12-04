//! Text parser for eprof analysis output.
//!
//! Entry point: [`parse_text`]. The parsing strategy is line-oriented:
//! split on `\n`, assign 1-based line numbers, then stream the lines.
//!
//! Row-splitting strategy: peel fixed columns from the right tail
//! without collecting intermediate tokens:
//!   last token     = `[<float>]`   (us_per_call wrapped in `[...]`)
//!   second-to-last = time_us      (integer)
//!   third-to-last  = pct          (data rows: a bare float, no `%`
//!                                  sign; the Total row: the literal
//!                                  `100.00%`)
//!   fourth-to-last = calls        (integer)
//!   everything before those four  = MFA column
//!
//! This tail-anchored approach handles any column width and any
//! amount of internal padding without needing column position math.
//! The MFA column itself may span whitespace: io_lib prints atoms
//! that need quoting in single quotes and preserves their content
//! (`'my func':'f x'/0` is stock output), so validation happens at
//! the atom boundaries, not at whitespace tokens.

use erly_symbols::{Atom, Mfa};

use crate::eprof::error::EprofError;
use crate::eprof::types::{
    EprofAnalysis, EprofMode, EprofPid, EprofProcess, EprofRow, EprofTotalRow,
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

    // Find the first non-blank line (with its 1-based number) to
    // determine mode; the number doubles as the diagnostic location for
    // an unrecognised header and as the block context for Total mode.
    let first_non_blank = text
        .lines()
        .enumerate()
        .find(|(_, l)| !l.trim().is_empty());

    let mode = match &first_non_blank {
        Some((_, l)) if l.trim_start().starts_with("****** Process ") => EprofMode::Procs,
        Some((_, l)) if l.trim_start().starts_with("FUNCTION") => EprofMode::Total,
        Some((i, l)) => {
            return Err(EprofError::Malformed {
                line: i + 1,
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

    let numbered = text.lines().enumerate().map(|(i, line)| (i + 1, line));

    match mode {
        EprofMode::Procs => parse_procs(numbered),
        EprofMode::Total => parse_total(numbered, first_non_blank.map_or(1, |(i, _)| i + 1)),
    }
}

// ---------------------------------------------------------------------------
// Procs mode
// ---------------------------------------------------------------------------

fn parse_procs<'a>(
    lines: impl Iterator<Item = (usize, &'a str)>,
) -> Result<EprofAnalysis, EprofError> {
    let mut processes = Vec::new();
    let mut lines = lines.peekable();
    while let Some(&(lineno, line)) = lines.peek() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            lines.next();
            continue;
        }
        if !trimmed.starts_with("****** Process ") {
            return Err(EprofError::Malformed {
                line: lineno,
                detail: format!("expected `****** Process` header or blank line, got: {line:?}"),
            });
        }
        let (pid, pct) = parse_process_header(lineno, line)?;
        lines.next();
        let proc = parse_block(&mut lines, Some(pid), Some(pct), lineno)?;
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

fn parse_total<'a>(
    lines: impl Iterator<Item = (usize, &'a str)>,
    first_lineno: usize,
) -> Result<EprofAnalysis, EprofError> {
    let mut lines = lines.peekable();
    let proc = parse_block(&mut lines, None, None, first_lineno)?;

    // A stock `eprof:analyze(total)` report ends at the Total row
    // (eprof.erl analyze/4 writes only the block); a later nonblank line
    // means the input is not the single report this parser decodes.
    while let Some(&(lineno, line)) = lines.peek() {
        if line.trim().is_empty() {
            lines.next();
            continue;
        }
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("unexpected content after the Total row: {line:?}"),
        });
    }

    Ok(EprofAnalysis {
        path: None,
        mode: EprofMode::Total,
        processes: vec![proc],
    })
}

// ---------------------------------------------------------------------------
// Block parser (column header + top sep + data rows + bottom sep + total)
// ---------------------------------------------------------------------------

/// Parse one block: column header + top sep + data rows + bottom sep
/// + total row.
///
/// `context_lineno` is the line the empty-block diagnostic points at
/// when input ends before a column header: the enclosing process
/// header in Procs mode, or the report's first line in Total mode.
fn parse_block<'a, I>(
    lines: &mut std::iter::Peekable<I>,
    pid: Option<EprofPid>,
    pct_of_total: Option<f64>,
    context_lineno: usize,
) -> Result<EprofProcess, EprofError>
where
    I: Iterator<Item = (usize, &'a str)>,
{
    // Skip leading blank lines inside the block.
    while matches!(lines.peek(), Some((_, line)) if line.trim().is_empty()) {
        lines.next();
    }

    let (header_lineno, header) = lines.next().ok_or_else(|| EprofError::Malformed {
        line: context_lineno,
        detail: "block is empty; expected column header".into(),
    })?;
    if !header.trim_start().starts_with("FUNCTION") {
        return Err(EprofError::Malformed {
            line: header_lineno,
            detail: format!("expected column header (FUNCTION), got: {header:?}"),
        });
    }
    // OTP writes the fixed column labels with producer-dependent widths
    // (eprof.erl print_bp_mfa/4): "FUNCTION" left-aligned, padded to the
    // MFA column width, the other labels right-justified into the data
    // columns. Verify the label sequence without pinning widths.
    for label in ["CALLS", "%", "TIME", "uS / CALLS"] {
        if !header.contains(label) {
            return Err(EprofError::Malformed {
                line: header_lineno,
                detail: format!("column header is missing the `{label}` label: {header:?}"),
            });
        }
    }

    let (separator_lineno, separator) = lines.next().ok_or_else(|| EprofError::Malformed {
        line: header_lineno,
        detail: "block ended after column header; expected top separator".into(),
    })?;
    if !is_separator_line(separator) {
        return Err(EprofError::Malformed {
            line: separator_lineno,
            detail: format!("expected top separator (---), got: {separator:?}"),
        });
    }

    let mut rows = Vec::new();
    let mut bottom_separator_line = None;
    let mut last_line = separator_lineno;

    while let Some(&(lineno, line)) = lines.peek() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with('-') {
            if !is_separator_line(line) {
                return Err(EprofError::Malformed {
                    line: lineno,
                    detail: format!("expected bottom separator (---), got: {line:?}"),
                });
            }
            bottom_separator_line = Some(lineno);
            lines.next();
            break;
        }
        rows.push(parse_data_row(lineno, line)?);
        last_line = lineno;
        lines.next();
    }

    let Some(bottom_separator_line) = bottom_separator_line else {
        return Err(EprofError::Malformed {
            line: last_line,
            detail: "block ended without bottom separator".into(),
        });
    };

    while matches!(lines.peek(), Some((_, line)) if line.trim().is_empty()) {
        lines.next();
    }

    let (total_lineno, total_line) = lines.next().ok_or_else(|| EprofError::Malformed {
        line: bottom_separator_line,
        detail: "block ended after bottom separator; expected Total row".into(),
    })?;
    if !total_line.trim_start().starts_with("Total:") {
        return Err(EprofError::Malformed {
            line: total_lineno,
            detail: format!("expected `Total:` row after bottom separator, got: {total_line:?}"),
        });
    }
    let total = parse_total_row(total_lineno, total_line)?;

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
///
/// OTP writes the fixed phrase after the percentage
/// (eprof.erl analyze/4: `"~n****** Process ~w    -- ~s % of profiled
/// time *** ~n"`); only the pid and the `~.2f` percentage vary.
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

    // The remainder after `%` is OTP's fixed closing phrase.
    if after_sep[pct_end..].trim() != "% of profiled time ***" {
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("process header does not end with `% of profiled time ***`: {line:?}"),
        });
    }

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

/// A separator row as OTP writes it (eprof.erl print_bp_mfa/4): dash-runs
/// per column joined by two spaces, the last column bracketed
/// (`--------  -----  -------  ----  [----------]`). Column widths depend
/// on the data, so only the character set is checked.
fn is_separator_line(line: &str) -> bool {
    line.trim()
        .chars()
        .all(|c| c == '-' || c == '[' || c == ']' || c == ' ')
        && line.trim().contains('-')
}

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

    // Stock rows end the final bracketed column before the newline
    // (eprof.erl format/2); only padding may follow.
    if !line[bracket_end + 1..].trim().is_empty() {
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("data row has content after the final `]`: {line:?}"),
        });
    }

    let inner_float = line[bracket_start + 1..bracket_end].trim();
    let us_per_call: f64 = inner_float.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "uS/CALLS",
        value: inner_float.to_string(),
    })?;

    // Everything before the `[` is the row prefix: MFA, calls, pct, time_us.
    let prefix = line[..bracket_start].trim_end();
    let (prefix, time_tok) = take_last_token(prefix).ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("data row prefix has fewer than 4 tokens: {prefix:?}"),
    })?;
    let (prefix, pct_tok) = take_last_token(prefix).ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("data row prefix has fewer than 4 tokens: {prefix:?}"),
    })?;
    // The MFA column may span several whitespace tokens: io_lib prints
    // atoms that need quoting in single quotes and preserves their
    // content, so `'my func':'f x'/0` is stock output. parse_mfa and the
    // atom boundaries below validate the rest (a bare atom never
    // contains whitespace, so the numeric tail always peels correctly).
    let (mfa_text, calls_tok) = take_last_token(prefix).ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("data row prefix has fewer than 4 tokens: {prefix:?}"),
    })?;

    // time_us (rightmost of the prefix tokens)
    let time_us: u64 = time_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "time_us",
        value: time_tok.to_string(),
    })?;

    // pct (no `%` sign in data rows)
    let pct: f64 = pct_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "pct",
        value: pct_tok.to_string(),
    })?;

    // calls
    let calls: u64 = calls_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "calls",
        value: calls_tok.to_string(),
    })?;

    let mfa = parse_mfa(lineno, mfa_text)?;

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

    // Stock rows end the final bracketed column before the newline
    // (eprof.erl format/2); only padding may follow.
    if !line[bracket_end + 1..].trim().is_empty() {
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("Total row has content after the final `]`: {line:?}"),
        });
    }

    // Prefix tokens: Total: <calls> 100.00% <time_us>
    let prefix = line[..bracket_start].trim_end();
    let (prefix, time_tok) = take_last_token(prefix).ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("Total row prefix has fewer than 4 tokens: {prefix:?}"),
    })?;
    let (prefix, pct_tok) = take_last_token(prefix).ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("Total row prefix has fewer than 4 tokens: {prefix:?}"),
    })?;
    let (label, calls_tok) = take_last_token(prefix).ok_or_else(|| EprofError::Malformed {
        line: lineno,
        detail: format!("Total row prefix has fewer than 4 tokens: {prefix:?}"),
    })?;

    // time_us (rightmost prefix token)
    let time_us: u64 = time_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "Total:time_us",
        value: time_tok.to_string(),
    })?;

    // pct -- must be "100.00%"
    if pct_tok != "100.00%" {
        return Err(EprofError::Malformed {
            line: lineno,
            detail: format!("Total row pct slot expected `100.00%`, got: {pct_tok:?}"),
        });
    }

    // calls
    let calls: u64 = calls_tok.parse().map_err(|_| EprofError::InvalidNumber {
        line: lineno,
        column: "Total:calls",
        value: calls_tok.to_string(),
    })?;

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

fn take_last_token(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let Some((split, whitespace)) = trimmed
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
    else {
        return Some(("", trimmed));
    };
    let token_start = split + whitespace.len_utf8();
    Some((trimmed[..split].trim_end(), &trimmed[token_start..]))
}

// ---------------------------------------------------------------------------
// Field parsers
// ---------------------------------------------------------------------------

/// Parse `module:function/arity` -> [`Mfa`].
///
/// Single-quoted atoms (e.g. `erl_eval:'-expr/6-fun-3-'/1`) are handled
/// by stripping one matched pair of single quotes from each side.
fn parse_mfa(lineno: usize, s: &str) -> Result<Mfa, EprofError> {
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

    Ok(Mfa {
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
/// `~w`'s `unicode_as_latin1` emitter writes the Latin-1 range (160
/// through 255) verbatim and codepoints above 255 as `\x{HEX}`
/// (lib/stdlib/src/io_lib.erl:1178-1181); module atoms in eprof's
/// `~w:~tw/~w` format string (lib/tools/src/eprof.erl:779) route through
/// `~w`, so a Unicode module atom shows up here as `\x{HEX}` escapes,
/// not as raw UTF-8 bytes. The `\xHH` two-digit form (lib/stdlib/src/
/// erl_scan.erl:1740-1743) is accepted for completeness with the
/// scanner's canonical set even though io_lib does not emit it for
/// atoms.
///
/// Reference: OTP `io_lib.erl` `string_char/4` and `needs_escape/2`.
fn atom_from_str(lineno: usize, raw: &str) -> Result<Atom, EprofError> {
    let invalid = || EprofError::InvalidMfa {
        line: lineno,
        value: raw.to_string(),
    };
    if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        let inner = &raw[1..raw.len() - 1];
        let unescaped = unescape_atom(inner).map_err(|_| invalid())?;
        Atom::from_utf8(unescaped.as_bytes()).map_err(|_| invalid())
    } else {
        // io_lib prints atoms that need quoting in single quotes and
        // preserves their content (io_lib.erl needs_escape/2), so a bare
        // atom in report text never contains whitespace. Quoted atoms
        // may; their quotes delimit the token.
        if raw.chars().any(char::is_whitespace) {
            return Err(invalid());
        }
        Atom::from_utf8(raw.as_bytes()).map_err(|_| invalid())
    }
}

/// Decode Erlang backslash escape sequences inside a single-quoted atom body
/// (the content between the outer `'` delimiters, after they have been
/// stripped by the caller).
///
/// The escape set decoded here is the subset OTP's io_lib atom printer
/// emits (`lib/stdlib/src/io_lib.erl` `string_char/4`, lines 1170-1194)
/// plus the scanner's octal and `\x` forms (`lib/stdlib/src/erl_scan.erl`
/// `scan_escape/2`). The scanner additionally accepts `\s`, `\^X`, and
/// escaped-generic-character sequences that the printer never produces
/// for atom text; sequences outside the decoded set (a backslash
/// followed by a non-escape character such as `\g`) pass through as-is.
/// The io_lib emitter never produces these either, so a stray
/// backslash means user-quoted source the eprof output is echoing
/// verbatim.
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
                // The value is at most 0o777 (three octal digits), which
                // is always a valid Unicode scalar.
                out.push(char::from_u32(val).expect("octal escape fits a char"));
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
/// hex digits, byte 0..=255) forms per `lib/stdlib/src/erl_scan.erl`
/// `scan_escape/2` (the `\x{...}` arm and the two-hex-digit arm).
/// Returns `Err(())` on a malformed body so the caller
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
                        // Value-based validation like OTP's scanner
                        // (erl_scan.erl scan_hex_end: collect every
                        // hex digit, then check the resulting integer
                        // is a valid scalar). Leading zeros never
                        // change the value, and the checked arithmetic
                        // catches genuine overflow on any spelling.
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
