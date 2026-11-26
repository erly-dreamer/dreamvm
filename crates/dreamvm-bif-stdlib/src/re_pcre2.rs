//! Opt-in libpcre2 backend for the `re` module (`c-pcre2` feature, default OFF).
//!
//! OTP's `re` is libpcre2, so a pattern routed here matches byte for byte what
//! OTP does: it is the very same engine. This backend exists to close the
//! genuinely C-only tail that the pure-Rust `fancy-regex` default cannot match:
//!
//! - `{newline, cr}` / `{newline, any}` - no CR-only or Unicode-line-sep mode in
//!   `fancy-regex` (typed `notsup` on the default path).
//! - strict `{newline, crlf}` - `fancy-regex` only approximates it.
//! - `\X` (extended grapheme clusters, UAX #29).
//! - whole-pattern recursion `(?R)` / `(?0)`, subroutine calls `(?1)`/`(?&name)`,
//!   and `(?(DEFINE)...)` subpattern definitions.
//!
//! The default (`fancy-regex`) path stays the fast, oracle-verified engine for
//! everything it accepts (which is already byte-identical to OTP); only the tail
//! above is routed here (see `super::compile_engine`). This module is therefore
//! additive: it does not touch the default path's behaviour.
//!
//! ## Why raw bytes (not the fancy path's decoded-`str` + remap)
//!
//! OTP runs PCRE2 directly on the subject binary. This backend does the same:
//! it feeds the raw flattened subject bytes to `pcre2::bytes::Regex`, so reported
//! offsets are already byte offsets into the original binary (OTP `index`
//! semantics), with no latin1 remap or UTF-8 offset translation. Under `unicode`
//! the subject is validated UTF-8 upstream (the selected input scanner) and PCRE2_UTF is
//! set, so `.` and offsets are codepoint/byte-accurate exactly as OTP. Non-`unicode`
//! runs byte-oriented (PCRE2 without UTF), which is OTP's non-unicode byte mode.
//!
//! ## Pattern preparation
//!
//! PCRE2 natively understands the constructs `fancy-regex` needed rewrites for
//! (`\Q...\E`, `\g{name}`, a literal `[` inside a class, `extended`, `$`/`\Z`
//! end-anchors, `\R`), so those rewrites are not applied here. The pattern is
//! passed through with only: leading newline/BSR control verbs (`(*CR)` etc.),
//! `(?U)` for `ungreedy` and the `no_auto_capture` group demotion. A native
//! candidate-start assertion anchors top-level matches at the requested offset.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;

use super::selected::{Capture, RunResult, WorkerFailure};
use pcre2::bytes::{Regex, RegexBuilder};

use super::{
    BsrMode, CaptureKey, CaptureSpec, CompileFlags, NewlineConvention, RegexError, RunOptions,
    rewrite_no_auto_capture,
};

/// A compiled PCRE2 program carried by an `re` MP's magic ref (the `Pcre2`
/// variant of [`super::Engine`]). Precomputes the sorted name list and a
/// name->group-index map so `{capture, all_names}` / named-group capture specs
/// and `re:inspect(MP, namelist)` resolve without re-walking PCRE2's name table.
pub(crate) struct Pcre2Program {
    regex: Regex,
    /// Named groups in the SORTED order OTP/PCRE2 reports (`re:inspect` namelist,
    /// `{capture, all_names}`); PCRE2 stores its name table sorted.
    sorted_names: Vec<String>,
    /// Named-group -> group indices, for `{capture, [Name|...]}` lookups against
    /// a positional ovector (`CaptureLocations` has no name accessor). A name
    /// maps to MULTIPLE indices under `dupnames`; the lookup picks the first
    /// PARTICIPATING group among them, matching PCRE2's by-name substring rule.
    name_to_index: HashMap<String, Vec<usize>>,
    /// Whether the pattern was compiled with PCRE2_UTF (`unicode`). Drives the
    /// empty-match char-step in `global`/`notempty` and `list` capture decoding.
    unicode: bool,
    /// Effective compiled newline; `None` is the accepted NUL directive.
    newline: Option<NewlineConvention>,
}

impl Pcre2Program {
    /// Capture-group count excluding group 0 -- the `mp()` `NumSubpatterns`
    /// field. PCRE2's `captures_len()` includes group 0, matching OTP's count.
    pub(super) fn nsub(&self) -> i64 {
        self.regex.captures_len().saturating_sub(1) as i64
    }

    /// The sorted named-group list for `re:inspect(MP, namelist)`.
    pub(super) fn sorted_names(&self) -> &[String] {
        &self.sorted_names
    }
    #[cfg(test)]
    pub(super) fn unicode(&self) -> bool {
        self.unicode
    }

    pub(super) fn newline(&self) -> Option<NewlineConvention> {
        self.newline
    }
}

/// Do the compile flags demand PCRE2 unconditionally (a construct `fancy-regex`
/// cannot express faithfully even when the pattern itself parses)? Used by
/// `super::compile_engine` to route BEFORE trying `fancy-regex`.
///
/// - `{newline, cr|any}` -- no engine equivalent (fancy `notsup`).
/// - strict `{newline, crlf}` -- fancy only approximates (bare CR/LF leak in).
/// - `dupnames` -- routed here so PCRE2 answers by-name lookups natively. The
///   default path also honours it, through DREAM's own pattern-derived name
///   table (`super::pattern_group_names`), so this is a fidelity preference
///   rather than the only way to get it.
///
/// `{newline, lf}` and `{newline, anycrlf}` are EXACT on fancy, so they are NOT
/// forced here -- they keep the fast pure-Rust path.
pub(super) fn flags_need_pcre2(flags: &CompileFlags) -> bool {
    flags.dupnames
        || matches!(
            flags.newline,
            NewlineConvention::Cr | NewlineConvention::Any | NewlineConvention::CrLf
        )
        || ((flags.match_limit.is_some() || flags.match_limit_recursion.is_some())
            && !flags.firstline
            && !flags.dollar_endonly
            && !flags.notbol
            && !flags.noteol)
}

/// Compile `pattern_str` under `flags` with PCRE2. Returns the same
/// [`RegexError`] channel as the fancy path so the selected result continuation
/// renders `{ErrString, Position}` and the run path degrades honestly.
pub(super) fn compile(pattern_str: &str, flags: &CompileFlags) -> Result<Pcre2Program, RegexError> {
    // `firstline` (PCRE2_FIRSTLINE) and `dollar_endonly` (PCRE2_DOLLAR_ENDONLY)
    // are compile OPTIONS the `pcre2` crate's builder does not expose, and PCRE2
    // has no in-pattern verb for either. They normally run on the fancy path
    // (which supports them); a pattern only reaches PCRE2 when it ALSO carries a
    // C-only construct, an extremely rare combination. Rather than silently drop
    // the option (a wrong match), raise an honest `Unsupported` -- on the run
    // path that degrades to `nomatch`, never a wrong answer.
    if flags.firstline {
        return Err(RegexError::Unsupported(
            "firstline is not supported by the DREAM c-pcre2 backend when \
             combined with a PCRE2-only construct",
            0,
        ));
    }
    if flags.dollar_endonly {
        return Err(RegexError::Unsupported(
            "dollar_endonly is not supported by the DREAM c-pcre2 backend when \
             combined with a PCRE2-only construct",
            0,
        ));
    }

    let native_pattern = native_pattern(pattern_str, flags)?;
    let prepared = prepare_pattern(&native_pattern, flags);
    let (unicode, newline, _) = leading_metadata(&prepared, flags);
    let has_run_limits = flags.match_limit.is_some_and(|n| n > 0)
        || flags.match_limit_recursion.is_some_and(|n| n > 0);
    let mut builder = RegexBuilder::new();
    builder
        .caseless(flags.case_insensitive)
        .multi_line(flags.multi_line)
        .dotall(flags.dot_matches_new_line)
        // OTP's `extended` IS PCRE2_EXTENDED (OTP is PCRE2), so the builder flag
        // is exact here -- unlike the fancy path, which reimplements it because
        // the `regex`-crate flag diverges.
        .extended(flags.ignore_whitespace)
        // `\w`/`\d`/`\s` stay ASCII-only unless `ucp`, matching OTP/PCRE2's
        // default even under UTF.
        .ucp(flags.ucp)
        .utf(flags.unicode)
        .jit_if_available(!has_run_limits);
    if flags.anchored {
        // Validate the original body before wrapping it in our group.
        let mut original_flags = flags.clone();
        original_flags.anchored = false;
        drop(
            builder
                .build(&prepare_pattern(&native_pattern, &original_flags))
                .map_err(from_pcre2)?,
        );
    }
    let regex = builder.build(&prepared).map_err(from_pcre2)?;

    let mut sorted_names: Vec<String> = regex.capture_names().iter().flatten().cloned().collect();
    sorted_names.sort();
    let mut name_to_index: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, name) in regex.capture_names().iter().enumerate() {
        if let Some(n) = name {
            name_to_index.entry(n.clone()).or_default().push(idx);
        }
    }

    Ok(Pcre2Program {
        regex,
        sorted_names,
        name_to_index,
        unicode,
        newline,
    })
}

/// The selected byte scanner represents each original byte as Latin-1 for
/// the Rust engine. Restore those bytes before PCRE2's UTF-8 `str` builder;
/// non-UTF8 byte patterns use explicit byte escapes, including inside quotes.
fn native_pattern<'a>(
    source: &'a str,
    flags: &CompileFlags,
) -> Result<std::borrow::Cow<'a, str>, RegexError> {
    if flags.unicode {
        return Ok(std::borrow::Cow::Borrowed(source));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(source.len())
        .map_err(|_| RegexError::Allocation)?;
    for scalar in source.chars() {
        bytes.push(u8::try_from(scalar as u32).map_err(|_| {
            RegexError::Unsupported("byte pattern contains a non-Latin-1 scalar", 0)
        })?);
    }
    match String::from_utf8(bytes) {
        Ok(source) => Ok(std::borrow::Cow::Owned(source)),
        Err(error) => {
            if leading_metadata(source, flags).0 {
                return Err(RegexError::Pcre2(
                    "UTF-8 error in pattern".to_owned(),
                    error.utf8_error().valid_up_to(),
                ));
            }
            let bytes = error.into_bytes();
            let mut escaped = String::new();
            escaped
                .try_reserve(bytes.len().checked_mul(16).ok_or(RegexError::Allocation)?)
                .map_err(|_| RegexError::Allocation)?;
            let mut quoted = false;
            let mut position = 0;
            while position < bytes.len() {
                let byte = bytes[position];
                if byte >= 128 {
                    if quoted {
                        escaped.push_str(r"\E");
                    }
                    escaped.push_str(r"\x{");
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    escaped.push(char::from(HEX[usize::from(byte >> 4)]));
                    escaped.push(char::from(HEX[usize::from(byte & 15)]));
                    escaped.push('}');
                    if quoted {
                        escaped.push_str(r"\Q");
                    }
                } else if byte == b'\\' && position + 1 < bytes.len() {
                    let next = bytes[position + 1];
                    if (!quoted && next == b'Q') || (quoted && next == b'E') {
                        quoted = !quoted;
                        escaped.push('\\');
                        escaped.push(char::from(next));
                        position += 1;
                    } else if !quoted && next < 128 {
                        escaped.push('\\');
                        escaped.push(char::from(next));
                        position += 1;
                    } else if quoted {
                        escaped.push('\\');
                    }
                } else {
                    escaped.push(char::from(byte));
                }
                position += 1;
            }
            Ok(std::borrow::Cow::Owned(escaped))
        }
    }
}

/// Read only the accepted leading settings that affect subject decoding or
/// MP CRLF metadata. PCRE2's `pso_list` consumes these before the expression;
/// later newline settings replace earlier ones while UTF is additive.
fn leading_metadata<'source>(
    mut source: &'source str,
    flags: &CompileFlags,
) -> (bool, Option<NewlineConvention>, &'source str) {
    let mut unicode = flags.unicode;
    let mut newline = Some(flags.newline);
    while let Some(rest) = source.strip_prefix("(*") {
        let Some(end) = rest.find(')') else {
            break;
        };
        let directive = &rest[..end];
        match directive {
            "UTF" | "UTF8" => unicode = true,
            "LF" => newline = Some(NewlineConvention::Lf),
            "CR" => newline = Some(NewlineConvention::Cr),
            "CRLF" => newline = Some(NewlineConvention::CrLf),
            "ANY" => newline = Some(NewlineConvention::Any),
            "ANYCRLF" => newline = Some(NewlineConvention::AnyCrLf),
            "NUL" => newline = None,
            "UCP" | "NOTEMPTY" | "NOTEMPTY_ATSTART" | "NO_AUTO_POSSESS" | "NO_DOTSTAR_ANCHOR"
            | "NO_JIT" | "NO_START_OPT" | "CASELESS_RESTRICT" | "TURKISH_CASING"
            | "BSR_ANYCRLF" | "BSR_UNICODE" => {}
            limit
                if [
                    "LIMIT_HEAP=",
                    "LIMIT_MATCH=",
                    "LIMIT_DEPTH=",
                    "LIMIT_RECURSION=",
                ]
                .iter()
                .any(|prefix| {
                    limit.strip_prefix(prefix).is_some_and(|number| {
                        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                    })
                }) => {}
            _ => break,
        }
        source = &rest[end + 1..];
    }
    (unicode, newline, source)
}

/// Build the PCRE2 source string: leading newline/BSR control verbs, then the
/// `ungreedy`/`anchored`/`no_auto_capture` transforms, then the (otherwise
/// untouched) user pattern. See the module note on why nothing else is rewritten.
fn prepare_pattern(pattern_str: &str, flags: &CompileFlags) -> String {
    let mut out = String::with_capacity(pattern_str.len() + 24);
    // Newline convention as a leading control verb (must precede the pattern).
    // Emit one explicitly even for `lf` so the result is independent of the
    // libpcre2 build's default newline, matching OTP's `lf` default.
    out.push_str(match flags.newline {
        NewlineConvention::Lf => "(*LF)",
        NewlineConvention::Cr => "(*CR)",
        NewlineConvention::CrLf => "(*CRLF)",
        NewlineConvention::AnyCrLf => "(*ANYCRLF)",
        NewlineConvention::Any => "(*ANY)",
    });
    // `\R` (BSR) convention. `bsr_unicode` is PCRE2's default; only emit the
    // verb for `bsr_anycrlf`.
    if flags.bsr == BsrMode::AnyCrLf {
        out.push_str("(*BSR_ANYCRLF)");
    }
    // The safe wrapper exposes no match-option argument. PCRE2's native
    // start directive sets exactly PCRE2_NOTEMPTY in pcre2_match, preserving
    // alternatives, captures and user start directives (OTP 29.0.5
    // pcre2_compile.c::pso_list and pcre2_match.c).
    if flags.notempty {
        out.push_str("(*NOTEMPTY)");
    }
    if flags.match_limit.is_some_and(|n| n > 0)
        || flags.match_limit_recursion.is_some_and(|n| n > 0)
    {
        out.push_str("(*NO_JIT)");
        if let Some(n) = flags.match_limit.filter(|&n| n > 0) {
            let _ = write!(out, "(*LIMIT_MATCH={n})");
        }
        if let Some(n) = flags.match_limit_recursion.filter(|&n| n > 0) {
            let _ = write!(out, "(*LIMIT_DEPTH={n})");
        }
    }
    // Keep the original start directives ahead of inline flags and the
    // candidate-start assertion. The metadata parser also identifies their
    // exact extent without reinterpreting ordinary control verbs.
    let (_, newline, body) = leading_metadata(pattern_str, flags);
    out.push_str(&pattern_str[..pattern_str.len() - body.len()]);
    // `dupnames` -> the inline `(?J)` option so PCRE2 ACCEPTS duplicate named
    // groups and records each in its name table. The `pcre2` crate's builder
    // does not expose the PCRE2_DUPNAMES compile option, but `(?J)` at the
    // pattern start is the equivalent enabler. Capture-by-name is resolved by
    // DREAM itself (scan `capture_names()` + ovector for the first participating
    // group -- `build_captures_term`), so the result matches OTP regardless of
    // PCRE2's own by-name substring rule.
    if flags.dupnames {
        out.push_str("(?J)");
    }
    // `ungreedy` -> the inline `(?U)` option (PCRE2 native).
    if flags.swap_greed {
        out.push_str("(?U)");
    }
    if flags.anchored {
        // Anchor top-level attempts at the current search offset. Recursive
        // calls retain PCRE2's normal internal starting positions.
        out.push_str(r"(?(R)|\G)(?:");
    }
    // `no_auto_capture` -> demote unnamed `(` to `(?:` (reuse the fancy path's
    // transform; it is engine-agnostic text surgery).
    if flags.no_auto_capture {
        out.push_str(&rewrite_no_auto_capture(body));
    } else {
        out.push_str(body);
    }
    if flags.anchored {
        // An orphan \E is ignored by PCRE2 and closes an unterminated \Q.
        // Always enter a comment before its exact compiled newline, which
        // PCRE2 consumes with the comment. This also keeps a NUL separator
        // from becoming a literal matching character outside a comment.
        out.push_str(r"\E(?x)#");
        out.push_str(match newline {
            Some(NewlineConvention::Lf | NewlineConvention::Any) => "\n",
            Some(NewlineConvention::Cr) => "\r",
            Some(NewlineConvention::CrLf | NewlineConvention::AnyCrLf) => "\r\n",
            None => "\0",
        });
        out.push(')');
    }
    out
}

/// Map a `pcre2::Error` into the shared [`RegexError`] channel. A genuine
/// compile error surfaces as `RegexError::Pcre2(msg, offset)` -> `{error,
/// {Charlist, Position}}` (and `badarg` on the run path); it is NOT the honest
/// `Unsupported` degrade.
fn from_pcre2(e: pcre2::Error) -> RegexError {
    let offset = e.offset().unwrap_or(0);
    RegexError::Pcre2(e.to_string(), offset)
}

// ---------------------------------------------------------------------------
// Matching driver (positional, on raw subject bytes)
// ---------------------------------------------------------------------------

/// The group spans of one match: `spans[i]` is `Some((start, end))` for a
/// participating group `i` (0 = whole match) or `None` for an unmatched group.
/// Byte offsets into the raw subject.
type Spans = Vec<Option<(usize, usize)>>;

const PCRE2_ERROR_MATCHLIMIT: libc::c_int = -47;
const PCRE2_ERROR_DEPTHLIMIT: libc::c_int = -53;

/// Read the group spans of the match at `pos` (fills the provided ovector).
/// Returns `Err(RunResult::MatchLimit | RunResult::MatchLimitRecursion)` when
/// libpcre2 reports `PCRE2_ERROR_MATCHLIMIT` (`-47`) or `PCRE2_ERROR_DEPTHLIMIT`
/// (`-53`).
fn spans_at(
    prog: &Pcre2Program,
    subject: &[u8],
    locs: &mut pcre2::bytes::CaptureLocations,
    pos: usize,
) -> Result<Option<Spans>, RunResult> {
    match prog.regex.captures_read_at(locs, subject, pos) {
        Ok(Some(_)) => Ok(Some((0..locs.len()).map(|i| locs.get(i)).collect())),
        Ok(None) => Ok(None),
        Err(err) if err.code() == PCRE2_ERROR_MATCHLIMIT => Err(RunResult::MatchLimit),
        Err(err) if err.code() == PCRE2_ERROR_DEPTHLIMIT => Err(RunResult::MatchLimitRecursion),
        Err(_) => Ok(None),
    }
}

/// Step one character past byte offset `at`: one UTF-8 char under `unicode`
/// (using the validated `subject_str` if available), else one byte. `None` at EOS.
fn next_char_pos(
    subject: &[u8],
    subject_str: Option<&str>,
    at: usize,
    unicode: bool,
) -> Option<usize> {
    if at >= subject.len() {
        return None;
    }
    if unicode {
        if let Some(s) = subject_str {
            s.get(at..)
                .and_then(|suffix| suffix.chars().next())
                .map(|c| at + c.len_utf8())
        } else {
            std::str::from_utf8(&subject[at..])
                .ok()
                .and_then(|s| s.chars().next())
                .map(|c| at + c.len_utf8())
        }
    } else {
        Some(at + 1)
    }
}

/// Let PCRE2 try nonempty alternatives before advancing the search. As on
/// the Rust path, NOTEMPTY_ATSTART still permits an empty match later.
fn first_match(
    prog: &Pcre2Program,
    nonempty: Option<&Pcre2Program>,
    subject: &[u8],
    subject_str: Option<&str>,
    locs: &mut pcre2::bytes::CaptureLocations,
    opts: &RunOptions,
) -> Result<Option<Spans>, RunResult> {
    let start = opts.offset;
    let mut spans = if opts.notempty {
        let Some(ne) = nonempty else {
            return Ok(None);
        };
        match spans_at(ne, subject, locs, start)? {
            Some(s) => s,
            None => return Ok(None),
        }
    } else {
        match spans_at(prog, subject, locs, start)? {
            Some(s) => s,
            None => return Ok(None),
        }
    };
    if opts.notempty_atstart && !opts.notempty && spans[0] == Some((start, start)) {
        if let Some(ne) = nonempty
            && let Some(retry) = spans_at(ne, subject, locs, start)?
        {
            return Ok(Some(retry));
        }
        if opts.anchored {
            return Ok(None);
        }
        let Some(next) = next_char_pos(subject, subject_str, start, prog.unicode) else {
            return Ok(None);
        };
        match spans_at(prog, subject, locs, next)? {
            Some(s) => spans = s,
            None => return Ok(None),
        }
    }
    Ok(Some(spans))
}

// ---------------------------------------------------------------------------
// re:run
// ---------------------------------------------------------------------------

/// Match against the original subject bytes; resident result construction is
/// performed by the same selected continuation as the Rust engine.
pub(super) fn run_selected(
    prog: &Pcre2Program,
    nonempty: Option<&Pcre2Program>,
    subject: &[u8],
    subject_str: Option<&str>,
    opts: &RunOptions,
    count: Option<i64>,
) -> Result<RunResult, WorkerFailure> {
    if opts.match_limit == Some(0) {
        return Ok(RunResult::MatchLimit);
    }
    if opts.match_limit_recursion == Some(0) {
        return Ok(RunResult::MatchLimitRecursion);
    }
    let spec = resolve_spec(&opts.capture_spec, prog);
    let mut locs = prog.regex.capture_locations();
    #[cfg(test)]
    if opts.global {
        // This raw walker serves only the flag-free committed engine oracle.
        // The real CLI differential exercises nonempty modes through re:grun.
        assert!(
            !opts.notempty && !opts.notempty_atstart,
            "global nonempty modes require the real re:grun helper"
        );
        let mut output = Vec::new();
        let mut matched = false;
        let mut pos = opts.offset;
        while pos <= subject.len() {
            let spans = match spans_at(prog, subject, &mut locs, pos) {
                Ok(Some(s)) => s,
                Ok(None) => break,
                Err(limit_res) => return Ok(limit_res),
            };
            let Some((start, end)) = spans[0] else { break };
            if super::selected::capture_capacity(count)
                .is_some_and(|capacity| participating(&spans) > capacity)
            {
                break;
            }
            let empty = start == end;
            matched = true;
            if !super::captures_nothing(&spec) {
                let captures = build_captures(&spans, prog, &spec, opts)?;
                output
                    .try_reserve(1)
                    .map_err(|_| WorkerFailure::SystemLimit)?;
                output.push(captures);
            }
            if empty {
                match next_char_pos(subject, subject_str, end, prog.unicode) {
                    Some(next) => pos = next,
                    None => break,
                }
            } else {
                pos = end;
            }
        }
        return Ok(if !matched {
            RunResult::Nomatch
        } else if super::captures_nothing(&spec) {
            RunResult::Match
        } else {
            RunResult::Captures {
                global: true,
                matches: output,
            }
        });
    }
    let spans = match first_match(prog, nonempty, subject, subject_str, &mut locs, opts) {
        Ok(Some(s)) => s,
        Ok(None) => return Ok(RunResult::Nomatch),
        Err(limit_res) => return Ok(limit_res),
    };
    if super::selected::capture_capacity(count)
        .is_some_and(|capacity| participating(&spans) > capacity)
    {
        return Ok(RunResult::Nomatch);
    }
    if super::captures_nothing(&spec) {
        return Ok(RunResult::Match);
    }
    let mut matches = Vec::new();
    matches
        .try_reserve_exact(1)
        .map_err(|_| WorkerFailure::SystemLimit)?;
    matches.push(build_captures(&spans, prog, &spec, opts)?);
    Ok(RunResult::Captures {
        #[cfg(test)]
        global: false,
        matches,
    })
}

// ---------------------------------------------------------------------------
// Capture shaping
// ---------------------------------------------------------------------------

/// Resolve `{capture, all_names}` to the concrete sorted-name `Named` spec (or
/// `None` for a pattern with no named groups), mirroring
/// `super::resolve_capture_spec`. Other specs pass through.
fn resolve_spec<'a>(spec: &'a CaptureSpec, prog: &Pcre2Program) -> Cow<'a, CaptureSpec> {
    match spec {
        CaptureSpec::AllNames => {
            if prog.sorted_names.is_empty() {
                Cow::Owned(CaptureSpec::None)
            } else {
                Cow::Owned(CaptureSpec::Named(
                    prog.sorted_names
                        .iter()
                        .cloned()
                        .map(CaptureKey::Name)
                        .collect(),
                ))
            }
        }
        other => Cow::Borrowed(other),
    }
}

/// Highest participating group index + 1 (OTP/PCRE2 truncate the ovector at the
/// highest group that was set); mirrors `super::participating_group_count`.
fn participating(spans: &Spans) -> usize {
    (0..spans.len())
        .rev()
        .find(|&i| spans[i].is_some())
        .map_or(0, |i| i + 1)
}

/// Copy only capture spans and their requested result type into the worker DTO.
fn build_captures(
    spans: &Spans,
    prog: &Pcre2Program,
    spec: &CaptureSpec,
    opts: &RunOptions,
) -> Result<Vec<Capture>, WorkerFailure> {
    let n = participating(spans);
    let size = match spec {
        CaptureSpec::None => 0,
        CaptureSpec::All | CaptureSpec::AllNames => n,
        CaptureSpec::First => 1,
        CaptureSpec::AllButFirst => n.saturating_sub(1),
        CaptureSpec::Named(keys) => keys.len(),
    };
    let mut results = Vec::new();
    results
        .try_reserve_exact(size)
        .map_err(|_| WorkerFailure::SystemLimit)?;
    let span_of = |i: usize| spans.get(i).copied().flatten();
    let capture = |span| Capture {
        span,
        ty: opts.capture_type,
        list_failure: None,
    };
    match spec {
        CaptureSpec::None => {}
        CaptureSpec::All | CaptureSpec::AllNames => {
            for i in 0..n {
                results.push(capture(span_of(i)));
            }
        }
        CaptureSpec::First => results.push(capture(span_of(0))),
        CaptureSpec::AllButFirst => {
            for i in 1..n {
                results.push(capture(span_of(i)));
            }
        }
        CaptureSpec::Named(keys) => {
            for key in keys {
                let span = match key {
                    CaptureKey::Name(name) => prog
                        .name_to_index
                        .get(name)
                        .and_then(|indices| indices.iter().find_map(|&i| span_of(i))),
                    CaptureKey::Index(index) => span_of(*index),
                };
                results.push(capture(span));
            }
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::super::CaptureType;
    use super::*;

    fn check(
        source: &str,
        subject: &[u8],
        flags: CompileFlags,
        options: RunOptions,
        expected: &str,
    ) {
        let program = compile(source, &flags)
            .unwrap_or_else(|_| panic!("fixture compilation failed: {source}"));
        let result =
            run_selected(&program, None, subject, None, &options, None).expect("engine result");
        let capture = |capture: &Capture| {
            let span = capture.span.unwrap_or((0, 0));
            match capture.ty {
                CaptureType::Index => capture.span.map_or_else(
                    || "{-1,0}".to_owned(),
                    |(start, end)| format!("{{{start},{}}}", end - start),
                ),
                CaptureType::Binary => format!(
                    "<<{}>>",
                    subject[span.0..span.1]
                        .iter()
                        .map(u8::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                CaptureType::List => {
                    panic!("list construction is covered by the selected real fixture")
                }
            }
        };
        let actual = match result {
            RunResult::Nomatch => "nomatch".to_owned(),
            RunResult::Match => "match".to_owned(),
            RunResult::MatchLimit => "{error,match_limit}".to_owned(),
            RunResult::MatchLimitRecursion => "{error,match_limit_recursion}".to_owned(),
            RunResult::Captures { global, matches } => {
                let mut lists = matches
                    .iter()
                    .map(|captures| {
                        format!(
                            "[{}]",
                            captures.iter().map(capture).collect::<Vec<_>>().join(",")
                        )
                    })
                    .collect::<Vec<_>>();
                let captures = if global {
                    format!("[{}]", lists.join(","))
                } else {
                    lists.remove(0)
                };
                format!("{{match,{captures}}}")
            }
        };
        assert_eq!(actual, expected, "{source}");
    }

    /// Preserve the existing optional engine evidence without raw BIF terms.
    /// Grapheme split and recursive replace use the real CLI wrapper fixture.
    #[test]
    fn optional_engine_matches_pinned_otp() {
        check(
            "^b",
            b"a\rb",
            CompileFlags {
                multi_line: true,
                newline: NewlineConvention::Cr,
                ..CompileFlags::default()
            },
            RunOptions::default(),
            "{match,[{2,1}]}",
        );
        check(
            ".",
            b"a\rb",
            CompileFlags {
                newline: NewlineConvention::Cr,
                ..CompileFlags::default()
            },
            RunOptions {
                global: true,
                ..RunOptions::default()
            },
            "{match,[[{0,1}],[{2,1}]]}",
        );
        check(
            ".",
            b"a\xe2\x80\xa8b",
            CompileFlags {
                unicode: true,
                newline: NewlineConvention::Any,
                ..CompileFlags::default()
            },
            RunOptions {
                global: true,
                ..RunOptions::default()
            },
            "{match,[[{0,1}],[{4,1}]]}",
        );
        check(
            "^b",
            b"a\xe2\x80\xa8b",
            CompileFlags {
                unicode: true,
                multi_line: true,
                newline: NewlineConvention::Any,
                ..CompileFlags::default()
            },
            RunOptions::default(),
            "{match,[{4,1}]}",
        );
        check(
            ".",
            b"a\nb",
            CompileFlags {
                newline: NewlineConvention::CrLf,
                ..CompileFlags::default()
            },
            RunOptions {
                global: true,
                ..RunOptions::default()
            },
            "{match,[[{0,1}],[{1,1}],[{2,1}]]}",
        );
        check(
            r"\X",
            b"e\xcc\x81x",
            CompileFlags {
                unicode: true,
                ..CompileFlags::default()
            },
            RunOptions {
                global: true,
                ..RunOptions::default()
            },
            "{match,[[{0,3}],[{3,1}]]}",
        );
        check(
            r"\X",
            b"e\xcc\x81x",
            CompileFlags {
                unicode: true,
                ..CompileFlags::default()
            },
            RunOptions {
                capture_type: CaptureType::Binary,
                ..RunOptions::default()
            },
            "{match,[<<101,204,129>>]}",
        );
        for source in [r"\((?:[^()]|(?R))*\)", r"\((?:[^()]|(?0))*\)"] {
            check(
                source,
                b"(a(b)c)",
                CompileFlags::default(),
                RunOptions::default(),
                "{match,[{0,7}]}",
            );
        }
        check(
            "(abc)(?1)",
            b"abcabc",
            CompileFlags::default(),
            RunOptions::default(),
            "{match,[{0,6},{0,3}]}",
        );
        check(
            r"(?(DEFINE)(?<y>[0-9]{4}))(?&y)",
            b"2024",
            CompileFlags::default(),
            RunOptions::default(),
            "{match,[{0,4}]}",
        );
        check(
            "(?<d>[a-z])|(?<d>[0-9])",
            b"Z9",
            CompileFlags {
                dupnames: true,
                ..CompileFlags::default()
            },
            RunOptions {
                capture_type: CaptureType::Binary,
                capture_spec: CaptureSpec::Named(vec![CaptureKey::Name("d".to_owned())]),
                ..RunOptions::default()
            },
            "{match,[<<57>>]}",
        );
    }

    #[test]
    fn selected_byte_pattern_restores_original_bytes_and_quotes() {
        let literal: String = [195, 169].into_iter().map(char::from).collect();
        check(
            &literal,
            &[195, 169],
            CompileFlags {
                newline: NewlineConvention::CrLf,
                ..CompileFlags::default()
            },
            RunOptions::default(),
            "{match,[{0,2}]}",
        );
        let quoted: String = b"\\Q\xff.\\E".iter().copied().map(char::from).collect();
        check(
            &quoted,
            &[255, b'.'],
            CompileFlags {
                newline: NewlineConvention::CrLf,
                ..CompileFlags::default()
            },
            RunOptions::default(),
            "{match,[{0,2}]}",
        );
    }

    #[test]
    fn source_directives_preserve_actual_engine_metadata() {
        let flags = CompileFlags::default();
        let utf = compile(r"(*UTF)(*CRLF)\X", &flags)
            .unwrap_or_else(|_| panic!("pinned directive compiles"));
        assert!(utf.unicode());
        assert_eq!(utf.newline(), Some(NewlineConvention::CrLf));
        assert_eq!(
            leading_metadata("(*LF)(*ANYCRLF).", &flags),
            (false, Some(NewlineConvention::AnyCrLf), ".")
        );
        assert_eq!(leading_metadata("(*NUL).", &flags), (false, None, "."));
    }

    #[test]
    fn pcre2_match_and_depth_limits_surface_distinct_limit_errors() {
        check(
            r"(a+)\1+b",
            b"aaaaaaaaaaaaaaaaaaaaaaacb",
            CompileFlags {
                match_limit: Some(5),
                ..CompileFlags::default()
            },
            RunOptions {
                match_limit: Some(5),
                ..RunOptions::default()
            },
            "{error,match_limit}",
        );
        check(
            r"(a+)\1+b",
            b"aaaaaaaaaaaaaaaaaaaaaaacb",
            CompileFlags {
                match_limit_recursion: Some(5),
                ..CompileFlags::default()
            },
            RunOptions {
                match_limit_recursion: Some(5),
                ..RunOptions::default()
            },
            "nomatch",
        );
        check(
            "(a(a(a(a))))",
            b"aaaa",
            CompileFlags {
                match_limit_recursion: Some(1),
                ..CompileFlags::default()
            },
            RunOptions {
                match_limit_recursion: Some(1),
                ..RunOptions::default()
            },
            "{error,match_limit_recursion}",
        );
        check(
            "a",
            b"a",
            CompileFlags::default(),
            RunOptions {
                match_limit: Some(0),
                ..RunOptions::default()
            },
            "{error,match_limit}",
        );
        check(
            "a",
            b"a",
            CompileFlags::default(),
            RunOptions {
                match_limit_recursion: Some(0),
                ..RunOptions::default()
            },
            "{error,match_limit_recursion}",
        );
    }
}
