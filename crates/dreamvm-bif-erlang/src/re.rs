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
//!
//! Compiled patterns are stored as a `Repr::Resource` wrapping a
//! [`CompiledRegex`] (`Arc<Regex>`). OTP's MP shape is a 5-tuple
//! `{re_pattern, _, _, _, BinaryBlob}`; DREAM uses a resource because the
//! compiled regex has no faithful Erlang-term representation and would
//! need to be re-compiled on every use otherwise. Callers that pattern-
//! match the OTP MP shape (rare; mostly internal to `re.erl`) would not
//! work, but `Elixir.Regex` and `Elixir.Logger.Formatter` treat the MP
//! as opaque.

use std::any::Any;
use std::sync::Arc;

use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Repr, ResourceRef, Term};
use regex::bytes::Regex;

/// Reduction cost for `re:*` BIFs.
pub const RE_COST: u32 = 10;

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

fn unwrap_regex(term: &Term) -> Option<Arc<CompiledRegex>> {
    let Repr::Resource(res) = &term.0 else {
        return None;
    };
    if res.type_name() != std::any::type_name::<CompiledRegex>() {
        return None;
    }
    let any_ref: &dyn Any = res.as_erased_any();
    // `Arc::clone` not possible from `&dyn Any`; downcast to a &Arc... that
    // doesn't work because we hold the inner. Workaround: clone the regex
    // (cheap for typical patterns) so the caller owns a value. Acceptable
    // because the regex crate clones via Arc internally.
    any_ref.downcast_ref::<CompiledRegex>().map(|cr| {
        Arc::new(CompiledRegex {
            regex: cr.regex.clone(),
        })
    })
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
                match cur.0 {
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
/// Supported options:
/// - `unicode` -- default; subjects are UTF-8.
/// - `caseless` -- case-insensitive matching.
/// - `multiline` -- `^` / `$` match per-line.
/// - `dotall` -- `.` matches `\n`.
/// - `extended` -- ignore whitespace; `#` comments.
/// - `anchored`, `no_auto_capture`, `newline`, `{newline, _}`,
///   `{return, _}`, `{capture, _}` -- accepted, ignored at compile.
///
/// Unsupported options return `{error, badopt}`.
#[dreamvm_bif_macro::bif(module = "re", name = "compile", arity = 2, cost = 10)]
pub fn bif_re_compile_2(pattern: Term, options: Term) -> Result<Term, Exception> {
    compile_inner(&pattern, &options)
}

fn compile_inner(pattern: &Term, options: &Term) -> Result<Term, Exception> {
    let pattern_str = match term_to_string(pattern) {
        Some(s) => s,
        None => return Err(Exception::badarg_no_interner()),
    };
    let (flags, supported) = parse_compile_options(options);
    if !supported {
        return Ok(error_tuple(atom_named("badopt")));
    }
    let full_pattern = if flags.is_empty() {
        pattern_str
    } else {
        format!("(?{}){}", flags, pattern_str)
    };
    match Regex::new(&full_pattern) {
        Ok(re) => {
            let mp = Term(Repr::Resource(CompiledRegex::new(re).into_resource_ref()));
            Ok(ok_tuple(mp))
        }
        Err(e) => Ok(error_tuple(Term::binary(e.to_string().into_bytes()))),
    }
}

fn parse_compile_options(options: &Term) -> (String, bool) {
    let mut flags = String::new();
    let mut cur = options.clone();
    loop {
        match cur.0 {
            Repr::Nil => return (flags, true),
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                match &head.0 {
                    Repr::Atom(a) => match a.atom().as_str() {
                        "unicode" | "anchored" | "no_auto_capture" | "newline" | "ucp"
                        | "dollar_endonly" | "bsr_anycrlf" | "bsr_unicode" | "firstline" => {}
                        "caseless" => flags.push('i'),
                        "multiline" => flags.push('m'),
                        "dotall" => flags.push('s'),
                        "extended" => flags.push('x'),
                        _ => return (flags, false),
                    },
                    Repr::Tuple(elems) if elems.len() == 2 => {
                        if let Repr::Atom(a) = &elems[0].0 {
                            match a.atom().as_str() {
                                "newline" | "return" | "capture" => {}
                                _ => return (flags, false),
                            }
                        } else {
                            return (flags, false);
                        }
                    }
                    _ => return (flags, false),
                }
                cur = tail;
            }
            _ => return (flags, false),
        }
    }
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
    let regex = match unwrap_regex(re) {
        Some(r) => r,
        None => match term_to_string(re) {
            Some(s) => match Regex::new(&s) {
                Ok(r) => Arc::new(CompiledRegex { regex: r }),
                Err(_) => return Ok(atom_named("nomatch")),
            },
            None => return Err(Exception::badarg_no_interner()),
        },
    };
    let subject_bytes = match term_to_bytes(subject) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };

    let opts = parse_run_options(options);

    if opts.global {
        let mut matches: Vec<Term> = Vec::new();
        for caps in regex.regex.captures_iter(&subject_bytes) {
            matches.push(build_captures_term(&caps, &opts));
        }
        if matches.is_empty() {
            Ok(atom_named("nomatch"))
        } else {
            let list = matches
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, m| Term(Repr::Cons(Box::new((m, acc)))));
            Ok(Term(Repr::Tuple(vec![atom_named("match"), list])))
        }
    } else {
        match regex.regex.captures(&subject_bytes) {
            Some(caps) => {
                if matches!(opts.capture_spec, CaptureSpec::None) {
                    Ok(atom_named("match"))
                } else {
                    let captures_term = build_captures_term(&caps, &opts);
                    Ok(Term(Repr::Tuple(vec![atom_named("match"), captures_term])))
                }
            }
            None => Ok(atom_named("nomatch")),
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
        match cur.0 {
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
            while let Repr::Cons(cell) = cur.0 {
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
    let Some(re) = unwrap_regex(&mp) else {
        return Err(Exception::badarg_no_interner());
    };
    let key_str = match &key.0 {
        Repr::Atom(a) => a.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    if key_str == "namelist" {
        let names: Vec<Term> = re
            .regex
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
}
