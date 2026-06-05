//! `binary:` module BIFs.
//!
//! OTP's `binary.beam` exposes a set of NIF-backed primitives for binary
//! manipulation: `split`, `match`, `replace`, `copy`, `bin_to_list`, etc.
//! DREAM cannot autoload most of these (NIF stubs raise undef when their
//! Erlang body runs); native BIFs are required.
//!
//! Phase 5 surface: `Plug.Upload.Supervisor:init/1` calls `binary:split/3`
//! through `Elixir.IO:chardata_to_string` + parsing. The minimal coverage
//! here is what the boot path needs; richer features (e.g. `cp/2`
//! compiled-pattern resources, scope option) land when a real consumer
//! surfaces them.
//!
//! OTP source: `lib/stdlib/src/binary.erl`,
//! `erts/emulator/beam/erl_bif_binary.c`.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

fn atom_named(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// Extract the search pattern as one or more byte slices. OTP's `binary`
/// module accepts a single binary, a list of binaries, or a compiled
/// pattern (`binary:compile_pattern/1`). Compiled patterns are an opaque
/// `{cp, _}` tuple in OTP (wrapping an Aho-Corasick state); DREAM emits
/// `{cp, [Bin, ...]}` from `compile_pattern/1` and unwraps it here.
fn extract_patterns(pattern: &Term) -> Option<Vec<Vec<u8>>> {
    match &pattern.0 {
        Repr::Binary(b) => Some(vec![b.clone()]),
        Repr::Nil => Some(Vec::new()),
        Repr::Cons(_) => extract_patterns_from_list(pattern),
        Repr::Tuple(items) if items.len() == 2 => {
            // OTP's compile_pattern returns {cp, OpaqueBinary}; DREAM wraps
            // the raw pattern list at compile_pattern/1 (no AC build at v0.5).
            let head_atom = match &items[0].0 {
                Repr::Atom(a) => a,
                _ => return None,
            };
            if head_atom.atom().as_str() != "cp" {
                return None;
            }
            match &items[1].0 {
                Repr::Binary(b) => Some(vec![b.clone()]),
                Repr::Nil => Some(Vec::new()),
                Repr::Cons(_) => extract_patterns_from_list(&items[1]),
                _ => None,
            }
        }
        _ => None,
    }
}

fn extract_patterns_from_list(list: &Term) -> Option<Vec<Vec<u8>>> {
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

/// Locate the first occurrence (or all occurrences with `global`) of any
/// pattern in `bytes`. Returns a `Vec` of `(start, len)` byte ranges.
fn find_matches(bytes: &[u8], patterns: &[Vec<u8>], global: bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let mut next: Option<(usize, usize)> = None;
        for p in patterns {
            if p.is_empty() {
                continue;
            }
            if let Some(idx) = find_subslice(&bytes[pos..], p) {
                let m = (pos + idx, p.len());
                if next.is_none_or(|(s, _)| m.0 < s) {
                    next = Some(m);
                }
            }
        }
        match next {
            Some((s, l)) => {
                out.push((s, l));
                if !global {
                    return out;
                }
                pos = s + l.max(1);
            }
            None => break,
        }
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn build_list(parts: Vec<Term>) -> Term {
    parts
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term(Repr::Cons(Box::new((t, acc)))))
}

// ---------------------------------------------------------------------------
// binary:split/{2,3}
// ---------------------------------------------------------------------------

/// `binary:split(Subject, Pattern) -> Parts`. Single-split variant.
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 2, cost = 1)]
pub fn bif_binary_split_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    split_inner(&subject, &pattern, &Term::nil())
}

/// `binary:split(Subject, Pattern, Options) -> Parts`.
///
/// Options:
/// - `global` -- return all parts (default: first split only).
/// - `trim` -- drop trailing empty parts.
/// - `trim_all` -- drop ALL empty parts.
/// - `{scope, {Start, Len}}` -- not yet supported (badarg).
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 3, cost = 1)]
pub fn bif_binary_split_3(subject: Term, pattern: Term, options: Term) -> Result<Term, Exception> {
    split_inner(&subject, &pattern, &options)
}

fn split_inner(subject: &Term, pattern: &Term, options: &Term) -> Result<Term, Exception> {
    let bytes = match &subject.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let patterns = extract_patterns(pattern).ok_or_else(Exception::badarg_no_interner)?;
    let (global, trim, trim_all) = parse_split_opts(options)?;

    let matches = find_matches(&bytes, &patterns, global);
    let mut parts: Vec<Term> = Vec::new();
    let mut last = 0usize;
    for (s, l) in &matches {
        parts.push(Term::binary(bytes[last..*s].to_vec()));
        last = s + l;
    }
    parts.push(Term::binary(bytes[last..].to_vec()));

    if trim_all {
        parts.retain(|p| !matches!(&p.0, Repr::Binary(b) if b.is_empty()));
    } else if trim {
        while let Some(last) = parts.last() {
            if matches!(&last.0, Repr::Binary(b) if b.is_empty()) {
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
                    Repr::Tuple(_) => {
                        // {scope, {Start, Len}} etc. -- not supported.
                        return Err(Exception::badarg_no_interner());
                    }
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
    match_inner(&subject, &pattern, &Term::nil())
}

#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 3, cost = 1)]
pub fn bif_binary_match_3(subject: Term, pattern: Term, _options: Term) -> Result<Term, Exception> {
    match_inner(&subject, &pattern, &Term::nil())
}

fn match_inner(subject: &Term, pattern: &Term, _options: &Term) -> Result<Term, Exception> {
    let bytes = match &subject.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let patterns = extract_patterns(pattern).ok_or_else(Exception::badarg_no_interner)?;
    let matches = find_matches(&bytes, &patterns, false);
    match matches.first() {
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
    let patterns = extract_patterns(pattern).ok_or_else(Exception::badarg_no_interner)?;
    let matches = find_matches(&bytes, &patterns, true);
    let items: Vec<Term> = matches
        .into_iter()
        .map(|(s, l)| Term(Repr::Tuple(vec![Term::int(s as i64), Term::int(l as i64)])))
        .collect();
    Ok(build_list(items))
}

// ---------------------------------------------------------------------------
// binary:copy/{1,2}
// ---------------------------------------------------------------------------

/// `binary:copy(Subject) -> binary()`. Returns a copy of `Subject`.
/// DREAM's `Repr::Binary(Vec<u8>)` is already owned, so the copy is a
/// clone. Used by some OTP libs to force a stand-alone allocation when
/// the original is a sub-binary of a larger buffer; DREAM doesn't model
/// sub-binaries so the semantics are essentially identity.
#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 1, cost = 1)]
pub fn bif_binary_copy_1(subject: Term) -> Result<Term, Exception> {
    match &subject.0 {
        Repr::Binary(b) => Ok(Term::binary(b.clone())),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `binary:copy(Subject, N) -> binary()`. Concatenate `N` copies of
/// `Subject` into a single binary.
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
// binary:bin_to_list/{1,2,3}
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
// binary:first/1, binary:last/1
// ---------------------------------------------------------------------------

/// `binary:first(Subject) -> byte()`. Empty binary raises `badarg`.
#[dreamvm_bif_macro::bif(module = "binary", name = "first", arity = 1, cost = 1)]
pub fn bif_binary_first_1(subject: Term) -> Result<Term, Exception> {
    match &subject.0 {
        Repr::Binary(b) if !b.is_empty() => Ok(Term::int(b[0] as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `binary:last(Subject) -> byte()`. Empty binary raises `badarg`.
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
//
// Delegates to the existing `erlang:binary_part/{2,3}` BIFs (same semantics).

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
// binary:compile_pattern/1
// ---------------------------------------------------------------------------
//
// OTP returns an opaque `{cp, AhoCorasickState}` tuple consumed by
// `binary:split` / `binary:match` / `binary:replace`. At v0.5 DREAM scans
// naively with `find_subslice`, so the "compiled" pattern is just the input
// list of binaries wrapped in the OTP-shaped envelope; `extract_patterns`
// recognises the wrapper. A real Aho-Corasick build lands when the perf
// matters (the same Phase 4 trajectory the binary_mod doc-comment already
// names).

// ---------------------------------------------------------------------------
// binary:replace/{3,4}
// ---------------------------------------------------------------------------
//
// OTP source: `erts/emulator/beam/erl_bif_binary.c` `binary_replace_3/4`.
// Replaces occurrences of `Pattern` in `Subject` with the literal binary
// `Replacement`. The `global` option replaces all matches; without it only
// the first match is replaced.
//
// `{insert_replaced, Pos}` and fun-based replacement are not yet supported
// (no internal consumer at v0.6; badarg on those paths surfaces the gap
// rather than silently lying).
//
// OTP semantics: `binary:replace(Subject, Pattern, Replacement) -> binary()`
//                `binary:replace(Subject, Pattern, Replacement, Options) -> binary()`

/// `binary:replace/3` -- replace the first occurrence of Pattern with Replacement.
#[dreamvm_bif_macro::bif(module = "binary", name = "replace", arity = 3, cost = 1)]
pub fn bif_binary_replace_3(
    subject: Term,
    pattern: Term,
    replacement: Term,
) -> Result<Term, Exception> {
    replace_inner(&subject, &pattern, &replacement, &Term::nil())
}

/// `binary:replace/4` -- replace with options (`global`, `{scope, _}`).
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
        // Fun-based replacement: not supported at v0.6. Surface the gap.
        _ => return Err(Exception::badarg_no_interner()),
    };
    let patterns = extract_patterns(pattern).ok_or_else(Exception::badarg_no_interner)?;
    let global = parse_replace_opts(options)?;

    let matches = find_matches(&bytes, &patterns, global);
    if matches.is_empty() {
        return Ok(Term::binary(bytes));
    }

    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut last = 0usize;
    for (s, l) in &matches {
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
                    Repr::Tuple(_) => {
                        // {scope, _} or {insert_replaced, _}: not supported.
                        return Err(Exception::badarg_no_interner());
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// `binary:compile_pattern(Pattern) -> cp()`.
#[dreamvm_bif_macro::bif(module = "binary", name = "compile_pattern", arity = 1, cost = 1)]
pub fn bif_binary_compile_pattern_1(pattern: Term) -> Result<Term, Exception> {
    // Validate by extracting (raises badarg on a bad shape) then wrap.
    if extract_patterns(&pattern).is_none() {
        return Err(Exception::badarg_no_interner());
    }
    let inner = match &pattern.0 {
        // Normalise a single binary to a one-element list so `extract_patterns`
        // hits the list path on the way out (cheap; keeps the wrapper uniform).
        Repr::Binary(_) => Term(Repr::Cons(Box::new((pattern.clone(), Term::nil())))),
        _ => pattern,
    };
    Ok(Term(Repr::Tuple(vec![atom_named("cp"), inner])))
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

    /// Replace with `global` replaces all occurrences.
    #[test]
    fn replace_4_global() {
        let result =
            bif_binary_replace_4_inner(bin(b"ababab"), bin(b"a"), bin(b"X"), global_opt()).unwrap();
        assert_eq!(result, bin(b"XbXbXb"));
    }

    /// No match: subject returned unchanged.
    #[test]
    fn replace_3_no_match() {
        let result = bif_binary_replace_3_inner(bin(b"hello"), bin(b"z"), bin(b"X")).unwrap();
        assert_eq!(result, bin(b"hello"));
    }

    /// Multi-binary pattern list: matches any of the patterns.
    /// OTP: `binary:replace(<<"abcde">>, [<<"b">>, <<"d">>], <<"X">>, [global])`.
    #[test]
    fn replace_4_global_multi_pattern() {
        let pat_list = Term(Repr::Cons(Box::new((
            bin(b"b"),
            Term(Repr::Cons(Box::new((bin(b"d"), Term::nil())))),
        ))));
        let result =
            bif_binary_replace_4_inner(bin(b"abcde"), pat_list, bin(b"X"), global_opt()).unwrap();
        assert_eq!(result, bin(b"aXcXe"));
    }

    /// Non-binary replacement raises badarg.
    #[test]
    fn replace_3_non_binary_replacement_is_badarg() {
        let result = bif_binary_replace_3_inner(bin(b"hello"), bin(b"l"), Term(Repr::Int(42)));
        assert!(result.is_err(), "non-binary replacement must be badarg");
    }
}
