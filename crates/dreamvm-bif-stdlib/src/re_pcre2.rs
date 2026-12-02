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
//! and the inline options `(?J)` for `dupnames`, `(?U)` for `ungreedy` and
//! `(?n)` for `no_auto_capture`. A native candidate-start assertion anchors
//! top-level matches at the requested offset. Compile errors carry PCRE2's own
//! message, with the offset mapped back through these insertions to the
//! caller's pattern bytes.

use std::borrow::Cow;
use std::fmt::Write as _;

use super::selected::{Capture, RunResult, WorkerFailure};
use pcre2::bytes::{Regex, RegexBuilder};

use super::{
    BsrMode, CaptureKey, CaptureSpec, CompileFlags, NewlineConvention, RegexError, RunOptions,
};

/// A compiled PCRE2 program carried by an `re` MP's magic ref (the `Pcre2`
/// variant of [`super::Engine`]). Precomputes PCRE2's name table so
/// `{capture, all_names}` / named-group capture specs and
/// `re:inspect(MP, namelist)` resolve against a positional ovector
/// (`CaptureLocations` has no name accessor).
pub(crate) struct Pcre2Program {
    regex: Regex,
    /// `(name, group index)` for every named group, sorted by name and then
    /// index as PCRE2's name table is. A name repeats under `dupnames` or an
    /// inline `(?J)`; a by-name lookup picks the first PARTICIPATING group
    /// among its entries, matching PCRE2's by-name substring rule.
    names: Vec<(String, usize)>,
    /// Whether the `dupnames` compile option was given. OTP coalesces a
    /// repeated name into one `namelist` / `all_names` entry only then
    /// (`erl_bif_re.c` tests `PCRE2_DUPNAMES` in the compile options, which an
    /// inline `(?J)` does not set).
    dupnames: bool,
    /// Whether PCRE2_UTF is in effect, from the `unicode` option or a leading
    /// `(*UTF)`. Drives the empty-match char-step. A directive-only UTF program
    /// keeps a non-Unicode `re_pattern` tuple, so DREAM does not pre-validate
    /// the subject; PCRE2 does, and its UTF errors raise `badarg` as in OTP.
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

    /// The sorted named-group list for `re:inspect(MP, namelist)` and
    /// `{capture, all_names}`, with repeats coalesced under `dupnames`.
    pub(super) fn sorted_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.names.iter().map(|(name, _)| name.clone()).collect();
        if self.dupnames {
            names.dedup();
        }
        names
    }

    pub(super) fn unicode(&self) -> bool {
        self.unicode
    }

    pub(super) fn newline(&self) -> Option<NewlineConvention> {
        self.newline
    }
}

/// Should the compile flags route straight to PCRE2, before `fancy-regex` is
/// tried? Used by `super::compile_engine`.
///
/// Required, because `fancy-regex` cannot express them faithfully:
/// - `{newline, cr|any}`: no engine equivalent (fancy `notsup`).
/// - strict `{newline, crlf}`: fancy only approximates (bare CR/LF leak in).
///
/// Preferred, because PCRE2 is OTP's own engine:
/// - `dupnames`: PCRE2 owns the name table natively. The default path also
///   honours it, through DREAM's own pattern-derived name table
///   (`super::pattern_group_names`).
/// - `match_limit` / `match_limit_recursion`: PCRE2 counts the same limits
///   OTP does, unless the flags also need a rewrite only the `fancy-regex`
///   path performs (`dollar_endonly`, `notbol`, `noteol`).
///
/// `{newline, lf}` and `{newline, anycrlf}` are EXACT on fancy, so they are NOT
/// forced here; they keep the fast pure-Rust path.
pub(super) fn flags_need_pcre2(flags: &CompileFlags) -> bool {
    flags.dupnames
        || matches!(
            flags.newline,
            NewlineConvention::Cr | NewlineConvention::Any | NewlineConvention::CrLf
        )
        || ((flags.match_limit.is_some() || flags.match_limit_recursion.is_some())
            && !flags.dollar_endonly)
}

/// Compile `pattern_str` under `flags` with PCRE2. Returns the same
/// [`RegexError`] channel as the fancy path so the selected result continuation
/// renders `{ErrString, Position}` and the run path degrades honestly.
pub(super) fn compile(pattern_str: &str, flags: &CompileFlags) -> Result<Pcre2Program, RegexError> {
    // `dollar_endonly` (PCRE2_DOLLAR_ENDONLY) is a compile OPTION the `pcre2`
    // crate's builder does not expose, and PCRE2 has no in-pattern verb for
    // it. It normally runs on the fancy path (which supports it); a pattern
    // only reaches PCRE2 when it ALSO carries a C-only construct, an extremely
    // rare combination. Rather than silently drop the option (a wrong match),
    // raise an honest `Unsupported`. `firstline` needs no compile option: the
    // matcher bounds candidate starts (`RunOptions::firstline_limit`).
    if flags.dollar_endonly {
        return Err(RegexError::Unsupported(
            "dollar_endonly is not supported by the DREAM c-pcre2 backend when \
             combined with a PCRE2-only construct",
            0,
        ));
    }

    let (native_pattern, native_origin) = native_pattern(pattern_str, flags)?;
    let original_offset = |native: usize| {
        native_origin.as_ref().map_or(native, |origin| {
            origin
                .get(native)
                .copied()
                .unwrap_or(pattern_str.chars().count())
        })
    };
    let prepared = prepare_pattern(&native_pattern, flags);
    let (unicode, newline, _) = leading_metadata(&prepared.source, flags);
    let mut builder = RegexBuilder::new();
    builder
        .caseless(flags.case_insensitive)
        .multi_line(flags.multi_line)
        .dotall(flags.dot_matches_new_line)
        // OTP's `extended` IS PCRE2_EXTENDED (OTP is PCRE2), so the builder flag
        // is exact here -- unlike the fancy path, which reimplements it because
        // the `regex`-crate flag diverges.
        .extended(flags.ignore_whitespace)
        .utf(flags.unicode)
        .jit_if_available(!prepared.has_run_limits);
    let build = |prepared: &Prepared| {
        builder
            .build(&prepared.source)
            .map_err(|error| from_pcre2(&error, |at| original_offset(prepared.native_offset(at))))
    };
    if flags.anchored || flags.notbol || flags.noteol {
        // Validate the original body before wrapping or rewriting anchors.
        let mut original_flags = flags.clone();
        original_flags.anchored = false;
        original_flags.notbol = false;
        original_flags.noteol = false;
        drop(build(&prepare_pattern(&native_pattern, &original_flags))?);
    }
    let regex = build(&prepared)?;

    let mut names: Vec<(String, usize)> = regex
        .capture_names()
        .iter()
        .enumerate()
        .filter_map(|(index, name)| Some((name.clone()?, index)))
        .collect();
    names.sort();

    Ok(Pcre2Program {
        regex,
        names,
        dupnames: flags.dupnames,
        unicode,
        newline,
    })
}

/// The selected byte scanner represents each original byte as Latin-1 for
/// the Rust engine. Restore those bytes before PCRE2's UTF-8 `str` builder;
/// non-UTF8 byte patterns use explicit byte escapes, including inside quotes.
/// Escaping also returns, for each native byte, the original pattern byte it
/// came from, so compile error offsets name the caller's bytes.
fn native_pattern<'a>(
    source: &'a str,
    flags: &CompileFlags,
) -> Result<(Cow<'a, str>, Option<Vec<usize>>), RegexError> {
    if flags.unicode {
        return Ok((Cow::Borrowed(source), None));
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
        Ok(source) => Ok((Cow::Owned(source), None)),
        Err(error) => {
            if leading_metadata(source, flags).0 {
                return Err(RegexError::Utf8(error.utf8_error().valid_up_to()));
            }
            let bytes = error.into_bytes();
            let mut escaped = String::new();
            let capacity = bytes.len().checked_mul(16).ok_or(RegexError::Allocation)?;
            escaped
                .try_reserve(capacity)
                .map_err(|_| RegexError::Allocation)?;
            let mut origin = Vec::new();
            origin
                .try_reserve(capacity)
                .map_err(|_| RegexError::Allocation)?;
            // Under `extended`, a raw NEL outside a class is pattern whitespace
            // or, with the `any` newline, the end of a `#` comment. Escaping it
            // would make it a literal, so write what PCRE2 would read it as.
            let mut nel = Vec::new();
            if flags.ignore_whitespace
                && let Some(newline) = leading_metadata(source, flags).1
            {
                let mut char_at = 0;
                for (_, lexeme) in super::lexemes(source, Some(newline)) {
                    let chars = lexeme.chars().count();
                    if lexeme == "\u{85}" {
                        nel.push((char_at, ""));
                    } else if lexeme.starts_with('#') && lexeme.ends_with('\u{85}') {
                        nel.push((char_at + chars - 1, "\n"));
                    }
                    char_at += chars;
                }
            }
            let mut quoted = false;
            let mut position = 0;
            while position < bytes.len() {
                let start = position;
                let byte = bytes[position];
                if let Ok(mark) = nel.binary_search_by_key(&position, |&(at, _)| at) {
                    escaped.push_str(nel[mark].1);
                } else if byte >= 128 {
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
                    let toggles = if quoted { next == b'E' } else { next == b'Q' };
                    if toggles || (!quoted && next < 128) {
                        quoted ^= toggles;
                        escaped.push('\\');
                        origin.resize(escaped.len(), start);
                        escaped.push(char::from(next));
                        position += 1;
                    } else if quoted {
                        escaped.push('\\');
                    }
                } else {
                    escaped.push(char::from(byte));
                }
                // Generated escape text shares its source byte's origin; a
                // copied pair's second byte keeps its own.
                origin.resize(escaped.len(), position);
                position += 1;
            }
            Ok((Cow::Owned(escaped), Some(origin)))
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

/// Parsed leading inline `(*LIMIT_MATCH=...)`, `(*LIMIT_DEPTH=...)`,
/// `(*LIMIT_RECURSION=...)`, and `(*LIMIT_HEAP=...)` directives.
struct InlineLimits {
    match_limit: Option<u32>,
    depth_limit: Option<u32>,
    any_limit: bool,
}

/// Scans leading `(*LIMIT_MATCH=...)`, `(*LIMIT_DEPTH=...)`,
/// `(*LIMIT_RECURSION=...)`, and `(*LIMIT_HEAP=...)` directives already
/// isolated by [`leading_metadata`]. Within PCRE2's `pso_list`, a later
/// directive of the same kind overrides an earlier one; non-`u32` values are
/// left for PCRE2 to reject at compile time.
fn leading_inline_limits(mut directives: &str) -> InlineLimits {
    let mut match_limit = None;
    let mut depth_limit = None;
    let mut any_limit = false;
    while let Some(rest) = directives.strip_prefix("(*") {
        let Some(end) = rest.find(')') else {
            break;
        };
        let directive = &rest[..end];
        if let Some(val) = directive.strip_prefix("LIMIT_MATCH=") {
            any_limit = true;
            if let Ok(n) = val.parse::<u32>() {
                match_limit = Some(n);
            }
        } else if let Some(val) = directive
            .strip_prefix("LIMIT_DEPTH=")
            .or_else(|| directive.strip_prefix("LIMIT_RECURSION="))
        {
            any_limit = true;
            if let Ok(n) = val.parse::<u32>() {
                depth_limit = Some(n);
            }
        } else if directive.starts_with("LIMIT_HEAP=") {
            any_limit = true;
        }
        directives = &rest[end + 1..];
    }
    InlineLimits {
        match_limit,
        depth_limit,
        any_limit,
    }
}

/// A PCRE2 source string with the text DREAM inserted around the caller's
/// native pattern recorded, so a compile error offset maps back to it.
struct Prepared {
    source: String,
    /// Bytes of control verbs inserted ahead of the caller's own directives.
    head: usize,
    /// Bytes of the caller's leading directives, copied unchanged.
    directives: usize,
    /// Bytes of inline options and anchoring inserted after those directives.
    options: usize,
    /// Byte length of the caller's native pattern.
    native_len: usize,
    /// Whether any option or inline `(*LIMIT_...)` run limit applies (disables PCRE2 JIT).
    has_run_limits: bool,
}

impl Prepared {
    /// The native pattern offset for an offset into [`Self::source`]. An
    /// offset inside inserted text maps to where that text was inserted.
    fn native_offset(&self, at: usize) -> usize {
        let at = at.saturating_sub(self.head);
        if at <= self.directives {
            return at;
        }
        (at.saturating_sub(self.options)).clamp(self.directives, self.native_len)
    }
}

/// Build the PCRE2 source string: leading newline/BSR control verbs, then the
/// caller's own leading directives, then inline options for
/// `dupnames`/`ungreedy`/`no_auto_capture` and the `anchored` wrapper, then
/// the otherwise untouched user pattern. See the module note on why nothing
/// else is rewritten.
fn prepare_pattern(pattern_str: &str, flags: &CompileFlags) -> Prepared {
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
    // alternatives, captures and user start directives (`pcre2_compile.c`
    // `pso_list` and `pcre2_match.c`).
    if flags.notempty {
        out.push_str("(*NOTEMPTY)");
    }
    // `\w`/`\d`/`\s` stay ASCII-only unless `ucp`, matching OTP/PCRE2's
    // default even under UTF. The builder's `ucp` setter would also force
    // UTF, so the option is the start directive instead.
    if flags.ucp {
        out.push_str("(*UCP)");
    }
    // Identify the caller's leading directives first so any inline
    // `(*LIMIT_MATCH=...)`, `(*LIMIT_DEPTH=...)`, `(*LIMIT_RECURSION=...)`, or
    // `(*LIMIT_HEAP=...)` also disables PCRE2 JIT (PCRE2's JIT ignores
    // `limit_depth` and `limit_heap`).
    let (_, newline, body) = leading_metadata(pattern_str, flags);
    let directives = pattern_str.len() - body.len();
    let user_directives = &pattern_str[..directives];
    let inline_limits = leading_inline_limits(user_directives);
    let has_run_limits = flags.match_limit.is_some()
        || flags.match_limit_recursion.is_some()
        || inline_limits.any_limit;
    // A zero limit goes to PCRE2 like any other: it still reports `nomatch`
    // when no candidate start exists and checks the subject first.
    if has_run_limits {
        out.push_str("(*NO_JIT)");
    }
    let head = out.len();
    // Keep the original start directives ahead of inline flags and the
    // candidate-start assertion. The metadata parser also identifies their
    // exact extent without reinterpreting ordinary control verbs.
    out.push_str(user_directives);
    let options_start = out.len();
    // Emit effective run limits AFTER the caller's own leading directives so
    // an inline `(*LIMIT_MATCH=...)` or `(*LIMIT_DEPTH=...)` / `(*LIMIT_RECURSION=...)`
    // can lower the option limit but never raise it above `{match_limit, N}` or
    // `{match_limit_recursion, N}` (matching OTP's `pcre2_set_match_limit` /
    // `pcre2_set_depth_limit` minimum semantics).
    if let Some(opt) = flags.match_limit {
        let eff = inline_limits.match_limit.map_or(opt, |inl| opt.min(inl));
        let _ = write!(out, "(*LIMIT_MATCH={eff})");
    }
    if let Some(opt) = flags.match_limit_recursion {
        let eff = inline_limits.depth_limit.map_or(opt, |inl| opt.min(inl));
        let _ = write!(out, "(*LIMIT_DEPTH={eff})");
    }
    // The `pcre2` crate's builder exposes none of PCRE2_DUPNAMES,
    // PCRE2_UNGREEDY or PCRE2_NO_AUTO_CAPTURE, so each becomes its inline
    // option at the pattern start: `(?J)` accepts duplicate named groups and
    // records each in the name table, `(?U)` swaps greediness and `(?n)`
    // stops plain groups capturing. Capture-by-name is resolved by DREAM itself
    // (`Pcre2Program::names` + the ovector, in `build_captures`), so the result
    // matches OTP regardless of PCRE2's own by-name substring rule.
    if flags.dupnames {
        out.push_str("(?J)");
    }
    if flags.swap_greed {
        out.push_str("(?U)");
    }
    if flags.no_auto_capture {
        out.push_str("(?n)");
    }
    if flags.anchored {
        // Anchor top-level attempts at the current search offset. Recursive
        // calls retain PCRE2's normal internal starting positions.
        out.push_str(r"(?(R)|\G)(?:");
    }
    let options = out.len() - options_start;
    if flags.notbol || flags.noteol {
        const BOL: &str = r"(?:^(?<=[\s\S]))";
        const EOL_MULTILINE: &str = r"(?:$(?=[\s\S]))";
        const NEVER: &str = r"[^\s\S]";
        let extended = flags
            .ignore_whitespace
            .then(|| newline.unwrap_or(flags.newline));
        let rewritten = super::rewrite_lexemes(body, extended, |_, lexeme| match lexeme {
            "^" if flags.notbol => Some(BOL),
            "$" if flags.noteol => Some(if flags.multi_line {
                EOL_MULTILINE
            } else {
                NEVER
            }),
            _ => None,
        });
        out.push_str(&rewritten);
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
    Prepared {
        source: out,
        head,
        directives,
        options,
        native_len: pattern_str.len(),
        has_run_limits,
    }
}

/// Map a `pcre2::Error` into the shared [`RegexError`] channel. A genuine
/// compile error surfaces as `RegexError::Pcre2(msg, offset)` -> `{error,
/// {Charlist, Position}}` (and `badarg` on the run path); it is NOT the honest
/// `Unsupported` degrade. The message is PCRE2's own text, as OTP reports it,
/// without the `pcre2` crate's display prefix; `original_offset` maps the
/// offset in the prepared source back to the caller's pattern.
fn from_pcre2(error: &pcre2::Error, original_offset: impl Fn(usize) -> usize) -> RegexError {
    let text = error.to_string();
    let prefix = match error.offset() {
        Some(offset) => format!("PCRE2: error compiling pattern at offset {offset}: "),
        None => "PCRE2: error compiling pattern: ".to_owned(),
    };
    let message = text
        .strip_prefix(prefix.as_str())
        .unwrap_or(&text)
        .to_owned();
    RegexError::Pcre2(message, original_offset(error.offset().unwrap_or(0)))
}

// ---------------------------------------------------------------------------
// Matching driver (positional, on raw subject bytes)
// ---------------------------------------------------------------------------

/// The group spans of one match: `spans[i]` is `Some((start, end))` for a
/// participating group `i` (0 = whole match) or `None` for an unmatched group.
/// Byte offsets into the raw subject.
type Spans = Vec<Option<(usize, usize)>>;

/// A match outcome that ends the run before any spans are shaped.
type Settled = Result<RunResult, WorkerFailure>;

const PCRE2_ERROR_UTF8_ERR21: libc::c_int = -23;
const PCRE2_ERROR_UTF8_ERR1: libc::c_int = -3;
const PCRE2_ERROR_BADUTFOFFSET: libc::c_int = -36;
const PCRE2_ERROR_MATCHLIMIT: libc::c_int = -47;
const PCRE2_ERROR_DEPTHLIMIT: libc::c_int = -53;

/// Read the group spans of the match at `pos` (fills the provided ovector).
/// libpcre2 errors settle the run as OTP's `re_run` does (`erl_bif_re.c`):
/// `PCRE2_ERROR_MATCHLIMIT` and `PCRE2_ERROR_DEPTHLIMIT` report the limit,
/// invalid UTF-8 in the subject or a start offset inside a character raises
/// `badarg`, and any other error (heap limit, recursion loop) is no match.
fn spans_at(
    prog: &Pcre2Program,
    subject: &[u8],
    locs: &mut pcre2::bytes::CaptureLocations,
    pos: usize,
) -> Result<Option<Spans>, Settled> {
    match prog.regex.captures_read_at(locs, subject, pos) {
        Ok(Some(_)) => Ok(Some((0..locs.len()).map(|i| locs.get(i)).collect())),
        Ok(None) => Ok(None),
        Err(err) => match err.code() {
            PCRE2_ERROR_MATCHLIMIT => Err(Ok(RunResult::MatchLimit)),
            PCRE2_ERROR_DEPTHLIMIT => Err(Ok(RunResult::MatchLimitRecursion)),
            PCRE2_ERROR_UTF8_ERR21..=PCRE2_ERROR_UTF8_ERR1 | PCRE2_ERROR_BADUTFOFFSET => {
                Err(Err(WorkerFailure::Badarg))
            }
            _ => Ok(None),
        },
    }
}

/// Step one character past byte offset `at`: one UTF-8 char under `unicode`,
/// else one byte. `None` at EOS. `at` is a match boundary in a subject PCRE2
/// has already validated as UTF-8, so the lead byte gives the width.
fn next_char_pos(subject: &[u8], at: usize, unicode: bool) -> Option<usize> {
    let width = super::utf8_lead_width(subject.get(at..)?)?;
    Some(at + if unicode { width } else { 1 })
}

/// Let PCRE2 try nonempty alternatives before advancing the search. As on
/// the Rust path, NOTEMPTY_ATSTART still permits an empty match later.
fn first_match(
    prog: &Pcre2Program,
    nonempty: Option<&Pcre2Program>,
    subject: &[u8],
    locs: &mut pcre2::bytes::CaptureLocations,
    opts: &RunOptions,
) -> Result<Option<Spans>, Settled> {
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
        let Some(next) = next_char_pos(subject, start, prog.unicode) else {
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
    opts: &RunOptions,
    count: Option<i64>,
) -> Result<RunResult, WorkerFailure> {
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
        let mut last_end = opts.offset;
        let mut pos = opts.offset;
        while pos <= subject.len() {
            let spans = match spans_at(prog, subject, &mut locs, pos) {
                Ok(Some(s)) => s,
                Ok(None) => break,
                Err(settled) => return settled,
            };
            let Some((start, end)) = spans[0] else { break };
            if super::selected::capture_capacity(count)
                .is_some_and(|capacity| participating(&spans) > capacity)
            {
                break;
            }
            let empty = start == end;
            matched = true;
            last_end = end;
            if !super::captures_nothing(&spec) {
                let captures = build_captures(&spans, prog, &spec, opts)?;
                output
                    .try_reserve(1)
                    .map_err(|_| WorkerFailure::SystemLimit)?;
                output.push(captures);
            }
            if empty {
                match next_char_pos(subject, end, prog.unicode) {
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
            RunResult::Match { end: last_end }
        } else {
            RunResult::Captures {
                global: true,
                matches: output,
            }
        });
    }
    let spans = match first_match(prog, nonempty, subject, &mut locs, opts) {
        Ok(Some(s))
            if opts
                .firstline_limit
                .zip(s[0])
                .is_some_and(|(limit, (start, _))| start > limit) =>
        {
            return Ok(RunResult::Nomatch);
        }
        Ok(Some(s)) => s,
        Ok(None) => return Ok(RunResult::Nomatch),
        Err(settled) => return settled,
    };
    if super::selected::capture_capacity(count)
        .is_some_and(|capacity| participating(&spans) > capacity)
    {
        return Ok(RunResult::Nomatch);
    }
    if super::captures_nothing(&spec) {
        let end = spans[0].map_or(opts.offset, |(_, end)| end);
        return Ok(RunResult::Match { end });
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

/// Resolve `{capture, all_names}` to one key per sorted name-table entry (or
/// `None` for a pattern with no named groups), mirroring
/// `super::resolve_capture_spec`. Under `dupnames` a repeated name is one
/// by-name key; otherwise each entry keeps its own group index, as OTP's
/// `erl_bif_re.c` builds the specification. Other specs pass through.
fn resolve_spec<'a>(spec: &'a CaptureSpec, prog: &Pcre2Program) -> Cow<'a, CaptureSpec> {
    match spec {
        CaptureSpec::AllNames if prog.names.is_empty() => Cow::Owned(CaptureSpec::None),
        CaptureSpec::AllNames if prog.dupnames => Cow::Owned(CaptureSpec::Named(
            prog.sorted_names()
                .into_iter()
                .map(CaptureKey::Name)
                .collect(),
        )),
        CaptureSpec::AllNames => Cow::Owned(CaptureSpec::Named(
            prog.names
                .iter()
                .map(|&(_, index)| CaptureKey::Index(index))
                .collect(),
        )),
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
                    CaptureKey::Name(name) => {
                        let mut entries = prog.names.iter().filter(|(entry, _)| entry == name);
                        // Without the `dupnames` option OTP looks a repeated
                        // name (an inline `(?J)`) up as a unique substring,
                        // which fails, so it reports the name as unset.
                        if prog.dupnames || entries.clone().nth(1).is_none() {
                            entries.find_map(|&(_, index)| span_of(index))
                        } else {
                            None
                        }
                    }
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
        let result = run_selected(&program, None, subject, &options, None).expect("engine result");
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
            RunResult::Match { .. } => "match".to_owned(),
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
        // A zero limit is PCRE2's own: a possible match hits it, while a
        // subject with no candidate start is simply no match.
        for (subject, expected) in [(&b"a"[..], "{error,match_limit}"), (b"b", "nomatch")] {
            check(
                "a",
                subject,
                CompileFlags {
                    match_limit: Some(0),
                    ..CompileFlags::default()
                },
                RunOptions {
                    match_limit: Some(0),
                    ..RunOptions::default()
                },
                expected,
            );
        }
    }

    #[test]
    fn pcre2_option_limits_clamp_inline_limit_directives_to_minimum() {
        // Pattern can lower the effective match_limit, never raise it above `{match_limit, N}`.
        check(
            "(*LIMIT_MATCH=100000)(a+)+b",
            b"aaaaaaaaaab",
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
            "(*LIMIT_MATCH=5)(a+)+b",
            b"aaaaaaaaaab",
            CompileFlags {
                match_limit: Some(100_000),
                ..CompileFlags::default()
            },
            RunOptions {
                match_limit: Some(100_000),
                ..RunOptions::default()
            },
            "{error,match_limit}",
        );
        check(
            "(*LIMIT_MATCH=5)(*LIMIT_MATCH=100000)(a+)+b",
            b"aaaaaaaaaab",
            CompileFlags {
                match_limit: Some(100_000),
                ..CompileFlags::default()
            },
            RunOptions {
                match_limit: Some(100_000),
                ..RunOptions::default()
            },
            "{match,[{0,11},{0,10}]}",
        );

        // Same minimum rule for `{match_limit_recursion, N}` vs inline
        // `(*LIMIT_DEPTH=...)` and `(*LIMIT_RECURSION=...)`.
        for prefix in ["(*LIMIT_DEPTH=100)", "(*LIMIT_RECURSION=100)"] {
            let pat = format!("{prefix}(((((((((a)))))))))");
            check(
                &pat,
                b"aaaaaaaaaa",
                CompileFlags {
                    match_limit_recursion: Some(2),
                    ..CompileFlags::default()
                },
                RunOptions {
                    match_limit_recursion: Some(2),
                    ..RunOptions::default()
                },
                "{error,match_limit_recursion}",
            );
        }
        for prefix in ["(*LIMIT_DEPTH=2)", "(*LIMIT_RECURSION=2)"] {
            let pat = format!("{prefix}(((((((((a)))))))))");
            check(
                &pat,
                b"aaaaaaaaaa",
                CompileFlags {
                    match_limit_recursion: Some(100),
                    ..CompileFlags::default()
                },
                RunOptions {
                    match_limit_recursion: Some(100),
                    ..RunOptions::default()
                },
                "{error,match_limit_recursion}",
            );
        }

        // Inline-only limit directives (without Erlang `{match_limit, _}` or
        // `{match_limit_recursion, _}` options) must also disable PCRE2 JIT so
        // `limit_depth`, `limit_recursion`, `limit_match`, and `limit_heap` are
        // actually enforced by PCRE2's interpreter.
        for prefix in ["(*LIMIT_DEPTH=2)", "(*LIMIT_RECURSION=2)"] {
            let pat = format!("{prefix}(((((((((a)))))))))");
            let prepared = prepare_pattern(&pat, &CompileFlags::default());
            assert!(prepared.has_run_limits);
            assert!(prepared.source.contains("(*NO_JIT)"));
            check(
                &pat,
                b"aaaaaaaaaa",
                CompileFlags::default(),
                RunOptions::default(),
                "{error,match_limit_recursion}",
            );
        }
        let prepared_match = prepare_pattern("(*LIMIT_MATCH=5)(a+)+b", &CompileFlags::default());
        assert!(prepared_match.has_run_limits);
        assert!(prepared_match.source.contains("(*NO_JIT)"));
        check(
            "(*LIMIT_MATCH=5)(a+)+b",
            b"aaaaaaaaaab",
            CompileFlags::default(),
            RunOptions::default(),
            "{error,match_limit}",
        );
        let prepared_heap = prepare_pattern("(*LIMIT_HEAP=0)(a+)+b", &CompileFlags::default());
        assert!(prepared_heap.has_run_limits);
        assert!(prepared_heap.source.contains("(*NO_JIT)"));
        check(
            "(*LIMIT_HEAP=0)(a+)+b",
            b"aaaaaaaaaab",
            CompileFlags::default(),
            RunOptions::default(),
            "nomatch",
        );
    }

    #[test]
    fn pcre2_honors_notbol_and_noteol_with_newline_and_dupnames() {
        let run_case = |pat: &str, subject: &[u8], flags: CompileFlags, opts: RunOptions| {
            let prog = compile(pat, &flags).ok().expect("compile");
            let res = run_selected(&prog, None, subject, &opts, None).expect("run");
            match res {
                RunResult::Nomatch => "nomatch".to_owned(),
                RunResult::Captures { matches, .. } => {
                    let (s, e) = matches[0][0].span.unwrap();
                    format!("match({s},{e})")
                }
                RunResult::Match { .. } => "match".to_owned(),
                _ => "other".to_owned(),
            }
        };

        assert_eq!(
            run_case(
                "^a",
                b"abc",
                CompileFlags {
                    newline: NewlineConvention::Cr,
                    notbol: true,
                    ..CompileFlags::default()
                },
                RunOptions {
                    notbol: true,
                    ..RunOptions::default()
                },
            ),
            "nomatch"
        );
        assert_eq!(
            run_case(
                "(?<x>^a)|(?<x>b)",
                b"ac",
                CompileFlags {
                    dupnames: true,
                    notbol: true,
                    ..CompileFlags::default()
                },
                RunOptions {
                    notbol: true,
                    ..RunOptions::default()
                },
            ),
            "nomatch"
        );
        assert_eq!(
            run_case(
                "(?<x>^a)|(?<x>b)",
                b"abc",
                CompileFlags {
                    dupnames: true,
                    notbol: true,
                    ..CompileFlags::default()
                },
                RunOptions {
                    notbol: true,
                    ..RunOptions::default()
                },
            ),
            "match(1,2)"
        );
        assert_eq!(
            run_case(
                "c$",
                b"abc",
                CompileFlags {
                    newline: NewlineConvention::Cr,
                    noteol: true,
                    ..CompileFlags::default()
                },
                RunOptions {
                    noteol: true,
                    ..RunOptions::default()
                },
            ),
            "nomatch"
        );
    }
}
