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
//! the subject is validated UTF-8 upstream (`super::run_inner`) and PCRE2_UTF is
//! set, so `.` and offsets are codepoint/byte-accurate exactly as OTP. Non-`unicode`
//! runs byte-oriented (PCRE2 without UTF), which is OTP's non-unicode byte mode.
//!
//! ## Pattern preparation
//!
//! PCRE2 natively understands the constructs `fancy-regex` needed rewrites for
//! (`\Q...\E`, `\g{name}`, a literal `[` inside a class, `extended`, `$`/`\Z`
//! end-anchors, `\R`), so those rewrites are not applied here. The pattern is
//! passed through with only: leading newline/BSR control verbs (`(*CR)` etc.),
//! `(?U)` for `ungreedy`, `\A` for `anchored`, and the `no_auto_capture` group
//! demotion. This minimal transform keeps the engine identical to OTP.

use std::collections::HashMap;

use dreamvm_term::Term;
use pcre2::bytes::{Regex, RegexBuilder};

use super::{
    BsrMode, CaptureKey, CaptureSpec, CaptureType, CompileFlags, NewlineConvention, RegexError,
    ReplaceOptions, ReplaceSegments, RunOptions, SplitOptions, SplitPart, atom_named,
    rewrite_no_auto_capture,
};

/// A compiled PCRE2 program carried by an `re` MP's magic ref (the `Pcre2`
/// variant of [`super::Engine`]). Precomputes the sorted name list and a
/// name->group-index map so `{capture, all_names}` / named-group capture specs
/// and `re:inspect(MP, namelist)` resolve without re-walking PCRE2's name table.
pub(super) struct Pcre2Program {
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
}

/// Compile `pattern_str` under `flags` with PCRE2. Returns the same
/// [`RegexError`] channel as the fancy path so `super::compile_error_reason`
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

    let prepared = prepare_pattern(pattern_str, flags);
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
        .jit_if_available(true);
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
        unicode: flags.unicode,
    })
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
    // `anchored` -> `\A` prefix. As on the fancy path, this is exact for a single
    // match; the `anchored`+`global` re-anchor-per-continuation edge is a
    // documented bounded gap (the MP resource stores no match-time flags).
    if flags.anchored {
        out.push_str("\\A");
    }
    // `no_auto_capture` -> demote unnamed `(` to `(?:` (reuse the fancy path's
    // transform; it is engine-agnostic text surgery).
    if flags.no_auto_capture {
        out.push_str(&rewrite_no_auto_capture(pattern_str));
    } else {
        out.push_str(pattern_str);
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

/// Read the group spans of the match at `pos` (fills a fresh ovector).
fn spans_at(prog: &Pcre2Program, subject: &[u8], pos: usize) -> Option<Spans> {
    let mut locs = prog.regex.capture_locations();
    match prog.regex.captures_read_at(&mut locs, subject, pos) {
        Ok(Some(_)) => Some((0..locs.len()).map(|i| locs.get(i)).collect()),
        _ => None,
    }
}

/// Step one character past byte offset `at`: one UTF-8 char under `unicode`
/// (the subject is validated UTF-8 upstream), else one byte. `None` at EOS.
fn next_char_pos(subject: &[u8], at: usize, unicode: bool) -> Option<usize> {
    if at >= subject.len() {
        return None;
    }
    if unicode {
        std::str::from_utf8(&subject[at..])
            .ok()
            .and_then(|s| s.chars().next())
            .map(|c| at + c.len_utf8())
    } else {
        Some(at + 1)
    }
}

/// The `notempty`-aware first match at/after `start` (mirrors the fancy
/// `find_match`): a zero-width whole-match is skipped and the scan resumes one
/// char later until a non-empty match is found or the subject is exhausted.
fn first_match(prog: &Pcre2Program, subject: &[u8], start: usize, notempty: bool) -> Option<Spans> {
    if !notempty {
        return spans_at(prog, subject, start);
    }
    let mut pos = start;
    loop {
        let spans = spans_at(prog, subject, pos)?;
        let (s, e) = spans[0]?;
        if s != e {
            return Some(spans);
        }
        pos = next_char_pos(subject, e, prog.unicode)?;
        if pos > subject.len() {
            return None;
        }
    }
}

// ---------------------------------------------------------------------------
// re:run
// ---------------------------------------------------------------------------

/// `re:run` for a PCRE2-backed MP. Mirrors `super::run_with_regex`: honours
/// `global`, the capture spec/type, `{offset, N}`, and `notempty`, returning the
/// same `match | {match, [...]} | nomatch` shapes.
pub(super) fn run(prog: &Pcre2Program, subject: &[u8], opts: &RunOptions) -> Term {
    let spec = resolve_spec(&opts.capture_spec, prog);
    if opts.global {
        let matches = global_matches(prog, subject, opts, &spec);
        if matches.is_empty() {
            atom_named("nomatch")
        } else {
            let list = matches
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, m| Term::cons(m, acc));
            Term::tuple(vec![atom_named("match"), list])
        }
    } else {
        match first_match(prog, subject, opts.offset, opts.notempty) {
            Some(spans) => {
                if matches!(spec, CaptureSpec::None) {
                    atom_named("match")
                } else {
                    let captures = build_captures_term(&spans, subject, prog, &spec, opts);
                    Term::tuple(vec![atom_named("match"), captures])
                }
            }
            None => atom_named("nomatch"),
        }
    }
}

/// Collect every match for a `global` run, faithful to PCRE2/OTP's empty-match
/// advancement (report a zero-width match adjacent to the previous match end,
/// then step one char forward) -- the same discipline as `super::global_matches`.
fn global_matches(
    prog: &Pcre2Program,
    subject: &[u8],
    opts: &RunOptions,
    spec: &CaptureSpec,
) -> Vec<Term> {
    let mut out = Vec::new();
    let mut pos = opts.offset;
    while pos <= subject.len() {
        let Some(spans) = spans_at(prog, subject, pos) else {
            break;
        };
        let Some((s, e)) = spans[0] else { break };
        let empty = s == e;
        if !(empty && opts.notempty) {
            out.push(build_captures_term(&spans, subject, prog, spec, opts));
        }
        if empty {
            match next_char_pos(subject, e, prog.unicode) {
                Some(n) => pos = n,
                None => break,
            }
        } else {
            pos = e;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Capture shaping
// ---------------------------------------------------------------------------

/// Resolve `{capture, all_names}` to the concrete sorted-name `Named` spec (or
/// `None` for a pattern with no named groups), mirroring
/// `super::resolve_capture_spec`. Other specs pass through.
fn resolve_spec(spec: &CaptureSpec, prog: &Pcre2Program) -> CaptureSpec {
    match spec {
        CaptureSpec::AllNames => {
            if prog.sorted_names.is_empty() {
                CaptureSpec::None
            } else {
                CaptureSpec::Named(
                    prog.sorted_names
                        .iter()
                        .cloned()
                        .map(CaptureKey::Name)
                        .collect(),
                )
            }
        }
        other => other.clone(),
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

/// Build the capture list Term for one match, per the resolved capture spec and
/// type. Mirrors `super::build_captures_term` but over raw-byte spans.
fn build_captures_term(
    spans: &Spans,
    subject: &[u8],
    prog: &Pcre2Program,
    spec: &CaptureSpec,
    opts: &RunOptions,
) -> Term {
    let n = participating(spans);
    let mut results: Vec<Term> = Vec::new();
    let span_of = |i: usize| spans.get(i).copied().flatten();
    match spec {
        CaptureSpec::None => return Term::nil(),
        // AllNames is resolved to Named before reaching here; treat as All
        // defensively (never panic), matching the fancy path.
        CaptureSpec::All | CaptureSpec::AllNames => {
            for i in 0..n {
                results.push(format_capture(
                    span_of(i),
                    subject,
                    prog.unicode,
                    opts.capture_type,
                ));
            }
        }
        CaptureSpec::First => {
            results.push(format_capture(
                span_of(0),
                subject,
                prog.unicode,
                opts.capture_type,
            ));
        }
        CaptureSpec::AllButFirst => {
            for i in 1..n {
                results.push(format_capture(
                    span_of(i),
                    subject,
                    prog.unicode,
                    opts.capture_type,
                ));
            }
        }
        CaptureSpec::Named(keys) => {
            for k in keys {
                let span = match k {
                    // Pick the first PARTICIPATING group with this name (PCRE2's
                    // by-name rule under `dupnames`; a single-index name reduces
                    // to the obvious lookup).
                    CaptureKey::Name(name) => prog
                        .name_to_index
                        .get(name)
                        .and_then(|idxs| idxs.iter().find_map(|&i| span_of(i))),
                    CaptureKey::Index(idx) => span_of(*idx),
                };
                results.push(format_capture(
                    span,
                    subject,
                    prog.unicode,
                    opts.capture_type,
                ));
            }
        }
    }
    results
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}

/// Format one captured group per the requested capture TYPE. Mirrors
/// `super::format_capture`, but offsets are already original-binary byte offsets
/// (PCRE2 on raw bytes), so no remap is applied.
fn format_capture(
    span: Option<(usize, usize)>,
    subject: &[u8],
    unicode: bool,
    ty: CaptureType,
) -> Term {
    match span {
        Some((s, e)) => match ty {
            CaptureType::Index => Term::tuple(vec![Term::int(s as i64), Term::int((e - s) as i64)]),
            CaptureType::Binary => Term::binary(subject[s..e].to_vec()),
            CaptureType::List => decode_list(&subject[s..e], unicode),
        },
        None => match ty {
            CaptureType::Index => Term::tuple(vec![Term::int(-1), Term::int(0)]),
            CaptureType::Binary => Term::binary(Vec::new()),
            CaptureType::List => Term::nil(),
        },
    }
}

/// Decode a captured byte slice to a `{capture, _, list}` charlist: codepoints
/// under `unicode` (valid UTF-8), else one codepoint per byte (latin1), matching
/// OTP's byte-vs-unicode `list` return.
fn decode_list(bytes: &[u8], unicode: bool) -> Term {
    if unicode {
        std::str::from_utf8(bytes)
            .map(|s| {
                s.chars()
                    .rev()
                    .fold(Term::nil(), |acc, c| Term::cons(Term::int(c as i64), acc))
            })
            .unwrap_or_else(|_| Term::nil())
    } else {
        bytes
            .iter()
            .rev()
            .fold(Term::nil(), |acc, &b| Term::cons(Term::int(b as i64), acc))
    }
}

// ---------------------------------------------------------------------------
// re:replace
// ---------------------------------------------------------------------------

/// `re:replace` segment build for a PCRE2-backed MP. Mirrors the fancy
/// `do_replace` closure in `super::replace_inner`: builds the OTP `do_mlist`
/// prefix/replacement/tail segment sequence over raw subject bytes.
pub(super) fn replace(
    prog: &Pcre2Program,
    subject: &[u8],
    repl: &[u8],
    opts: &ReplaceOptions,
) -> Option<ReplaceSegments> {
    let mut segs = ReplaceSegments::default();
    if opts.global {
        let mut pos = 0usize;
        let mut seg_start = 0usize;
        let mut matched = false;
        while pos <= subject.len() {
            let Some(spans) = spans_at(prog, subject, pos) else {
                break;
            };
            let Some((mstart, mend)) = spans[0] else {
                break;
            };
            matched = true;
            segs.prefixes.push(subject[seg_start..mstart].to_vec());
            segs.replacements
                .push(expand_replacement(repl, subject, &spans));
            seg_start = mend;
            if mstart == mend {
                match next_char_pos(subject, mend, prog.unicode) {
                    Some(n) => pos = n,
                    None => break,
                }
            } else {
                pos = mend;
            }
        }
        if !matched {
            return None;
        }
        segs.tail = subject[seg_start..].to_vec();
        Some(segs)
    } else {
        let spans = spans_at(prog, subject, 0)?;
        let (mstart, mend) = spans[0]?;
        segs.prefixes.push(subject[..mstart].to_vec());
        segs.replacements
            .push(expand_replacement(repl, subject, &spans));
        segs.tail = subject[mend..].to_vec();
        Some(segs)
    }
}

/// Expand an OTP replacement template against one match's spans. Same grammar as
/// `super::expand_replacement` (`&`, `\N`, `\gN`, `\g{N}`, `\\`), but group
/// contents come from raw-byte spans indexed positionally (OTP's replacement
/// grammar references groups by NUMBER only, so no name lookup is needed).
fn expand_replacement(template: &[u8], subject: &[u8], spans: &Spans) -> Vec<u8> {
    let group = |n: usize| -> &[u8] {
        match spans.get(n).copied().flatten() {
            Some((s, e)) => &subject[s..e],
            None => &[],
        }
    };
    let mut out = Vec::with_capacity(template.len());
    let mut i = 0;
    while i < template.len() {
        match template[i] {
            b'&' => {
                out.extend_from_slice(group(0));
                i += 1;
            }
            b'\\' if i + 1 < template.len() => {
                i += 1;
                match template[i] {
                    b'g' if i + 1 < template.len() && template[i + 1] == b'{' => {
                        i += 2;
                        let start = i;
                        while i < template.len() && template[i].is_ascii_digit() {
                            i += 1;
                        }
                        if i < template.len() && template[i] == b'}' {
                            if let Some(n) = std::str::from_utf8(&template[start..i])
                                .ok()
                                .and_then(|s| s.parse::<usize>().ok())
                            {
                                out.extend_from_slice(group(n));
                            }
                            i += 1;
                        } else {
                            out.push(b'\\');
                            out.push(b'g');
                            out.push(b'{');
                            out.extend_from_slice(&template[start..i]);
                        }
                    }
                    b'g' if i + 1 < template.len() && template[i + 1].is_ascii_digit() => {
                        i += 1;
                        let start = i;
                        while i < template.len() && template[i].is_ascii_digit() {
                            i += 1;
                        }
                        if let Some(n) = std::str::from_utf8(&template[start..i])
                            .ok()
                            .and_then(|s| s.parse::<usize>().ok())
                        {
                            out.extend_from_slice(group(n));
                        }
                    }
                    d @ b'1'..=b'9' => {
                        out.extend_from_slice(group((d - b'0') as usize));
                        i += 1;
                    }
                    other => {
                        out.push(other);
                        i += 1;
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// re:split
// ---------------------------------------------------------------------------

/// `re:split` part collection for a PCRE2-backed MP. Mirrors the fancy
/// `do_split` closure in `super::split_inner`, including the OTP `{0,true,0}`
/// degenerate-empty-match skip, the `parts` limit, and `trim`.
pub(super) fn split(prog: &Pcre2Program, subject: &[u8], opts: &SplitOptions) -> Vec<SplitPart> {
    use super::PartsLimit;
    let max_splits = match opts.parts {
        PartsLimit::Unlimited => usize::MAX,
        PartsLimit::Max(n) => n.saturating_sub(1),
    };
    let mut parts: Vec<SplitPart> = Vec::new();
    let mut pos = 0usize;
    let mut seg_start = 0usize;
    let mut split_count = 0usize;

    while split_count < max_splits && pos <= subject.len() {
        let Some(spans) = spans_at(prog, subject, pos) else {
            break;
        };
        let Some((mstart, mend)) = spans[0] else {
            break;
        };
        let kept = &subject[seg_start..mstart];

        let group_count = spans.len().saturating_sub(1);
        let mut groups: Vec<Vec<u8>> = Vec::with_capacity(group_count);
        let mut all_groups_empty = true;
        for span in spans.iter().skip(1) {
            match *span {
                Some((s, e)) => {
                    if e > s {
                        all_groups_empty = false;
                    }
                    groups.push(subject[s..e].to_vec());
                }
                None => groups.push(Vec::new()),
            }
        }

        let degenerate = kept.is_empty() && all_groups_empty && mstart == mend;
        if !degenerate {
            parts.push(SplitPart {
                keep: kept.to_vec(),
                groups,
            });
            split_count += 1;
            seg_start = mend;
        }

        if mstart == mend {
            match next_char_pos(subject, mend, prog.unicode) {
                Some(n) => pos = n,
                None => break,
            }
        } else {
            pos = mend;
        }
    }

    parts.push(SplitPart {
        keep: subject[seg_start..].to_vec(),
        groups: Vec::new(),
    });

    if opts.trim {
        while parts.last().map(SplitPart::is_all_empty).unwrap_or(false) {
            parts.pop();
        }
    }
    parts
}
