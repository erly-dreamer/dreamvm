//! Type-test guard BIFs: the `is_<type>/1` family (plus `is_function/2`).
//!
//! Both BIFs return the atom `true` or `false` as a `Term`; they never raise
//! an exception. This matches OTP's contract: guard BIFs that perform type
//! tests always return a boolean and cannot raise.
//!
//! ## Single source of truth
//!
//! The predicate logic lives in `Term::is_*` helpers on `dreamvm-term`.
//! These BIF bodies delegate to those helpers so the ETS match-spec evaluator
//! (`eval_guard`) and these BIFs always agree. Adding a new `Repr` variant
//! requires updating only the `Term::is_*` helper, not both sites.
//!
//! ## OTP sources
//!
//! - `erts/emulator/beam/erl_bif_op.c` lines 133-155 (`is_atom_1`,
//!   `is_integer_1`).
//! - `is_atom_1` (line 133): `if (is_atom(BIF_ARG_1)) BIF_RET(am_true); BIF_RET(am_false);`
//! - `is_integer_1` (line 149): `if (is_integer(BIF_ARG_1)) BIF_RET(am_true); BIF_RET(am_false);`

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

/// Return the atom `true` or `false` as a `Term`, without an interner.
///
/// Uses OnceLock-cached atoms. See `cmp::bool_term` for the same pattern and
/// caveats about the `Term::atom` index-0 foot-gun.
#[inline]
fn bool_term(v: bool) -> Term {
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    if v {
        let atom = TRUE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"true").expect("true is a valid ASCII atom")
            })
            .clone();
        Term::atom(atom)
    } else {
        let atom = FALSE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"false").expect("false is a valid ASCII atom")
            })
            .clone();
        Term::atom(atom)
    }
}

// ---------------------------------------------------------------------------
// erlang:is_integer/1
// ---------------------------------------------------------------------------

/// `erlang:is_integer/1` -- returns `true` for `Int` and `BigInt` terms,
/// `false` otherwise.
///
/// Never raises. BEAM's `is_integer/1` covers both small integers (`Int`)
/// and bignums (`BigInt`).
///
/// OTP source: `erl_bif_op.c` line 149 (`is_integer_1`):
/// `if (is_integer(BIF_ARG_1)) BIF_RET(am_true);` where `is_integer` macro
/// covers both `is_small` and `is_big` (bignum header check).
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_integer", arity = 1, cost = 1)]
pub fn bif_is_integer(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_integer()))
}

// ---------------------------------------------------------------------------
// erlang:is_atom/1
// ---------------------------------------------------------------------------

/// `erlang:is_atom/1` -- returns `true` for `Atom` terms, `false` otherwise.
///
/// Never raises. Discriminant-match only.
///
/// OTP source: `erl_bif_op.c` line 133 (`is_atom_1`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_atom", arity = 1, cost = 1)]
pub fn bif_is_atom(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_atom()))
}

// ---------------------------------------------------------------------------
// The rest of the is_<type>/1 family
//
// Same shape: delegate to `Term::is_*`; never raise. Backed by the same
// `Repr` discriminants the IR-level guard tests use, so a BIF call from
// outside a guard (e.g. queue.erl's `is_queue(Q) when is_list(R), is_list(F)`
// where the compiler emits a BIF call rather than a guard test) sees the
// same answer as a guard.
//
// OTP source for each: `erts/emulator/beam/erl_bif_op.c`:
//   is_list/1     line 167   is_tuple/1    line 181
//   is_binary/1   line 195   is_bitstring/1 line 209
//   is_pid/1      line 223   is_reference/1 line 237
//   is_port/1     line 251   is_function/1 line 265
//   is_function/2 line 279   is_map/1      line 293
//   is_number/1   line 307   is_float/1    line 321
//   is_boolean/1  line 335
// ---------------------------------------------------------------------------

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_list", arity = 1, cost = 1)]
pub fn bif_is_list(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_list()))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_tuple", arity = 1, cost = 1)]
pub fn bif_is_tuple(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_tuple()))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_binary", arity = 1, cost = 1)]
pub fn bif_is_binary(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_binary()))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_pid", arity = 1, cost = 1)]
pub fn bif_is_pid(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_pid()))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_reference", arity = 1, cost = 1)]
pub fn bif_is_reference(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_reference()))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_port", arity = 1, cost = 1)]
pub fn bif_is_port(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_port()))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_function", arity = 1, cost = 1)]
pub fn bif_is_function(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_function()))
}

/// `erlang:is_function/2` -- arity-restricted form. Returns `true` only when
/// `term` is a function AND its user-visible arity equals `arity`. `arity`
/// must be a non-negative integer in `0..=255` (OTP's range for fun arity);
/// other values raise `badarg`.
///
/// OTP source: `erl_bif_op.c::is_function_2` (line 279). Type test on the
/// first arg, integer range check on the second.
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_function", arity = 2, cost = 1)]
pub fn bif_is_function_2(term: Term, arity: Term) -> Result<Term, Exception> {
    use dreamvm_term::ReprView;
    let want_arity = match arity.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => n as u32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let matched = match term.view() {
        ReprView::Fun(c) => c.arity == want_arity,
        _ => false,
    };
    Ok(bool_term(matched))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_map", arity = 1, cost = 1)]
pub fn bif_is_map(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_map()))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_number", arity = 1, cost = 1)]
pub fn bif_is_number(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_number()))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "is_float", arity = 1, cost = 1)]
pub fn bif_is_float(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_float()))
}

/// `erlang:is_boolean/1` -- `true` iff `term` is the atom `true` or `false`.
///
/// OTP source: `erl_bif_op.c::is_boolean_1` (line 335). Discriminant + atom
/// name match; never raises.
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_boolean", arity = 1, cost = 1)]
pub fn bif_is_boolean(term: Term) -> Result<Term, Exception> {
    use dreamvm_term::ReprView;
    let matched = match term.view() {
        ReprView::Atom(a) => matches!(a.atom().as_str(), "true" | "false"),
        _ => false,
    };
    Ok(bool_term(matched))
}

/// `erlang:is_bitstring/1` -- `true` for any bitstring (byte-aligned binary or
/// sub-byte bitstring). This is the superset of `is_binary/1`.
///
/// `is_binary/1` returns `true` only for whole-byte values (`Repr::Binary`);
/// `is_bitstring/1` returns `true` for both `Repr::Binary` and
/// `Repr::BitBinary` (sub-byte). Under the canonical-repr invariant a
/// `Repr::BitBinary` is always genuinely sub-byte (a byte-aligned view is
/// demoted to `Repr::Binary` by `Term::bitstring`), so these two BIFs diverge
/// exactly on sub-byte values -- which is the correct OTP behaviour.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c` `is_bitstring_1` (line 209).
/// Probed on OTP 29.0.1: `is_bitstring(<<5:3>>) = true`, `is_binary(<<5:3>>) = false`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_bitstring", arity = 1, cost = 1)]
pub fn bif_is_bitstring(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_bitstring()))
}

// ---------------------------------------------------------------------------
// erlang:is_integer/3  (OTP 29.0+)
// ---------------------------------------------------------------------------

/// `erlang:is_integer(Term, LB, UB) -> boolean()`
///
/// Returns `true` when `Term` is an integer in the closed interval `[LB, UB]`;
/// `false` if `Term` is not an integer or is out of range.
///
/// Raises `error:badarg` if `LB` or `UB` is not an integer.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `is_integer/3` (OTP 29.0).
/// OTP spec: `is_integer(Term, LB, UB) -> boolean() when LB, UB :: integer()`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_integer", arity = 3, cost = 2)]
pub fn bif_is_integer_3(term: Term, lb: Term, ub: Term) -> Result<Term, Exception> {
    // LB and UB must be integers; raise badarg if not.
    if !lb.is_integer() || !ub.is_integer() {
        static BADARG: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let atom = BADARG
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badarg").expect("valid atom"))
            .clone();
        return Err(Exception::error(Term::atom(atom)));
    }
    // If Term is not an integer, return false immediately.
    if !term.is_integer() {
        return Ok(bool_term(false));
    }
    // Compare using OTP-compatible ordering: Term >= LB && Term <= UB.
    // Both bignums and small ints are handled by dreamvm_term::Term::cmp.
    use std::cmp::Ordering;
    let ge_lb = matches!(
        compare_terms_for_range(&term, &lb),
        Ordering::Greater | Ordering::Equal
    );
    let le_ub = matches!(
        compare_terms_for_range(&term, &ub),
        Ordering::Less | Ordering::Equal
    );
    Ok(bool_term(ge_lb && le_ub))
}

/// Compare two integer `Term` values for the is_integer/3 range check.
///
/// Both `a` and `b` are guaranteed to be integers (Int or BigInt) by the
/// caller. The Repr::BigInt path uses `num_bigint::BigInt` ordering.
fn compare_terms_for_range(a: &Term, b: &Term) -> std::cmp::Ordering {
    use dreamvm_term::ReprView;
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => x.cmp(&y),
        (ReprView::BigInt(x), ReprView::BigInt(y)) => x.cmp(y),
        (ReprView::Int(x), ReprView::BigInt(y)) => {
            use num_traits::ToPrimitive;
            match y.to_i64() {
                Some(yv) => x.cmp(&yv),
                // y > i64::MAX or y < i64::MIN: x (i64) is always smaller/larger.
                None => {
                    use num_bigint::Sign;
                    if y.sign() == Sign::Plus {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                }
            }
        }
        (ReprView::BigInt(x), ReprView::Int(y)) => {
            use num_traits::ToPrimitive;
            match x.to_i64() {
                Some(xv) => xv.cmp(&y),
                None => {
                    use num_bigint::Sign;
                    if x.sign() == Sign::Plus {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Less
                    }
                }
            }
        }
        _ => std::cmp::Ordering::Equal, // unreachable: caller ensures integers
    }
}

// ---------------------------------------------------------------------------
// erlang:is_record/1  (OTP 29.0+)
// ---------------------------------------------------------------------------

/// `erlang:is_record(Term) -> boolean()`
///
/// Returns `true` if `Term` is a native record (OTP 29 records concept);
/// `false` otherwise.
///
/// OTP 29 introduced "native records" as a language extension. In the
/// current DREAM implementation, native records have not yet been introduced
/// into the runtime; the only record form in BEAM is the traditional tuple
/// record `{RecordName, Field1, ...}`. There is no runtime tag that
/// distinguishes a native record from any other tuple.
///
/// DREAM returns `false` for all terms: no native records exist yet.
/// This is BEAM-faithful for any `.beam` file compiled before OTP 29's
/// native-record extension; the moment DREAM adds native-record support,
/// this BIF must be updated.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `is_record/1` (OTP 29.0).
/// OTP spec: `is_record(Term) -> boolean() when Term :: term()`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_record", arity = 1, cost = 1)]
pub fn bif_is_record_1(_term: Term) -> Result<Term, Exception> {
    // Native records (OTP 29 records) are not yet represented in DREAM's
    // runtime. Return false for all terms; pure-BEAM code compiled against
    // pre-native-record OTP never calls this BIF, so the false return is
    // only observable by OTP-29 native-record user code.
    Ok(bool_term(false))
}

// ---------------------------------------------------------------------------
// erlang:is_record/2
// ---------------------------------------------------------------------------

/// `erlang:is_record(Term, Tag) -> boolean()`
///
/// Raises `error:badarg` if `Tag` is not an atom. Returns `true` when `Term`
/// is a tuple of arity >= 1 whose first element is exactly `Tag` (the "weak"
/// tuple-record test: the record size cannot be verified); `false` otherwise.
/// OTP's native-record arm (definition-name match) is omitted because DREAM
/// has no native records -- see [`bif_is_record_1`].
///
/// The compiler usually expands `is_record/2` in guards to primitive tuple
/// tests; the BIF form survives where that is impossible (dynamic record
/// names). OTP 29's `erl_eval` calls it in guard position, which is what
/// makes this registration load-bearing for the interactive shell.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c` `is_record_2` (line 293).
/// Verified against OTP 29.0.1 via `apply(erlang, is_record, [...])`:
///   {foo,1,2}/foo -> true; {foo}/foo -> true; {bar,1}/foo -> false;
///   {}/foo -> false; foo/foo -> false; Tag=42 -> badarg.
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_record", arity = 2, cost = 1)]
pub fn bif_is_record_2(term: Term, tag: Term) -> Result<Term, Exception> {
    use dreamvm_term::ReprView;
    if !tag.is_atom() {
        return Err(Exception::badarg_no_interner());
    }
    let matches = match term.view() {
        ReprView::Tuple(elems) => elems.first().is_some_and(|first| *first == tag),
        _ => false,
    };
    Ok(bool_term(matches))
}

// ---------------------------------------------------------------------------
// erlang:is_record/3
// ---------------------------------------------------------------------------

/// `erlang:is_record(Term, Tag, SizeOrModule) -> boolean()`
///
/// Raises `error:badarg` if `Tag` is not an atom. The third argument selects
/// the test:
///
/// - small integer `Size`: tuple-record test -- `true` iff `Term` is a tuple
///   of exactly `Size` elements whose first element is `Tag`. A negative
///   `Size` returns `false` (no tuple has negative arity), not `badarg`.
/// - atom `Module`: native-record test (OTP 29) -- always `false` in DREAM
///   (no native records; see [`bif_is_record_1`]).
/// - anything else (float, bignum, ...): `badarg`.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c` `is_record_3` (line 325).
/// Verified against OTP 29.0.1 via `apply(erlang, is_record, [...])`:
///   {foo,1,2}/foo/3 -> true; {foo,1,2}/foo/2 -> false; {foo}/foo/1 -> true;
///   {foo,1}/foo/some_atom -> false; {foo,1}/foo/-1 -> false;
///   {foo,1}/foo/1.0 -> badarg; {foo,1}/foo/<bignum> -> badarg;
///   Tag=42 (with valid size) -> badarg.
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_record", arity = 3, cost = 1)]
pub fn bif_is_record_3(term: Term, tag: Term, size_or_module: Term) -> Result<Term, Exception> {
    use dreamvm_term::ReprView;
    if !tag.is_atom() {
        return Err(Exception::badarg_no_interner());
    }
    match size_or_module.view() {
        // Native-record arm: DREAM has no native records, so no term ever
        // matches a (Module, Name) native-record definition.
        ReprView::Atom(_) => Ok(bool_term(false)),
        ReprView::Int(size) => {
            let matches = match term.view() {
                ReprView::Tuple(elems) => {
                    i64::try_from(elems.len()).is_ok_and(|len| len == size)
                        && elems.first().is_some_and(|first| *first == tag)
                }
                _ => false,
            };
            Ok(bool_term(matches))
        }
        // OTP's `is_small` rejects bignums (and everything else) with badarg.
        _ => Err(Exception::badarg_no_interner()),
    }
}
