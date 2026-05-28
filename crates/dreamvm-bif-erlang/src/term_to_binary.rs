//! `erlang:term_to_binary/1,2` and `erlang:binary_to_term/1,2`.
//!
//! These are the external-term-format codec BIFs. Phoenix leans on them for
//! ETS storage of arbitrary terms, distributed RPC payloads, and serialised
//! process state. The conversion + codec live in `dreamvm-etf` (layer 5); this
//! module is the thin BIF surface that parses options and maps errors to
//! `badarg`.
//!
//! # OTP semantics matched
//!
//! `term_to_binary/1` -> a binary in the 131-prefixed external format.
//! OTP source: `erts/emulator/beam/external.c` `term_to_binary_1`.
//!
//! `term_to_binary/2` accepts an option list:
//!   - `{minor_version, V}` with `V` in `0..=2` (default 1). DREAM accepts and
//!     validates the value but always emits the current wire shape; the
//!     `minor_version` knob only affects float/atom tag selection, which
//!     erly-etf already emits in the canonical OTP-26+ form.
//!   - `compressed` and `{compressed, L}` with `L` in `0..=9`. DREAM validates
//!     the option but emits UNCOMPRESSED output. This is a size-only
//!     divergence: OTP's `binary_to_term` decodes uncompressed bytes whether or
//!     not `compressed` was requested. Real zlib compression is a deferred
//!     follow-up.
//!   - Any other option, a non-proper option list, or an out-of-range value is
//!     `badarg`.
//!
//! OTP source: `external.c` `term_to_binary_2` -> the option-parsing loop
//! (`am_compressed`, `am_minor_version`, ranges, and the
//! `return 0 /* badarg */` fall-throughs).
//!
//! `binary_to_term/1` -> the decoded term; malformed or truncated bytes
//! (including a bad version prefix) raise `badarg`.
//! OTP source: `external.c` `binary_to_term_1`.
//!
//! `binary_to_term/2` accepts `[safe]` (and `[]`). DREAM parses the option but
//! does NOT yet enforce the `safe` restriction (which would reject terms that
//! create new atoms or external funs/refs). At v0.4 single-tenant trust this is
//! a documented best-effort gap, not a security boundary; multi-tenant
//! hardening lands v0.5+. Any other option is `badarg`.
//! OTP source: `external.c` `binary_to_term_2` (`am_safe` handling).

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Reduction cost for the term<->binary BIFs.
///
/// OTP charges work proportional to the term/binary size and traps for large
/// inputs; at the v0.4 dispatch granularity DREAM charges a flat cost, matching
/// the other data-structure BIFs in this crate.
pub const TERM_TO_BINARY_COST: u32 = 1;

/// Walk a proper Erlang list into a `Vec` of its elements.
///
/// Returns `None` for an improper list (non-`Nil`, non-`Cons` tail) or a
/// non-list term, both of which the option parsers treat as `badarg`.
fn proper_list(term: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = term;
    loop {
        match &cur.0 {
            Repr::Nil => return Some(out),
            Repr::Cons(cell) => {
                out.push(cell.0.clone());
                cur = &cell.1;
            }
            _ => return None,
        }
    }
}

/// Match an atom term by name.
fn atom_is(term: &Term, name: &str) -> bool {
    matches!(&term.0, Repr::Atom(a) if a.atom().as_str() == name)
}

/// Extract a small integer from a term, if it is one.
fn as_int(term: &Term) -> Option<i64> {
    match &term.0 {
        Repr::Int(v) => Some(*v),
        _ => None,
    }
}

/// Parse a `term_to_binary/2` option, returning `Err(badarg)` on anything
/// unsupported. Recognised options have no observable effect on DREAM's output
/// beyond validation (see the module docs).
fn validate_t2b_option(opt: &Term) -> Result<(), Exception> {
    if atom_is(opt, "compressed") {
        return Ok(());
    }
    if let Repr::Tuple(elems) = &opt.0
        && elems.len() == 2
    {
        // {minor_version, V} with V in 0..=2.
        if atom_is(&elems[0], "minor_version") {
            return match as_int(&elems[1]) {
                Some(0..=2) => Ok(()),
                _ => Err(Exception::badarg_no_interner()),
            };
        }
        // {compressed, L} with L in 0..=9.
        if atom_is(&elems[0], "compressed") {
            return match as_int(&elems[1]) {
                Some(0..=9) => Ok(()),
                _ => Err(Exception::badarg_no_interner()),
            };
        }
    }
    Err(Exception::badarg_no_interner())
}

/// `erlang:term_to_binary/1` -- serialise to the external term format.
#[dreamvm_bif_macro::bif(module = "erlang", name = "term_to_binary", arity = 1, cost = 1)]
pub fn bif_term_to_binary_1(term: Term) -> Result<Term, Exception> {
    let bytes = dreamvm_etf::term_to_binary(&term).map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term(Repr::Binary(bytes)))
}

/// `erlang:term_to_binary/2` -- serialise with options.
///
/// Options are validated (badarg on anything unsupported) but do not change
/// the emitted bytes; see the module docs for the compression deferral.
#[dreamvm_bif_macro::bif(module = "erlang", name = "term_to_binary", arity = 2, cost = 1)]
pub fn bif_term_to_binary_2(term: Term, opts: Term) -> Result<Term, Exception> {
    let options = proper_list(&opts).ok_or_else(Exception::badarg_no_interner)?;
    for opt in &options {
        validate_t2b_option(opt)?;
    }
    let bytes = dreamvm_etf::term_to_binary(&term).map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term(Repr::Binary(bytes)))
}

/// Extract the byte slice from a binary term, or `badarg`.
fn binary_bytes(term: &Term) -> Result<&[u8], Exception> {
    match &term.0 {
        Repr::Binary(bytes) => Ok(bytes),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:binary_to_term/1` -- decode from the external term format.
///
/// Malformed or truncated bytes raise `badarg`, matching OTP.
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_term", arity = 1, cost = 1)]
pub fn bif_binary_to_term_1(bin: Term) -> Result<Term, Exception> {
    let bytes = binary_bytes(&bin)?;
    dreamvm_etf::binary_to_term(bytes).map_err(|_| Exception::badarg_no_interner())
}

/// `erlang:binary_to_term/2` -- decode with options.
///
/// Accepts `[safe]` and `[]`. The `safe` restriction is parsed but not yet
/// enforced (documented best-effort gap; multi-tenant hardening is v0.5+).
/// Any other option, or a non-proper option list, is `badarg`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_term", arity = 2, cost = 1)]
pub fn bif_binary_to_term_2(bin: Term, opts: Term) -> Result<Term, Exception> {
    let options = proper_list(&opts).ok_or_else(Exception::badarg_no_interner)?;
    for opt in &options {
        // `safe` is the only recognised option; it is accepted but not enforced.
        if !atom_is(opt, "safe") {
            return Err(Exception::badarg_no_interner());
        }
    }
    let bytes = binary_bytes(&bin)?;
    dreamvm_etf::binary_to_term(bytes).map_err(|_| Exception::badarg_no_interner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    fn list(elems: Vec<Term>) -> Term {
        let mut acc = Term(Repr::Nil);
        for e in elems.into_iter().rev() {
            acc = Term(Repr::Cons(Box::new((e, acc))));
        }
        acc
    }

    fn tuple(elems: Vec<Term>) -> Term {
        Term(Repr::Tuple(elems))
    }

    // --- term_to_binary/1 round-trips through binary_to_term/1 ---

    fn rt(term: Term) {
        let bin = bif_term_to_binary_1_inner(term.clone()).unwrap();
        let Repr::Binary(ref bytes) = bin.0 else {
            panic!("term_to_binary must return a binary, got {:?}", bin.0);
        };
        assert_eq!(bytes[0], 131, "external format must carry the 131 prefix");
        let out = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(out, term, "round-trip must preserve the term");
    }

    #[test]
    fn round_trip_int_boundary() {
        rt(Term::from(0i64));
        rt(Term::from(255i64));
        rt(Term::from(256i64));
        rt(Term::from(-1i64));
        rt(Term::from(i64::MAX));
    }

    #[test]
    fn round_trip_bigint() {
        let n = num_bigint::BigInt::from(1u64) << 100;
        rt(Term::bigint(n));
    }

    #[test]
    fn round_trip_float_atom_binary() {
        rt(Term(Repr::Float(-1.5)));
        rt(atom("hello"));
        rt(Term(Repr::Binary(vec![1, 2, 3, 255, 0])));
    }

    #[test]
    fn round_trip_tuple_list_nested() {
        rt(tuple(vec![Term::from(1i64), atom("ok"), Term::from(2i64)]));
        rt(list(vec![Term::from(10i64), Term::from(20i64)]));
        rt(tuple(vec![
            list(vec![Term::from(1i64), Term::from(2i64)]),
            atom("nested"),
        ]));
    }

    #[test]
    fn round_trip_map() {
        // Phoenix stores maps via term_to_binary; this is the headline case.
        let m = Term(Repr::Map(vec![
            (atom("a"), Term::from(1i64)),
            (atom("b"), list(vec![Term::from(2i64), Term::from(3i64)])),
        ]));
        rt(m);
    }

    // --- binary_to_term badarg on malformed bytes ---

    #[test]
    fn binary_to_term_malformed_is_badarg() {
        // Empty binary, wrong version, truncated.
        for bad in [vec![], vec![130, 97, 1], vec![131, 97]] {
            let r = bif_binary_to_term_1_inner(Term(Repr::Binary(bad)));
            assert!(r.is_err(), "malformed bytes must be badarg");
        }
    }

    #[test]
    fn binary_to_term_non_binary_is_badarg() {
        assert!(bif_binary_to_term_1_inner(Term::from(42i64)).is_err());
    }

    // --- term_to_binary/2 option handling ---

    #[test]
    fn t2b_2_accepts_valid_options() {
        let term = atom("x");
        for opts in [
            list(vec![]),
            list(vec![atom("compressed")]),
            list(vec![tuple(vec![atom("compressed"), Term::from(6i64)])]),
            list(vec![tuple(vec![atom("minor_version"), Term::from(1i64)])]),
            list(vec![tuple(vec![atom("minor_version"), Term::from(0i64)])]),
            list(vec![tuple(vec![atom("minor_version"), Term::from(2i64)])]),
        ] {
            assert!(
                bif_term_to_binary_2_inner(term.clone(), opts).is_ok(),
                "valid option list rejected"
            );
        }
    }

    #[test]
    fn t2b_2_rejects_bad_options() {
        let term = atom("x");
        for opts in [
            list(vec![atom("bogus")]),
            list(vec![tuple(vec![atom("minor_version"), Term::from(3i64)])]),
            list(vec![tuple(vec![atom("compressed"), Term::from(10i64)])]),
            // improper option list
            Term(Repr::Cons(Box::new((atom("compressed"), atom("x"))))),
        ] {
            assert!(
                bif_term_to_binary_2_inner(term.clone(), opts).is_err(),
                "bad option list accepted"
            );
        }
    }

    #[test]
    fn t2b_2_round_trips_with_compressed_requested() {
        // Even with `compressed` requested, output is uncompressed but valid.
        let term = list(vec![Term::from(1i64), atom("ok")]);
        let bin = bif_term_to_binary_2_inner(term.clone(), list(vec![atom("compressed")])).unwrap();
        let out = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(out, term);
    }

    // --- binary_to_term/2 option handling ---

    #[test]
    fn b2t_2_accepts_safe_and_empty() {
        let bin = bif_term_to_binary_1_inner(atom("ok")).unwrap();
        assert!(bif_binary_to_term_2_inner(bin.clone(), list(vec![])).is_ok());
        assert!(bif_binary_to_term_2_inner(bin, list(vec![atom("safe")])).is_ok());
    }

    #[test]
    fn b2t_2_rejects_unknown_option() {
        let bin = bif_term_to_binary_1_inner(atom("ok")).unwrap();
        assert!(bif_binary_to_term_2_inner(bin, list(vec![atom("unsafe_opt")])).is_err());
    }
}
