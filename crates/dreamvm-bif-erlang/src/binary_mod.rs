//! `binary:` module BIFs.
//!
//! OTP's `binary.beam` exposes a set of NIF-backed primitives for binary
//! manipulation: `split`, `match`, `replace`, `copy`, `bin_to_list`, etc.
//! DREAM cannot autoload most of these (NIF stubs raise undef when their
//! Erlang body runs); native BIFs are required.
//!
//! ## Compiled patterns (`cp()`)
//!
//! OTP represents compiled patterns as `{Tag, MagicRef}` where `Tag` is
//! `bm` (Boyer-Moore, single-pattern) or `ac` (Aho-Corasick, multi-pattern).
//! Source: `erts/emulator/beam/erl_bif_binary.c` `do_binary_match_compile`
//! (~line 1004): a single binary uses BM; a list with >1 element uses AC.
//!
//! DREAM uses the `aho-corasick` crate (BurntSushi) for both arms -- the AC
//! automaton degenerates correctly to a single-pattern scan and the code is
//! simpler.  The compiled AC state is stored as a `Repr::Resource` (same
//! `ErasedResource` pattern as `counters.rs`) and the outer tuple keeps the
//! OTP shape: `{bm, Resource}` for single-pattern, `{ac, Resource}` for multi.
//!
//! Callers that send a raw binary or list of binaries (no pre-compilation) are
//! handled inline by building a throw-away automaton on each call -- the same
//! cost as the old naive scan but with correct multi-pattern semantics.
//!
//! OTP source: `lib/stdlib/src/binary.erl`,
//! `erts/emulator/beam/erl_bif_binary.c`.

use std::any::Any;
use std::sync::Arc;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};

use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Repr, ResourceRef, Term};

fn atom_named(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

// ---------------------------------------------------------------------------
// CompiledPattern resource
// ---------------------------------------------------------------------------

/// An Aho-Corasick automaton compiled from one or more byte patterns.
///
/// Stored as a `Repr::Resource` inside the `{bm, _}` / `{ac, _}` tuple that
/// `binary:compile_pattern/1` returns.  Both the single- and multi-pattern
/// arms use the same resource type; the AC automaton handles 1-pattern input
/// correctly.
///
/// The OTP resource (a `Binary *` wrapping a `BMData` or `ACTrie`) is never
/// serialisable; `ResourceRef` is likewise opaque to ETF.
///
/// OTP reference: `erts/emulator/beam/erl_bif_binary.c` `create_bmdata`
/// (~line 879) and `create_acdata` (~line 700).
struct CompiledPattern {
    /// Compiled automaton.  `MatchKind::LeftmostFirst` matches OTP's
    /// left-to-right, earliest-start preference.
    ac: AhoCorasick,
    /// Pattern byte lengths indexed by AC pattern id.  Required to emit
    /// `{Start, Length}` pairs that match OTP's output shape.
    pat_lens: Vec<usize>,
}

impl CompiledPattern {
    /// Build from one or more non-empty byte patterns.
    ///
    /// Returns `None` only when the AC builder itself errors (pathological
    /// input; callers have already validated non-emptiness).
    fn build(patterns: &[&[u8]]) -> Option<Arc<Self>> {
        let pat_lens: Vec<usize> = patterns.iter().map(|p| p.len()).collect();
        let ac = AhoCorasickBuilder::new()
            .match_kind(MatchKind::LeftmostFirst)
            .build(patterns)
            .ok()?;
        Some(Arc::new(Self { ac, pat_lens }))
    }

    /// Wrap in a `ResourceRef` for storage in `Repr::Resource`.
    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<CompiledPattern>())
    }

    /// Find matches in `haystack`, returning `(start, length)` pairs.
    ///
    /// When `global` is `false`, stops after the first match.
    fn find_matches(&self, haystack: &[u8], global: bool) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for m in self.ac.find_iter(haystack) {
            let len = self.pat_lens[m.pattern().as_usize()];
            out.push((m.start(), len));
            if !global {
                break;
            }
        }
        out
    }
}

impl ErasedResource for CompiledPattern {
    fn is_closed(&self) -> bool {
        false // memory-only; no OS resource
    }

    fn force_close(&self) {} // no-op

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// PatternArg -- parsed pattern argument
// ---------------------------------------------------------------------------

/// A parsed pattern argument: either raw byte vecs or a cloned `ResourceRef`
/// pointing to a pre-compiled `CompiledPattern`.
///
/// `ResourceRef` is used rather than `Arc<CompiledPattern>` because stable
/// Rust provides no safe path from `&T` back to `Arc<T>`.  The `ResourceRef`
/// keeps the Arc alive for the duration of the BIF call; we downcast at match
/// sites via `as_erased_any`.
enum PatternArg {
    Raw(Vec<Vec<u8>>),
    Compiled(ResourceRef),
}

/// Parse a `pattern` BIF argument into a `PatternArg`.
///
/// Accepts:
/// - A single `binary()`.
/// - A proper list of `binary()` elements.
/// - A `{bm, Resource}` or `{ac, Resource}` compiled-pattern tuple.
///
/// Returns `None` on any shape mismatch (callers raise `badarg`).
///
/// OTP source: `erl_bif_binary.c` inline unwrap at ~line 1253.
fn parse_pattern(pattern: &Term) -> Option<PatternArg> {
    match &pattern.0 {
        Repr::Binary(b) => Some(PatternArg::Raw(vec![b.clone()])),
        Repr::Nil => Some(PatternArg::Raw(Vec::new())),
        Repr::Cons(_) => Some(PatternArg::Raw(extract_raw_pattern_list(pattern)?)),
        Repr::Tuple(items) if items.len() == 2 => {
            let tag = match &items[0].0 {
                Repr::Atom(a) => a.atom().as_str().to_owned(),
                _ => return None,
            };
            if tag != "bm" && tag != "ac" {
                return None;
            }
            let Repr::Resource(res) = &items[1].0 else {
                return None;
            };
            if res.type_name() != std::any::type_name::<CompiledPattern>() {
                return None;
            }
            Some(PatternArg::Compiled(res.clone()))
        }
        _ => None,
    }
}

fn extract_raw_pattern_list(list: &Term) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut cur = list.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => return Some(out),
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                match &head.0 {
                    Repr::Binary(b) => out.push(b.clone()),
                    _ => return None,
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Raise `badarg` when a `PatternArg::Raw` list is empty or contains an empty
/// binary.  Pre-compiled patterns already validated at compile_pattern time.
///
/// OTP: `do_binary_match_compile` returns -1 when `characters == 0`.
/// `erl_bif_binary.c` ~line 1049.
fn validate_non_empty(arg: &PatternArg) -> Result<(), Exception> {
    if let PatternArg::Raw(pats) = arg {
        if pats.is_empty() {
            return Err(Exception::badarg_no_interner());
        }
        for p in pats {
            if p.is_empty() {
                return Err(Exception::badarg_no_interner());
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Core search dispatch
// ---------------------------------------------------------------------------

/// Find matches, dispatching to the pre-compiled automaton or building a
/// throw-away AC for raw patterns.
fn find_matches(haystack: &[u8], arg: &PatternArg, global: bool) -> Vec<(usize, usize)> {
    match arg {
        PatternArg::Raw(pats) => {
            if pats.is_empty() {
                return Vec::new();
            }
            let slices: Vec<&[u8]> = pats.iter().map(|p| p.as_slice()).collect();
            match CompiledPattern::build(&slices) {
                Some(cp) => cp.find_matches(haystack, global),
                None => Vec::new(),
            }
        }
        PatternArg::Compiled(res) => {
            let cp = res
                .as_erased_any()
                .downcast_ref::<CompiledPattern>()
                .expect("ResourceRef type_name checked at parse_pattern");
            cp.find_matches(haystack, global)
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn build_list(parts: Vec<Term>) -> Term {
    parts
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term(Repr::Cons(Box::new((t, acc)))))
}

// ---------------------------------------------------------------------------
// binary:compile_pattern/1
// ---------------------------------------------------------------------------
//
// OTP `do_binary_match_compile` (erl_bif_binary.c ~1004):
//   - Single binary (non-empty)       -> `{bm, MagicRef}`.
//   - List of 1 non-empty binary      -> `{bm, MagicRef}` (same BM path).
//   - List of N>=2 non-empty binaries -> `{ac, MagicRef}`.
//   - Empty binary / empty list / list with empty-binary element -> badarg.
//
// DREAM unifies BM and AC onto a single `CompiledPattern` (Aho-Corasick).
// The outer tag (`bm` vs `ac`) preserves OTP-observable shape identity.

/// `binary:compile_pattern(Pattern) -> cp()`.
///
/// Returns `{bm, Resource}` for a single binary (or single-element list) or
/// `{ac, Resource}` for a multi-element list, matching OTP's `cp()` shape.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_compile_pattern_1` (~line 1103) + `do_binary_match_compile`
/// (~line 1004).
#[dreamvm_bif_macro::bif(module = "binary", name = "compile_pattern", arity = 1, cost = 1)]
pub fn bif_binary_compile_pattern_1(pattern: Term) -> Result<Term, Exception> {
    let (tag, raw_pats) = normalise_compile_pattern_arg(&pattern)?;
    let slices: Vec<&[u8]> = raw_pats.iter().map(|p| p.as_slice()).collect();
    let cp = CompiledPattern::build(&slices).ok_or_else(Exception::badarg_no_interner)?;
    let resource_ref = cp.into_resource_ref();
    Ok(Term(Repr::Tuple(vec![
        atom_named(tag),
        Term(Repr::Resource(resource_ref)),
    ])))
}

/// Decompose the compile_pattern argument into a tag and raw byte patterns.
///
/// Single binary -> `("bm", [bytes])`.
/// List of 1     -> `("bm", [bytes])`.
/// List of N>=2  -> `("ac", [bytes, ...])`.
/// Any empty or malformed input -> `Err(badarg)`.
fn normalise_compile_pattern_arg(
    pattern: &Term,
) -> Result<(&'static str, Vec<Vec<u8>>), Exception> {
    match &pattern.0 {
        Repr::Binary(b) => {
            if b.is_empty() {
                return Err(Exception::badarg_no_interner());
            }
            Ok(("bm", vec![b.clone()]))
        }
        Repr::Cons(_) => {
            let pats = extract_raw_pattern_list(pattern)
                .ok_or_else(Exception::badarg_no_interner)?;
            if pats.is_empty() {
                return Err(Exception::badarg_no_interner());
            }
            for p in &pats {
                if p.is_empty() {
                    return Err(Exception::badarg_no_interner());
                }
            }
            let tag = if pats.len() == 1 { "bm" } else { "ac" };
            Ok((tag, pats))
        }
        // Nil [] and everything else are badarg.
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// binary:split/{2,3}
// ---------------------------------------------------------------------------

/// `binary:split(Subject, Pattern) -> Parts`.
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 2, cost = 1)]
pub fn bif_binary_split_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    split_inner(&subject, &pattern, &Term::nil())
}

/// `binary:split(Subject, Pattern, Options) -> Parts`.
///
/// Options: `global`, `trim`, `trim_all`.
/// `{scope, _}` is not yet supported (badarg).
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 3, cost = 1)]
pub fn bif_binary_split_3(subject: Term, pattern: Term, options: Term) -> Result<Term, Exception> {
    split_inner(&subject, &pattern, &options)
}

fn split_inner(subject: &Term, pattern: &Term, options: &Term) -> Result<Term, Exception> {
    let bytes = match &subject.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arg = parse_pattern(pattern).ok_or_else(Exception::badarg_no_interner)?;
    validate_non_empty(&arg)?;
    let (global, trim, trim_all) = parse_split_opts(options)?;

    let ms = find_matches(&bytes, &arg, global);
    let mut parts: Vec<Term> = Vec::new();
    let mut last = 0usize;
    for (s, l) in &ms {
        parts.push(Term::binary(bytes[last..*s].to_vec()));
        last = s + l;
    }
    parts.push(Term::binary(bytes[last..].to_vec()));

    if trim_all {
        parts.retain(|p| !matches!(&p.0, Repr::Binary(b) if b.is_empty()));
    } else if trim {
        while let Some(last_part) = parts.last() {
            if matches!(&last_part.0, Repr::Binary(b) if b.is_empty()) {
                parts.pop();
            } else {
                break;
            }
        }
    }

    Ok(build_list(parts))
}

fn parse_split_opts(options: &Term) -> Result<(bool, bool, bool), Exception> {
    let mut global = false;
    let mut trim = false;
    let mut trim_all = false;
    let mut cur = options.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => return Ok((global, trim, trim_all)),
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                match &head.0 {
                    Repr::Atom(a) => match a.atom().as_str() {
                        "global" => global = true,
                        "trim" => trim = true,
                        "trim_all" => trim_all = true,
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    Repr::Tuple(_) => return Err(Exception::badarg_no_interner()),
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// binary:match/{2,3}
// ---------------------------------------------------------------------------

/// `binary:match(Subject, Pattern) -> {Start, Length} | nomatch`.
#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 2, cost = 1)]
pub fn bif_binary_match_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    match_inner(&subject, &pattern)
}

#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 3, cost = 1)]
pub fn bif_binary_match_3(
    subject: Term,
    pattern: Term,
    _options: Term,
) -> Result<Term, Exception> {
    match_inner(&subject, &pattern)
}

fn match_inner(subject: &Term, pattern: &Term) -> Result<Term, Exception> {
    let bytes = match &subject.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arg = parse_pattern(pattern).ok_or_else(Exception::badarg_no_interner)?;
    validate_non_empty(&arg)?;
    match find_matches(&bytes, &arg, false).first() {
        Some(&(s, l)) => Ok(Term(Repr::Tuple(vec![
            Term::int(s as i64),
            Term::int(l as i64),
        ]))),
        None => Ok(atom_named("nomatch")),
    }
}

// ---------------------------------------------------------------------------
// binary:matches/{2,3}
// ---------------------------------------------------------------------------

/// `binary:matches(Subject, Pattern) -> [{Start, Length}]`.
#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 2, cost = 1)]
pub fn bif_binary_matches_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    matches_inner(&subject, &pattern)
}

#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 3, cost = 1)]
pub fn bif_binary_matches_3(
    subject: Term,
    pattern: Term,
    _options: Term,
) -> Result<Term, Exception> {
    matches_inner(&subject, &pattern)
}

fn matches_inner(subject: &Term, pattern: &Term) -> Result<Term, Exception> {
    let bytes = match &subject.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arg = parse_pattern(pattern).ok_or_else(Exception::badarg_no_interner)?;
    validate_non_empty(&arg)?;
    let items: Vec<Term> = find_matches(&bytes, &arg, true)
        .into_iter()
        .map(|(s, l)| Term(Repr::Tuple(vec![Term::int(s as i64), Term::int(l as i64)])))
        .collect();
    Ok(build_list(items))
}

// ---------------------------------------------------------------------------
// binary:copy/{1,2}
// ---------------------------------------------------------------------------

/// `binary:copy(Subject) -> binary()`.
#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 1, cost = 1)]
pub fn bif_binary_copy_1(subject: Term) -> Result<Term, Exception> {
    match &subject.0 {
        Repr::Binary(b) => Ok(Term::binary(b.clone())),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `binary:copy(Subject, N) -> binary()`.
#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 2, cost = 1)]
pub fn bif_binary_copy_2(subject: Term, n: Term) -> Result<Term, Exception> {
    let bytes = match &subject.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let count = match &n.0 {
        Repr::Int(n) if *n >= 0 => *n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut out = Vec::with_capacity(bytes.len() * count);
    for _ in 0..count {
        out.extend_from_slice(&bytes);
    }
    Ok(Term::binary(out))
}

// ---------------------------------------------------------------------------
// binary:bin_to_list/1
// ---------------------------------------------------------------------------

/// `binary:bin_to_list(Subject) -> [byte()]`.
#[dreamvm_bif_macro::bif(module = "binary", name = "bin_to_list", arity = 1, cost = 1)]
pub fn bif_binary_bin_to_list_1(subject: Term) -> Result<Term, Exception> {
    match &subject.0 {
        Repr::Binary(b) => Ok(b.iter().rev().fold(Term::nil(), |acc, &byte| {
            Term(Repr::Cons(Box::new((Term::int(byte as i64), acc))))
        })),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// binary:first/1, binary:last/1, binary:at/2
// ---------------------------------------------------------------------------

/// `binary:first(Subject) -> byte()`.
#[dreamvm_bif_macro::bif(module = "binary", name = "first", arity = 1, cost = 1)]
pub fn bif_binary_first_1(subject: Term) -> Result<Term, Exception> {
    match &subject.0 {
        Repr::Binary(b) if !b.is_empty() => Ok(Term::int(b[0] as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `binary:last(Subject) -> byte()`.
#[dreamvm_bif_macro::bif(module = "binary", name = "last", arity = 1, cost = 1)]
pub fn bif_binary_last_1(subject: Term) -> Result<Term, Exception> {
    match &subject.0 {
        Repr::Binary(b) if !b.is_empty() => Ok(Term::int(b[b.len() - 1] as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `binary:at(Subject, Pos) -> byte()`. Pos is 0-based.
#[dreamvm_bif_macro::bif(module = "binary", name = "at", arity = 2, cost = 1)]
pub fn bif_binary_at_2(subject: Term, pos: Term) -> Result<Term, Exception> {
    match (&subject.0, &pos.0) {
        (Repr::Binary(b), Repr::Int(i)) if *i >= 0 && (*i as usize) < b.len() => {
            Ok(Term::int(b[*i as usize] as i64))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// binary:longest_common_prefix/1
// ---------------------------------------------------------------------------

/// `binary:longest_common_prefix(Bins) -> non_neg_integer()`.
#[dreamvm_bif_macro::bif(module = "binary", name = "longest_common_prefix", arity = 1, cost = 1)]
pub fn bif_binary_longest_common_prefix_1(bins: Term) -> Result<Term, Exception> {
    let mut bs: Vec<Vec<u8>> = Vec::new();
    let mut cur = bins;
    loop {
        match cur.into_repr() {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                match head.into_repr() {
                    Repr::Binary(b) => bs.push(b),
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    if bs.is_empty() {
        return Err(Exception::badarg_no_interner());
    }
    let min_len = bs.iter().map(|b| b.len()).min().unwrap_or(0);
    let mut common = 0;
    'outer: for i in 0..min_len {
        let first = bs[0][i];
        for b in &bs[1..] {
            if b[i] != first {
                break 'outer;
            }
        }
        common += 1;
    }
    Ok(Term::int(common as i64))
}

// ---------------------------------------------------------------------------
// binary:part/{2,3}
// ---------------------------------------------------------------------------

/// `binary:part(Subject, PosLen) -> binary()`.
#[dreamvm_bif_macro::bif(module = "binary", name = "part", arity = 2, cost = 1)]
pub fn bif_binary_part_mod_2(subject: Term, pos_len: Term) -> Result<Term, Exception> {
    crate::stdlib::bif_binary_part_2_inner(subject, pos_len)
}

/// `binary:part(Subject, Start, Length) -> binary()`.
#[dreamvm_bif_macro::bif(module = "binary", name = "part", arity = 3, cost = 1)]
pub fn bif_binary_part_mod_3(subject: Term, start: Term, length: Term) -> Result<Term, Exception> {
    crate::stdlib::bif_binary_part_3_inner(subject, start, length)
}

// ---------------------------------------------------------------------------
// binary:replace/{3,4}
// ---------------------------------------------------------------------------
//
// OTP source: `erts/emulator/beam/erl_bif_binary.c` `binary_replace_3/4`.
// `{insert_replaced, Pos}` and fun-based replacement not supported (badarg).

/// `binary:replace/3`.
#[dreamvm_bif_macro::bif(module = "binary", name = "replace", arity = 3, cost = 1)]
pub fn bif_binary_replace_3(
    subject: Term,
    pattern: Term,
    replacement: Term,
) -> Result<Term, Exception> {
    replace_inner(&subject, &pattern, &replacement, &Term::nil())
}

/// `binary:replace/4`.
#[dreamvm_bif_macro::bif(module = "binary", name = "replace", arity = 4, cost = 1)]
pub fn bif_binary_replace_4(
    subject: Term,
    pattern: Term,
    replacement: Term,
    options: Term,
) -> Result<Term, Exception> {
    replace_inner(&subject, &pattern, &replacement, &options)
}

fn replace_inner(
    subject: &Term,
    pattern: &Term,
    replacement: &Term,
    options: &Term,
) -> Result<Term, Exception> {
    let bytes = match &subject.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let repl_bytes = match &replacement.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arg = parse_pattern(pattern).ok_or_else(Exception::badarg_no_interner)?;
    validate_non_empty(&arg)?;
    let global = parse_replace_opts(options)?;

    let ms = find_matches(&bytes, &arg, global);
    if ms.is_empty() {
        return Ok(Term::binary(bytes));
    }

    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut last = 0usize;
    for (s, l) in &ms {
        out.extend_from_slice(&bytes[last..*s]);
        out.extend_from_slice(&repl_bytes);
        last = s + l;
    }
    out.extend_from_slice(&bytes[last..]);
    Ok(Term::binary(out))
}

fn parse_replace_opts(options: &Term) -> Result<bool, Exception> {
    let mut global = false;
    let mut cur = options.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => return Ok(global),
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                match &head.0 {
                    Repr::Atom(a) => match a.atom().as_str() {
                        "global" => global = true,
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    Repr::Tuple(_) => return Err(Exception::badarg_no_interner()),
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn bin(s: &[u8]) -> Term {
        Term::binary(s.to_vec())
    }

    fn global_opt() -> Term {
        Term(Repr::Cons(Box::new((atom_named("global"), Term::nil()))))
    }

    fn list_of_bins(bins: &[&[u8]]) -> Term {
        bins.iter().rev().fold(Term::nil(), |acc, &b| {
            Term(Repr::Cons(Box::new((bin(b), acc))))
        })
    }

    // -----------------------------------------------------------------------
    // compile_pattern/1 -- shape tests
    // -----------------------------------------------------------------------

    /// Single binary -> `{bm, Resource}`.
    ///
    /// OTP: `binary:compile_pattern(<<"rain">>)` -> `{bm, #Ref<...>}`.
    /// `erl_bif_binary.c` `do_binary_match_compile` ~line 1067: single binary
    /// takes the BM path and tags the result `am_bm`.
    #[test]
    fn compile_pattern_single_binary_shape() {
        let cp = bif_binary_compile_pattern_1_inner(bin(b"rain")).unwrap();
        let Repr::Tuple(items) = &cp.0 else {
            panic!("expected tuple");
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], atom_named("bm"));
        assert!(matches!(&items[1].0, Repr::Resource(_)));
    }

    /// Multi-pattern list -> `{ac, Resource}`.
    ///
    /// OTP: `binary:compile_pattern([<<"foo">>, <<"bar">>])` -> `{ac, #Ref<...>}`.
    /// `erl_bif_binary.c` ~line 1095: list of N>1 binaries takes the AC path.
    #[test]
    fn compile_pattern_multi_pattern_shape() {
        let pat = list_of_bins(&[b"foo", b"bar"]);
        let cp = bif_binary_compile_pattern_1_inner(pat).unwrap();
        let Repr::Tuple(items) = &cp.0 else {
            panic!("expected tuple");
        };
        assert_eq!(items[0], atom_named("ac"));
        assert!(matches!(&items[1].0, Repr::Resource(_)));
    }

    /// Empty binary pattern is badarg.
    ///
    /// OTP: `binary:compile_pattern(<<>>)` raises `{error, badarg}`.
    /// `erl_bif_binary.c` ~line 1044: `characters == 0` -> `goto badarg`.
    #[test]
    fn compile_pattern_empty_binary_is_badarg() {
        assert!(bif_binary_compile_pattern_1_inner(bin(b"")).is_err());
    }

    /// Empty list `[]` is badarg.
    #[test]
    fn compile_pattern_empty_list_is_badarg() {
        assert!(bif_binary_compile_pattern_1_inner(Term::nil()).is_err());
    }

    /// List containing an empty binary is badarg.
    #[test]
    fn compile_pattern_list_with_empty_binary_is_badarg() {
        let pat = list_of_bins(&[b"ok", b""]);
        assert!(bif_binary_compile_pattern_1_inner(pat).is_err());
    }

    // -----------------------------------------------------------------------
    // compile_pattern/1 + match/2 -- round-trip
    // -----------------------------------------------------------------------

    /// Single-pattern compiled search: found.
    ///
    /// OTP: `binary:match(<<"the rain in Spain">>, binary:compile_pattern(<<"rain">>))`
    /// -> `{4, 4}`.
    #[test]
    fn compiled_single_match_found() {
        let cp = bif_binary_compile_pattern_1_inner(bin(b"rain")).unwrap();
        let result = bif_binary_match_2_inner(bin(b"the rain in Spain"), cp).unwrap();
        assert_eq!(
            result,
            Term(Repr::Tuple(vec![Term::int(4), Term::int(4)]))
        );
    }

    /// Single-pattern compiled search: not found.
    #[test]
    fn compiled_single_match_not_found() {
        let cp = bif_binary_compile_pattern_1_inner(bin(b"xyz")).unwrap();
        let result = bif_binary_match_2_inner(bin(b"hello world"), cp).unwrap();
        assert_eq!(result, atom_named("nomatch"));
    }

    // -----------------------------------------------------------------------
    // Multi-pattern AC correctness -- the case naive scan miscomputes
    // -----------------------------------------------------------------------

    /// Overlapping-prefix multi-pattern: `"ab"` and `"abc"` in `"xabcy"`.
    ///
    /// Naive scan would find `"abc"` at position 1 (length 3) if it scans
    /// patterns in declaration order.  Aho-Corasick with `LeftmostFirst`
    /// returns `"ab"` (length 2) at position 1 because `"ab"` is the leftmost
    /// non-overlapping match.  The next search position advances to 3 and
    /// neither pattern matches again.
    ///
    /// OTP: `binary:matches(<<"xabcy">>, [<<"ab">>, <<"abc">>])` -> `[{1,2}]`.
    #[test]
    fn multi_overlapping_prefixes_ac() {
        let pat = list_of_bins(&[b"ab", b"abc"]);
        let cp = bif_binary_compile_pattern_1_inner(pat).unwrap();
        let result = bif_binary_matches_2_inner(bin(b"xabcy"), cp).unwrap();
        let expected = build_list(vec![Term(Repr::Tuple(vec![Term::int(1), Term::int(2)]))]);
        assert_eq!(result, expected);
    }

    /// Two distinct non-overlapping patterns both appear in the haystack.
    ///
    /// OTP: `binary:matches(<<"foobarfoo">>, [<<"foo">>, <<"bar">>])`
    /// -> `[{0,3},{3,3},{6,3}]`.
    #[test]
    fn multi_both_patterns_match() {
        let pat = list_of_bins(&[b"foo", b"bar"]);
        let cp = bif_binary_compile_pattern_1_inner(pat).unwrap();
        let result = bif_binary_matches_2_inner(bin(b"foobarfoo"), cp).unwrap();
        let expected = build_list(vec![
            Term(Repr::Tuple(vec![Term::int(0), Term::int(3)])),
            Term(Repr::Tuple(vec![Term::int(3), Term::int(3)])),
            Term(Repr::Tuple(vec![Term::int(6), Term::int(3)])),
        ]);
        assert_eq!(result, expected);
    }

    /// Pattern present in input.
    #[test]
    fn compiled_pattern_found_in_input() {
        let cp = bif_binary_compile_pattern_1_inner(bin(b"ell")).unwrap();
        let result = bif_binary_match_2_inner(bin(b"hello"), cp).unwrap();
        assert_eq!(
            result,
            Term(Repr::Tuple(vec![Term::int(1), Term::int(3)]))
        );
    }

    /// Pattern not present in input.
    #[test]
    fn compiled_pattern_absent_from_input() {
        let cp = bif_binary_compile_pattern_1_inner(bin(b"xyz")).unwrap();
        let result = bif_binary_match_2_inner(bin(b"hello"), cp).unwrap();
        assert_eq!(result, atom_named("nomatch"));
    }

    // -----------------------------------------------------------------------
    // replace regression
    // -----------------------------------------------------------------------

    /// OTP: `binary:replace(<<"abcde">>, <<"b">>, <<"X">>) -> <<"aXcde">>`.
    #[test]
    fn replace_3_single_match() {
        let result = bif_binary_replace_3_inner(bin(b"abcde"), bin(b"b"), bin(b"X")).unwrap();
        assert_eq!(result, bin(b"aXcde"));
    }

    /// Replace only the first occurrence (no `global`).
    #[test]
    fn replace_3_first_only() {
        let result = bif_binary_replace_3_inner(bin(b"ababab"), bin(b"a"), bin(b"X")).unwrap();
        assert_eq!(result, bin(b"Xbabab"));
    }

    /// `global` option replaces all occurrences.
    #[test]
    fn replace_4_global() {
        let result =
            bif_binary_replace_4_inner(bin(b"ababab"), bin(b"a"), bin(b"X"), global_opt())
                .unwrap();
        assert_eq!(result, bin(b"XbXbXb"));
    }

    /// No match: subject returned unchanged.
    #[test]
    fn replace_3_no_match() {
        let result = bif_binary_replace_3_inner(bin(b"hello"), bin(b"z"), bin(b"X")).unwrap();
        assert_eq!(result, bin(b"hello"));
    }

    /// Multi-binary pattern list: matches any of the patterns.
    ///
    /// OTP: `binary:replace(<<"abcde">>, [<<"b">>, <<"d">>], <<"X">>, [global])`
    /// -> `<<"aXcXe">>`.
    #[test]
    fn replace_4_global_multi_pattern() {
        let pat_list = list_of_bins(&[b"b", b"d"]);
        let result =
            bif_binary_replace_4_inner(bin(b"abcde"), pat_list, bin(b"X"), global_opt()).unwrap();
        assert_eq!(result, bin(b"aXcXe"));
    }

    /// Non-binary replacement is badarg.
    #[test]
    fn replace_3_non_binary_replacement_is_badarg() {
        let result = bif_binary_replace_3_inner(bin(b"hello"), bin(b"l"), Term(Repr::Int(42)));
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // split regression
    // -----------------------------------------------------------------------

    /// `binary:split(<<"a,b,c">>, <<",">>)` -> `[<<"a">>, <<"b,c">>]`.
    #[test]
    fn split_2_basic() {
        let result = bif_binary_split_2_inner(bin(b"a,b,c"), bin(b",")).unwrap();
        let expected = build_list(vec![bin(b"a"), bin(b"b,c")]);
        assert_eq!(result, expected);
    }

    /// `binary:split(<<"a,b,c">>, <<",">>, [global])` -> `[<<"a">>,<<"b">>,<<"c">>]`.
    #[test]
    fn split_3_global() {
        let result =
            bif_binary_split_3_inner(bin(b"a,b,c"), bin(b","), global_opt()).unwrap();
        let expected = build_list(vec![bin(b"a"), bin(b"b"), bin(b"c")]);
        assert_eq!(result, expected);
    }
}
