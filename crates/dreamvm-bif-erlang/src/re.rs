//! `re:` module BIFs.
//!
//! OTP's `re` is a PCRE2 wrapper (`erts/emulator/beam/erl_bif_re.c`).
//! `re.beam` cannot be IR-lowered by DREAM (uses `bs_get_float2`, opcode
//! 118), so the user-module bodies are all `erlang:nif_error(undef)` stubs.
//! Native BIFs are required.
//!
//! DREAM backs `re` with the Rust `regex` crate, an RE2-style engine.
//! Differences vs OTP's PCRE2:
//!
//! - **No lookahead / lookbehind / backreferences.** A pattern using any
//!   of these returns `{error, _}` from `re:compile/2`, matching OTP's
//!   error-shape contract (just with a different reason string).
//! - **Subject is interpreted as a UTF-8 binary or charlist.**
//! - **PCRE2-only options (`dupnames`, `dollar_endonly`, `bsr_*`, `ucp`)
//!   are accepted and silently discarded** because the `regex` crate has
//!   no equivalent.  A `tracing::warn!` fires once per option encounter.
//!
//! Compiled patterns are stored as a `Repr::Resource` wrapping a
//! [`CompiledRegex`] (`Arc<Regex>`). OTP's MP shape is a 5-tuple
//! `{re_pattern, _, _, _, BinaryBlob}`; DREAM uses a resource because the
//! compiled regex has no faithful Erlang-term representation and would
//! need to be re-compiled on every use otherwise. Callers that pattern-
//! match the OTP MP shape (rare; mostly internal to `re.erl`) would not
//! work, but `Elixir.Regex` and `Elixir.Logger.Formatter` treat the MP
//! as opaque.
//!
//! ## Option coverage (OTP 29 / `erl_bif_re.c` lines 446-532)
//!
//! | OTP option        | Mapping                                              |
//! |-------------------|------------------------------------------------------|
//! | `caseless`        | `RegexBuilder::case_insensitive(true)`               |
//! | `multiline`       | `RegexBuilder::multi_line(true)`                     |
//! | `dotall`          | `RegexBuilder::dot_matches_new_line(true)`           |
//! | `extended`        | `RegexBuilder::ignore_whitespace(true)`              |
//! | `unicode`         | `RegexBuilder::unicode(true)` (already the default)  |
//! | `ungreedy`        | `RegexBuilder::swap_greed(true)`                     |
//! | `anchored`        | prepend `\A` to pattern (force start-of-string)      |
//! | `no_auto_capture` | rewrite unnamed `(` to `(?:` non-capturing form      |
//! | `firstline`       | prepend `(?m)\A` (match only in the first line)      |
//! | `dupnames`        | PCRE2-only -- accepted, discarded, tracing warn      |
//! | `dollar_endonly`  | PCRE2-only -- accepted, discarded, tracing warn      |
//! | `bsr_anycrlf`     | PCRE2-only -- accepted, discarded, tracing warn      |
//! | `bsr_unicode`     | PCRE2-only -- accepted, discarded, tracing warn      |
//! | `ucp`             | PCRE2-only -- accepted, discarded, tracing warn      |

use std::any::Any;
use std::sync::Arc;

use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Repr, ResourceRef, Term};
use regex::bytes::Regex;

/// Compiled-regex resource backing `Repr::Resource` for `re:compile/2` output.
struct CompiledRegex {
    regex: Regex,
}

impl CompiledRegex {
    fn new(regex: Regex) -> Arc<Self> {
        Arc::new(Self { regex })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<CompiledRegex>())
    }
}

impl ErasedResource for CompiledRegex {
    fn is_closed(&self) -> bool {
        false
    }
    fn force_close(&self) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Borrow the compiled regex inside a `Repr::Resource(CompiledRegex)` term.
///
/// Returns `None` if `term` is not a CompiledRegex resource. The borrow is
/// tied to `term`'s lifetime; no `Arc` clone or Regex clone is needed -- the
/// caller's stack frame keeps `term` alive for the duration of the helper
/// call.
///
/// Iter-54 (post-iter-52 issues queue): the previous shape returned
/// `Arc<CompiledRegex>` via a `regex::Regex` clone per call -- cheap (regex
/// crate's internal `Arc`) but not free. The closure form below skips the
/// clone entirely. Hot path: a `Logger.Formatter`-style pre-compiled MP
/// invoked once per log call.
fn with_regex<F, R>(term: &Term, f: F) -> Option<R>
where
    F: FnOnce(&Regex) -> R,
{
    let Repr::Resource(res) = &term.0 else {
        return None;
    };
    if res.type_name() != std::any::type_name::<CompiledRegex>() {
        return None;
    }
    let any_ref: &dyn Any = res.as_erased_any();
    let cr = any_ref.downcast_ref::<CompiledRegex>()?;
    Some(f(&cr.regex))
}

/// Extract a UTF-8 string from a Term that is either a binary or a charlist.
fn term_to_string(term: &Term) -> Option<String> {
    match &term.0 {
        Repr::Binary(bytes) => std::str::from_utf8(bytes).ok().map(|s| s.to_owned()),
        Repr::Nil => Some(String::new()),
        Repr::Cons(_) => {
            let mut s = String::new();
            let mut cur = term.clone();
            loop {
                match cur.into_repr() {
                    Repr::Nil => break,
                    Repr::Cons(cell) => {
                        let (head, tail) = *cell;
                        let cp = match &head.0 {
                            Repr::Int(n) if (0..=0x10FFFF).contains(n) => {
                                char::from_u32(*n as u32)?
                            }
                            _ => return None,
                        };
                        s.push(cp);
                        cur = tail;
                    }
                    _ => return None,
                }
            }
            Some(s)
        }
        _ => None,
    }
}

fn term_to_bytes(term: &Term) -> Option<Vec<u8>> {
    match &term.0 {
        Repr::Binary(bytes) => Some(bytes.clone()),
        Repr::Nil => Some(Vec::new()),
        Repr::Cons(_) => term_to_string(term).map(String::into_bytes),
        _ => None,
    }
}

fn atom_named(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

fn ok_tuple(value: Term) -> Term {
    Term(Repr::Tuple(vec![atom_named("ok"), value]))
}

fn error_tuple(reason: Term) -> Term {
    Term(Repr::Tuple(vec![atom_named("error"), reason]))
}

// ---------------------------------------------------------------------------
// re:compile/{1,2}
// ---------------------------------------------------------------------------

/// `re:compile(Pattern) -> {ok, MP} | {error, Reason}`.
#[dreamvm_bif_macro::bif(module = "re", name = "compile", arity = 1, cost = 10)]
pub fn bif_re_compile_1(pattern: Term) -> Result<Term, Exception> {
    compile_inner(&pattern, &Term::nil())
}

/// `re:compile(Pattern, Options) -> {ok, MP} | {error, Reason}`.
///
/// All OTP 29 compile-time options are accepted.  Supported options:
/// - `unicode` -- `RegexBuilder::unicode(true)` (RE2 already defaults to UTF-8).
/// - `caseless` -- `RegexBuilder::case_insensitive(true)`.
/// - `multiline` -- `RegexBuilder::multi_line(true)`.
/// - `dotall` -- `RegexBuilder::dot_matches_new_line(true)`.
/// - `extended` -- `RegexBuilder::ignore_whitespace(true)`.
/// - `ungreedy` -- `RegexBuilder::swap_greed(true)`.
/// - `anchored` -- prepend `\A` to force a start-of-string match.
/// - `no_auto_capture` -- rewrite unnamed `(` groups to `(?:` non-capturing form.
/// - `firstline` -- prepend `(?m)\A` to restrict to the first line.
///
/// PCRE2-only options (`dupnames`, `dollar_endonly`, `bsr_anycrlf`,
/// `bsr_unicode`, `ucp`) are accepted and discarded with a `tracing::warn!`.
///
/// Unrecognised options return `{error, badopt}`.
#[dreamvm_bif_macro::bif(module = "re", name = "compile", arity = 2, cost = 10)]
pub fn bif_re_compile_2(pattern: Term, options: Term) -> Result<Term, Exception> {
    compile_inner(&pattern, &options)
}

// ---------------------------------------------------------------------------
// Compile option parsing
// ---------------------------------------------------------------------------

/// Flags derived from `re:compile/2` options.  Builder-level flags map
/// directly onto `RegexBuilder` setters; pattern-prefix flags require a
/// source rewrite before building.
#[derive(Debug, Default)]
struct CompileFlags {
    // RegexBuilder setters
    case_insensitive: bool,
    multi_line: bool,
    dot_matches_new_line: bool,
    ignore_whitespace: bool,
    unicode: bool,
    swap_greed: bool,
    // Pattern rewrites (applied before handing the string to RegexBuilder)
    anchored: bool,       // prepend `\A`
    no_auto_capture: bool, // rewrite unnamed `(` to `(?:`
    firstline: bool,      // prepend `(?m)\A` (first-line-only anchor)
}

/// Parse `re:compile/2` options into [`CompileFlags`].
///
/// Returns `None` if an unrecognised option is encountered (caller should
/// return `{error, badopt}` to the caller).
///
/// PCRE2-only options (`dupnames`, `dollar_endonly`, `bsr_anycrlf`,
/// `bsr_unicode`, `ucp`) are accepted and silently discarded after a
/// `tracing::warn!`.  They cannot be expressed in the `regex` crate and
/// would change the compile result only in multi-tenant / unusual-newline
/// scenarios that DREAM does not support at v0.6.
///
/// OTP source: `erts/emulator/beam/erl_bif_re.c`, lines 446-532 (OTP 29).
fn parse_compile_options(options: &Term) -> Option<CompileFlags> {
    let mut f = CompileFlags::default();
    let mut cur = options.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => return Some(f),
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                match &head.0 {
                    Repr::Atom(a) => match a.atom().as_str() {
                        "caseless" => f.case_insensitive = true,
                        "multiline" => f.multi_line = true,
                        "dotall" => f.dot_matches_new_line = true,
                        "extended" => f.ignore_whitespace = true,
                        "unicode" => f.unicode = true,
                        "ungreedy" => f.swap_greed = true,
                        "anchored" => f.anchored = true,
                        "no_auto_capture" => f.no_auto_capture = true,
                        "firstline" => f.firstline = true,
                        // PCRE2-only -- accepted, discarded.
                        "dupnames" => {
                            tracing::warn!(
                                "re:compile option `dupnames` is PCRE2-only and \
                                 has no effect in DREAM (regex crate is RE2-style)"
                            );
                        }
                        "dollar_endonly" => {
                            tracing::warn!(
                                "re:compile option `dollar_endonly` is PCRE2-only \
                                 and has no effect in DREAM"
                            );
                        }
                        "bsr_anycrlf" => {
                            tracing::warn!(
                                "re:compile option `bsr_anycrlf` is PCRE2-only \
                                 and has no effect in DREAM"
                            );
                        }
                        "bsr_unicode" => {
                            tracing::warn!(
                                "re:compile option `bsr_unicode` is PCRE2-only \
                                 and has no effect in DREAM"
                            );
                        }
                        "ucp" => {
                            tracing::warn!(
                                "re:compile option `ucp` is PCRE2-only \
                                 and has no effect in DREAM"
                            );
                        }
                        // Silently accepted at compile time (only meaningful
                        // at run/match time or as metadata).
                        "newline" => {}
                        _ => return None,
                    },
                    Repr::Tuple(elems) if elems.len() == 2 => {
                        if let Repr::Atom(a) = &elems[0].0 {
                            match a.atom().as_str() {
                                "newline" | "return" | "capture" => {}
                                _ => return None,
                            }
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Rewrite unnamed capturing groups `(...)` to non-capturing `(?:...)`.
///
/// Walks the pattern character-by-character, tracking:
/// - `\` escape: the next character is literal -- skip it.
/// - `[...]` character class: `(` inside a class is literal -- skip until `]`.
/// - `(?` at the start of a group: already a flag/non-capturing group -- leave alone.
/// - bare `(`: rewrite to `(?:`.
///
/// Named groups `(?P<name>...)` and `(?<name>...)` start with `(?`, so they
/// are untouched.  The result is a new `String`; the original is consumed.
///
/// This mirrors PCRE2's `PCRE2_NO_AUTO_CAPTURE` behaviour as described in
/// OTP stdlib re docs ("disables the use of numbered capturing parentheses
/// in the pattern") -- only unnamed groups are demoted; named captures are
/// preserved.
fn rewrite_no_auto_capture(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;

    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                // Escape: pass through the backslash and the next char verbatim.
                out.push(ch);
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push(ch);
                // Handle `[^` and `[]` (bracket as first char) so they don't
                // confuse the `]` detection.
                if chars.peek() == Some(&'^') {
                    out.push(chars.next().unwrap());
                }
                if chars.peek() == Some(&']') {
                    out.push(chars.next().unwrap());
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(ch);
            }
            '(' if !in_class => {
                // Peek at the next character to decide if this is already a
                // special group form `(?...`.
                if chars.peek() == Some(&'?') {
                    // Already a flag/non-capturing/named group -- pass through.
                    out.push(ch);
                } else {
                    // Bare capturing group: demote to non-capturing.
                    out.push('(');
                    out.push('?');
                    out.push(':');
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

fn compile_inner(pattern: &Term, options: &Term) -> Result<Term, Exception> {
    let pattern_str = match term_to_string(pattern) {
        Some(s) => s,
        None => return Err(Exception::badarg_no_interner()),
    };
    let flags = match parse_compile_options(options) {
        Some(f) => f,
        None => return Ok(error_tuple(atom_named("badopt"))),
    };

    // Pattern rewrites are applied in order: no_auto_capture first (on the
    // original source), then anchoring prefixes on top.
    let mut pat = if flags.no_auto_capture {
        rewrite_no_auto_capture(&pattern_str)
    } else {
        pattern_str
    };

    // `anchored` forces a start-of-string match (`\A`).
    // `firstline` restricts the match to the first line (`(?m)\A`).
    // Both can be set simultaneously; `firstline` alone already anchors.
    // OTP erl_bif_re.c line 447: `po->compile |= PCRE2_ANCHORED` (both
    // compile and match); line 487: `po->compile |= PCRE2_FIRSTLINE`.
    if flags.anchored {
        pat = format!("\\A{pat}");
    } else if flags.firstline {
        // (?m) makes ^ / $ per-line; \A is start-of-string (first line only).
        pat = format!("(?m)\\A{pat}");
    }

    let mut builder = regex::bytes::RegexBuilder::new(&pat);
    builder.case_insensitive(flags.case_insensitive);
    builder.multi_line(flags.multi_line);
    builder.dot_matches_new_line(flags.dot_matches_new_line);
    builder.ignore_whitespace(flags.ignore_whitespace);
    builder.unicode(flags.unicode);
    builder.swap_greed(flags.swap_greed);

    match builder.build() {
        Ok(re) => {
            let mp = Term(Repr::Resource(CompiledRegex::new(re).into_resource_ref()));
            Ok(ok_tuple(mp))
        }
        Err(e) => Ok(error_tuple(Term::binary(e.to_string().into_bytes()))),
    }
}

// ---------------------------------------------------------------------------
// re:import/1
// ---------------------------------------------------------------------------

/// `re:import(Exported) -> mp()`.
///
/// OTP's `re:import/1` takes a 5-tuple produced by `re:export/1`:
/// `{re_exported_pattern, HeaderBin, OrigBin, OrigOpts, EncodedBin}`
/// where `OrigBin` is the original regex source and `OrigOpts` is the
/// compile-options list. Per `erl_bif_re.c::re_export_1` (line 694) the
/// exported tuple carries the source string explicitly so a foreign node
/// can re-compile against its local PCRE version. DREAM re-compiles via
/// the same `compile_inner` path used by `re:compile/2`; the encoded
/// PCRE blob is ignored (Rust `regex` is RE2-shaped, not PCRE).
///
/// Phoenix's `Phoenix.Endpoint.Supervisor:build_url/2` reaches this via
/// the literal `~r"[^:]:\d"`. Elixir 1.19.4 compiled against OTP 27
/// embeds the regex as `{re_exported_pattern, ...}`, and
/// `Elixir.Regex.safe_run/3`'s fallback path calls `:re.import/1` on
/// non-`{re_pattern, ...}` shapes (`lib/elixir/lib/regex.ex::safe_run/3`).
///
/// Returns the same `mp()` resource shape as `re:compile/2`. Raises
/// `error:badarg` if the input is not a 5-tuple with the expected head
/// atom or the unwrapped pattern/options fail to compile.
#[dreamvm_bif_macro::bif(module = "re", name = "import", arity = 1, cost = 10)]
pub fn bif_re_import_1(exported: Term) -> Result<Term, Exception> {
    let Repr::Tuple(elems) = &exported.0 else {
        return Err(Exception::badarg_no_interner());
    };
    if elems.len() != 5 {
        return Err(Exception::badarg_no_interner());
    }
    let Repr::Atom(head) = &elems[0].0 else {
        return Err(Exception::badarg_no_interner());
    };
    if head.atom().as_str() != "re_exported_pattern" {
        return Err(Exception::badarg_no_interner());
    }
    // tpl[2] = OrigBin, tpl[3] = OrigOpts (1-indexed in C; here 0-indexed Vec
    // so index 2 / 3 -- the head atom is at index 0).
    //
    // Strip the `:export` option from the recorded opts: it tells re:compile
    // to PRODUCE an exportable pattern (per Elixir's `Regex.__escape__/1` in
    // `lib/elixir/lib/regex.ex:1054`, which calls
    // `:re.compile(source, [:export] ++ opts)` at AST-escape time). Re-
    // compiling here is the inverse direction -- we want a plain mp -- so
    // `:export` would be inappropriate and our `parse_compile_options`
    // rejects it as unknown.
    let pattern = &elems[2];
    let options = strip_export_option(&elems[3]);
    let compiled = compile_inner(pattern, &options)?;
    match &compiled.0 {
        Repr::Tuple(parts) if parts.len() == 2 => match &parts[0].0 {
            // {ok, MP} -> MP
            Repr::Atom(a) if a.atom().as_str() == "ok" => Ok(parts[1].clone()),
            // {error, _} -> badarg (OTP's re_import_1 likewise raises
            // badarg on decode failure; same external shape).
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Walk an Erlang options list and drop any element that is the atom
/// `export`. Returns a freshly-built list of the surviving options. Any
/// non-list term passes through unchanged (compile_inner will surface
/// the badarg).
fn strip_export_option(options: &Term) -> Term {
    let mut kept: Vec<Term> = Vec::new();
    let mut cur = options.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                let drop = matches!(&head.0, Repr::Atom(a) if a.atom().as_str() == "export");
                if !drop {
                    kept.push(head);
                }
                cur = tail;
            }
            other => return Term(other),
        }
    }
    kept.into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term(Repr::Cons(Box::new((t, acc)))))
}

// ---------------------------------------------------------------------------
// re:run/{2,3}
// ---------------------------------------------------------------------------

/// `re:run(Subject, RE) -> match | {match, [...]} | nomatch`.
#[dreamvm_bif_macro::bif(module = "re", name = "run", arity = 2, cost = 10)]
pub fn bif_re_run_2(subject: Term, re: Term) -> Result<Term, Exception> {
    run_inner(&subject, &re, &Term::nil())
}

/// `re:run(Subject, RE, Options) -> match | {match, [...]} | nomatch`.
///
/// Supported options:
/// - `global` -- find all matches, return list of capture-lists.
/// - `{capture, Spec}` / `{capture, Spec, Type}` -- pick groups + format.
///   Spec: `all`, `first`, `none`, `all_but_first`, or a list of group
///   identifiers (atoms = names, ints = indexes).
///   Type: `index` (default, `{Start, Length}`), `binary`, `list`.
#[dreamvm_bif_macro::bif(module = "re", name = "run", arity = 3, cost = 10)]
pub fn bif_re_run_3(subject: Term, re: Term, options: Term) -> Result<Term, Exception> {
    run_inner(&subject, &re, &options)
}

fn run_inner(subject: &Term, re: &Term, options: &Term) -> Result<Term, Exception> {
    let subject_bytes = match term_to_bytes(subject) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    let opts = parse_run_options(options);

    // Path A: `re` is a compiled MP (Resource). Use the regex by borrow --
    // no Arc/Regex clone needed. This is the hot path (a pre-compiled MP
    // invoked once per log call).
    if let Some(result) = with_regex(re, |rgx| run_with_regex(rgx, &subject_bytes, &opts)) {
        return Ok(result);
    }

    // Path B: `re` is a raw pattern (binary or charlist). Compile on the fly
    // (OTP supports this shape). A bad pattern degrades to `nomatch` per
    // OTP's `re:run` contract.
    let pattern_str = match term_to_string(re) {
        Some(s) => s,
        None => return Err(Exception::badarg_no_interner()),
    };
    let regex = match Regex::new(&pattern_str) {
        Ok(r) => r,
        Err(_) => return Ok(atom_named("nomatch")),
    };
    Ok(run_with_regex(&regex, &subject_bytes, &opts))
}

fn run_with_regex(regex: &Regex, subject_bytes: &[u8], opts: &RunOptions) -> Term {
    if opts.global {
        let mut matches: Vec<Term> = Vec::new();
        for caps in regex.captures_iter(subject_bytes) {
            matches.push(build_captures_term(&caps, opts));
        }
        if matches.is_empty() {
            atom_named("nomatch")
        } else {
            let list = matches
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, m| Term(Repr::Cons(Box::new((m, acc)))));
            Term(Repr::Tuple(vec![atom_named("match"), list]))
        }
    } else {
        match regex.captures(subject_bytes) {
            Some(caps) => {
                if matches!(opts.capture_spec, CaptureSpec::None) {
                    atom_named("match")
                } else {
                    let captures_term = build_captures_term(&caps, opts);
                    Term(Repr::Tuple(vec![atom_named("match"), captures_term]))
                }
            }
            None => atom_named("nomatch"),
        }
    }
}

#[derive(Debug, Default)]
struct RunOptions {
    capture_spec: CaptureSpec,
    capture_type: CaptureType,
    global: bool,
}

#[derive(Debug, Default, Clone)]
enum CaptureSpec {
    #[default]
    All,
    First,
    None,
    AllButFirst,
    Named(Vec<CaptureKey>),
}

#[derive(Debug, Clone)]
enum CaptureKey {
    Name(String),
    Index(usize),
}

#[derive(Debug, Default, Clone, Copy)]
enum CaptureType {
    #[default]
    Index,
    Binary,
    List,
}

fn parse_run_options(options: &Term) -> RunOptions {
    let mut out = RunOptions::default();
    let mut cur = options.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => return out,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                match &head.0 {
                    Repr::Atom(a) => {
                        if a.atom().as_str() == "global" {
                            out.global = true;
                        }
                    }
                    Repr::Tuple(elems) => match elems.as_slice() {
                        [k, v] => {
                            if let Repr::Atom(a) = &k.0
                                && a.atom().as_str() == "capture"
                            {
                                out.capture_spec = parse_capture_spec(v);
                            }
                        }
                        [k, v, t] => {
                            if let Repr::Atom(a) = &k.0
                                && a.atom().as_str() == "capture"
                            {
                                out.capture_spec = parse_capture_spec(v);
                                out.capture_type = parse_capture_type(t);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
                cur = tail;
            }
            _ => return out,
        }
    }
}

fn parse_capture_spec(term: &Term) -> CaptureSpec {
    match &term.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "all" => CaptureSpec::All,
            "first" => CaptureSpec::First,
            "none" => CaptureSpec::None,
            "all_but_first" => CaptureSpec::AllButFirst,
            "all_names" => CaptureSpec::All,
            _ => CaptureSpec::All,
        },
        Repr::Nil | Repr::Cons(_) => {
            let mut keys = Vec::new();
            let mut cur = term.clone();
            while let Repr::Cons(cell) = cur.into_repr() {
                let (head, tail) = *cell;
                match &head.0 {
                    Repr::Atom(a) => keys.push(CaptureKey::Name(a.atom().as_str().to_owned())),
                    Repr::Int(n) if *n >= 0 => keys.push(CaptureKey::Index(*n as usize)),
                    Repr::Binary(b) => {
                        if let Ok(s) = std::str::from_utf8(b) {
                            keys.push(CaptureKey::Name(s.to_owned()));
                        }
                    }
                    _ => {}
                }
                cur = tail;
            }
            CaptureSpec::Named(keys)
        }
        _ => CaptureSpec::All,
    }
}

fn parse_capture_type(term: &Term) -> CaptureType {
    if let Repr::Atom(a) = &term.0 {
        match a.atom().as_str() {
            "binary" => CaptureType::Binary,
            "list" => CaptureType::List,
            _ => CaptureType::Index,
        }
    } else {
        CaptureType::Index
    }
}

fn build_captures_term(caps: &regex::bytes::Captures<'_>, opts: &RunOptions) -> Term {
    let mut results: Vec<Term> = Vec::new();
    match &opts.capture_spec {
        CaptureSpec::None => return Term::nil(),
        CaptureSpec::All => {
            for i in 0..caps.len() {
                results.push(format_capture(caps.get(i), opts.capture_type));
            }
        }
        CaptureSpec::First => {
            results.push(format_capture(caps.get(0), opts.capture_type));
        }
        CaptureSpec::AllButFirst => {
            for i in 1..caps.len() {
                results.push(format_capture(caps.get(i), opts.capture_type));
            }
        }
        CaptureSpec::Named(keys) => {
            for k in keys {
                let m = match k {
                    CaptureKey::Name(name) => caps.name(name),
                    CaptureKey::Index(idx) => {
                        if *idx < caps.len() {
                            caps.get(*idx)
                        } else {
                            None
                        }
                    }
                };
                results.push(format_capture(m, opts.capture_type));
            }
        }
    }
    results
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term(Repr::Cons(Box::new((t, acc)))))
}

fn format_capture(m: Option<regex::bytes::Match<'_>>, ty: CaptureType) -> Term {
    match m {
        Some(mat) => match ty {
            CaptureType::Index => Term(Repr::Tuple(vec![
                Term::int(mat.start() as i64),
                Term::int((mat.end() - mat.start()) as i64),
            ])),
            CaptureType::Binary => Term::binary(mat.as_bytes().to_vec()),
            CaptureType::List => {
                let s = String::from_utf8_lossy(mat.as_bytes());
                s.chars().rev().fold(Term::nil(), |acc, c| {
                    Term(Repr::Cons(Box::new((Term::int(c as i64), acc))))
                })
            }
        },
        None => match ty {
            CaptureType::Index => Term(Repr::Tuple(vec![Term::int(-1), Term::int(0)])),
            CaptureType::Binary => Term::binary(Vec::new()),
            CaptureType::List => Term::nil(),
        },
    }
}

// ---------------------------------------------------------------------------
// re:inspect/2 -- introspect compiled regex; needed by Elixir.Regex.
// ---------------------------------------------------------------------------

/// `re:inspect(MP, namelist) -> {namelist, [Names]}`.
#[dreamvm_bif_macro::bif(module = "re", name = "inspect", arity = 2, cost = 1)]
pub fn bif_re_inspect_2(mp: Term, key: Term) -> Result<Term, Exception> {
    let key_str = match &key.0 {
        Repr::Atom(a) => a.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let result = with_regex(&mp, |rgx| {
        if key_str == "namelist" {
            let names: Vec<Term> = rgx
                .capture_names()
                .flatten()
                .map(|n| Term::binary(n.as_bytes().to_vec()))
                .collect();
            let list = names
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, t| Term(Repr::Cons(Box::new((t, acc)))));
            Ok(Term(Repr::Tuple(vec![atom_named("namelist"), list])))
        } else {
            Err(Exception::badarg_no_interner())
        }
    });
    match result {
        Some(r) => r,
        None => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }
    fn bin(s: &str) -> Term {
        Term::binary(s.as_bytes().to_vec())
    }
    fn list(items: Vec<Term>) -> Term {
        items
            .into_iter()
            .rev()
            .fold(Term::nil(), |acc, t| Term(Repr::Cons(Box::new((t, acc)))))
    }
    fn ok_tag() -> &'static str {
        "ok"
    }

    #[test]
    fn compile_simple_pattern_returns_ok_mp() {
        let r = bif_re_compile_1_inner(bin(r"^hello$")).unwrap();
        match &r.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == ok_tag()));
                assert!(matches!(&elems[1].0, Repr::Resource(_)));
            }
            _ => panic!("expected {{ok, MP}}, got {:?}", r),
        }
    }

    #[test]
    fn compile_invalid_pattern_returns_error() {
        let r = bif_re_compile_1_inner(bin(r"[unclosed")).unwrap();
        match &r.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "error"));
            }
            _ => panic!("expected {{error, _}}, got {:?}", r),
        }
    }

    #[test]
    fn compile_with_caseless_option_matches_case_insensitive() {
        let opts = list(vec![atom("caseless")]);
        let r = bif_re_compile_2_inner(bin("hello"), opts).unwrap();
        let mp = match &r.0 {
            Repr::Tuple(elems) => elems[1].clone(),
            _ => panic!(),
        };
        let run = bif_re_run_2_inner(bin("HELLO"), mp).unwrap();
        match &run.0 {
            Repr::Tuple(elems) => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "match"));
            }
            _ => panic!("expected match, got {:?}", run),
        }
    }

    #[test]
    fn run_returns_nomatch_when_pattern_absent() {
        let r = bif_re_run_2_inner(bin("abc"), bin("xyz")).unwrap();
        assert!(matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "nomatch"));
    }

    #[test]
    fn run_global_returns_match_list() {
        let r = bif_re_run_3_inner(
            bin("foo bar foo baz foo"),
            bin("foo"),
            list(vec![atom("global")]),
        )
        .unwrap();
        match &r.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "match"));
                // Three matches expected.
                let mut count = 0;
                let mut cur = elems[1].clone();
                while let Repr::Cons(cell) = cur.into_repr() {
                    count += 1;
                    cur = cell.1;
                }
                assert_eq!(count, 3);
            }
            _ => panic!("expected {{match, [...]}}, got {:?}", r),
        }
    }

    #[test]
    fn run_named_captures_returns_index_tuples() {
        let opts = list(vec![
            atom("global"),
            Term(Repr::Tuple(vec![
                atom("capture"),
                list(vec![atom("head"), atom("tail")]),
            ])),
        ]);
        // Pattern with two named zero-width captures around a $word.
        let pattern = bin(r"(?<head>)\$[a-z]+(?<tail>)");
        let subject = bin("\n$time $msg\n");
        let r = bif_re_run_3_inner(subject, pattern, opts).unwrap();
        match &r.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "match"));
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn re_import_5tuple_recompiles_from_source_and_matches() {
        // Build a synthetic re_exported_pattern carrying the source
        // "hello" + an empty options list. The header and encoded blob
        // bytes are placeholders -- DREAM ignores them (Rust regex is
        // RE2, not PCRE) and re-compiles via the OrigBin/OrigOpts pair.
        let exported = Term(Repr::Tuple(vec![
            atom("re_exported_pattern"),
            bin("placeholder-header"),
            bin("hello"),
            Term::nil(),
            bin("placeholder-encoded-blob"),
        ]));
        let mp = bif_re_import_1_inner(exported).unwrap();
        assert!(matches!(&mp.0, Repr::Resource(_)));
        // Confirm the resource is a usable, real (matching) regex.
        let r = bif_re_run_2_inner(bin("say hello world"), mp).unwrap();
        match &r.0 {
            Repr::Tuple(elems) => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "match"));
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn re_import_respects_compile_options_in_4th_element() {
        // OrigOpts = [caseless] -- the re-compiled MP should match
        // case-insensitively.
        let exported = Term(Repr::Tuple(vec![
            atom("re_exported_pattern"),
            bin("placeholder-header"),
            bin("hello"),
            list(vec![atom("caseless")]),
            bin("placeholder-encoded-blob"),
        ]));
        let mp = bif_re_import_1_inner(exported).unwrap();
        let r = bif_re_run_2_inner(bin("HELLO"), mp).unwrap();
        match &r.0 {
            Repr::Tuple(elems) => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "match"));
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn re_import_strips_export_option_inherited_from_elixir_escape() {
        // Elixir's Regex.__escape__/1 calls
        // `:re.compile(source, [:export] ++ opts)`, so the embedded
        // exported tuple's OrigOpts contains `:export`. Compile_inner
        // would reject it as unsupported -- re:import must drop it
        // before re-compiling.
        let exported = Term(Repr::Tuple(vec![
            atom("re_exported_pattern"),
            bin("placeholder-header"),
            bin("hello"),
            list(vec![atom("export"), atom("caseless")]),
            bin("placeholder-encoded-blob"),
        ]));
        let mp = bif_re_import_1_inner(exported).expect("import must succeed despite :export");
        // The caseless option must still flow through.
        let r = bif_re_run_2_inner(bin("HELLO"), mp).unwrap();
        match &r.0 {
            Repr::Tuple(elems) => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "match"));
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn re_import_badarg_on_wrong_arity() {
        let bad = Term(Repr::Tuple(vec![atom("re_exported_pattern"), bin("hello")]));
        assert!(bif_re_import_1_inner(bad).is_err());
    }

    #[test]
    fn re_import_badarg_on_wrong_head_atom() {
        let bad = Term(Repr::Tuple(vec![
            atom("re_pattern"),
            bin("hdr"),
            bin("hello"),
            Term::nil(),
            bin("blob"),
        ]));
        assert!(bif_re_import_1_inner(bad).is_err());
    }

    // -----------------------------------------------------------------------
    // Option coverage tests (newly-implemented options)
    // -----------------------------------------------------------------------

    fn compile_with_opts(pat: &str, opts: Vec<Term>) -> Term {
        let mp_result = bif_re_compile_2_inner(bin(pat), list(opts)).unwrap();
        match &mp_result.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                match &elems[0].0 {
                    Repr::Atom(a) if a.atom().as_str() == "ok" => elems[1].clone(),
                    _ => panic!("compile returned non-ok: {:?}", mp_result),
                }
            }
            _ => panic!("unexpected compile result shape: {:?}", mp_result),
        }
    }

    fn matches(mp: Term, subject: &str) -> bool {
        let r = bif_re_run_2_inner(bin(subject), mp).unwrap();
        match &r.0 {
            Repr::Atom(a) if a.atom().as_str() == "nomatch" => false,
            Repr::Tuple(_) => true,
            _ => panic!("unexpected run result: {:?}", r),
        }
    }

    // anchored: pattern must match at the very start of the subject.
    // OTP erl_bif_re.c line 447: `po->compile |= PCRE2_ANCHORED`.
    #[test]
    fn anchored_option_forces_start_of_string_match() {
        let mp = compile_with_opts("abc", vec![atom("anchored")]);
        // Match at start: ok.
        assert!(matches(mp.clone(), "abcdef"));
        // Match NOT at start: must fail with anchored.
        assert!(!matches(mp, "xyzabc"));
    }

    #[test]
    fn anchored_option_without_anchored_matches_anywhere() {
        // Sanity: without anchored the same pattern matches in the middle.
        let mp = compile_with_opts("abc", vec![]);
        assert!(matches(mp, "xyzabc"));
    }

    // no_auto_capture: unnamed `(` groups become non-capturing `(?:...)`.
    // OTP erl_bif_re.c line 495: `po->compile |= PCRE2_NO_AUTO_CAPTURE`.
    #[test]
    fn no_auto_capture_unnamed_group_is_non_capturing() {
        // With no_auto_capture the unnamed group is NOT a capture; only group 0
        // (the whole match) is returned via `{capture, all}`.
        let mp = compile_with_opts("(hello) (world)", vec![atom("no_auto_capture")]);
        let r = bif_re_run_3_inner(
            bin("hello world"),
            mp,
            list(vec![Term(Repr::Tuple(vec![atom("capture"), atom("all")]))]),
        )
        .unwrap();
        // Should be {match, [FullMatch]} -- exactly one entry (no sub-captures).
        match &r.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "match"));
                let mut count = 0usize;
                let mut cur = elems[1].clone();
                while let Repr::Cons(cell) = cur.into_repr() {
                    count += 1;
                    cur = cell.1;
                }
                assert_eq!(count, 1, "expected exactly 1 capture (full match only)");
            }
            _ => panic!("expected {{match, [_]}}, got {:?}", r),
        }
    }

    #[test]
    fn no_auto_capture_named_groups_are_preserved() {
        // Named groups `(?P<name>...)` must survive no_auto_capture.
        let mp = compile_with_opts("(?P<word>[a-z]+)", vec![atom("no_auto_capture")]);
        let r = bif_re_run_3_inner(
            bin("hello"),
            mp,
            list(vec![Term(Repr::Tuple(vec![
                atom("capture"),
                list(vec![atom("word")]),
            ]))]),
        )
        .unwrap();
        match &r.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "match"));
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    // no_auto_capture must not mangle escaped parens or parens in char classes.
    #[test]
    fn no_auto_capture_ignores_escaped_parens_and_char_class_parens() {
        // `\(` is a literal paren -- must not be rewritten.
        // `[(]` is a char class containing `(` -- must not be rewritten.
        let mp = compile_with_opts(r"\([(]\)", vec![atom("no_auto_capture")]);
        // Pattern should match the literal string `(()`.
        // Actually: \( matches `(`, [(] matches `(`, \) matches `)` => matches `(()`.
        assert!(matches(mp.clone(), "(()"));
        assert!(!matches(mp, "abc"));
    }

    // ungreedy: quantifiers match as few characters as possible.
    // OTP erl_bif_re.c line 503: `po->compile |= PCRE2_UNGREEDY`.
    #[test]
    fn ungreedy_quantifier_matches_minimal() {
        // Without ungreedy, `a.*b` on "aXbYb" captures "aXbYb" (greedy).
        // With ungreedy it captures "aXb" (lazy).
        let mp_greedy = compile_with_opts("a.*b", vec![]);
        let mp_ungreedy = compile_with_opts("a.*b", vec![atom("ungreedy")]);

        let run = |mp: Term, subj: &str| -> usize {
            let r = bif_re_run_3_inner(
                bin(subj),
                mp,
                list(vec![Term(Repr::Tuple(vec![
                    atom("capture"),
                    atom("first"),
                    atom("binary"),
                ]))]),
            )
            .unwrap();
            match &r.0 {
                Repr::Tuple(elems) if elems.len() == 2 => {
                    let cur = elems[1].clone();
                    if let Repr::Cons(cell) = cur.into_repr()
                        && let Repr::Binary(b) = &cell.0 .0
                    {
                        return b.len();
                    }
                    0
                }
                _ => 0,
            }
        };

        let greedy_len = run(mp_greedy, "aXbYb");
        let ungreedy_len = run(mp_ungreedy, "aXbYb");
        assert!(
            greedy_len > ungreedy_len,
            "greedy={greedy_len} ungreedy={ungreedy_len}: ungreedy should be shorter"
        );
    }

    // firstline: pattern must match before or at the first newline.
    // OTP erl_bif_re.c line 487: `po->compile |= PCRE2_FIRSTLINE`.
    #[test]
    fn firstline_matches_before_first_newline() {
        let mp = compile_with_opts("foo", vec![atom("firstline")]);
        // "foo\nbar" -- foo appears in the first line: match.
        assert!(matches(mp.clone(), "foo\nbar"));
        // "bar\nfoo" -- foo only appears after the first newline: no match.
        assert!(!matches(mp, "bar\nfoo"));
    }

    // multiline: `^` / `$` match at line boundaries.
    // OTP erl_bif_re.c line 491: `po->compile |= PCRE2_MULTILINE`.
    #[test]
    fn multiline_caret_matches_after_newline() {
        let mp = compile_with_opts("^bar", vec![atom("multiline")]);
        assert!(matches(mp.clone(), "foo\nbar\nbaz"));
        assert!(!matches(mp, "foobar"));
    }

    // dotall: `.` matches `\n`.
    // OTP erl_bif_re.c line 479: `po->compile |= PCRE2_DOTALL`.
    #[test]
    fn dotall_dot_matches_newline() {
        let mp_no = compile_with_opts("a.b", vec![]);
        let mp_yes = compile_with_opts("a.b", vec![atom("dotall")]);
        assert!(!matches(mp_no, "a\nb"));
        assert!(matches(mp_yes, "a\nb"));
    }

    // extended: whitespace and `#` comments are ignored in the pattern.
    // OTP erl_bif_re.c line 483: `po->compile |= PCRE2_EXTENDED`.
    #[test]
    fn extended_whitespace_and_comments_ignored() {
        // The pattern has literal spaces and a comment -- both should be
        // stripped when `extended` is set.
        let mp = compile_with_opts("hel # greeting\nlo", vec![atom("extended")]);
        assert!(matches(mp.clone(), "hello"));
        assert!(!matches(mp, "hel lo"));
    }

    // dupnames: PCRE2-only, accepted and discarded.
    // OTP erl_bif_re.c line 499: `po->compile |= PCRE2_DUPNAMES`.
    #[test]
    fn dupnames_option_is_accepted_without_error() {
        // Can't actually test the semantic effect (regex crate forbids duplicate
        // names), but the option must not cause `{error, badopt}`.
        let r = bif_re_compile_2_inner(bin("hello"), list(vec![atom("dupnames")])).unwrap();
        // Result is {ok, _} (not {error, badopt}).
        match &r.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "ok"),
                    "expected ok, got {:?}",
                    r
                );
            }
            _ => panic!("expected 2-tuple, got {:?}", r),
        }
    }
}
