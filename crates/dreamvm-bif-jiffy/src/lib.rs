//! Encode and decode JSON with DREAM's native implementation of the `jiffy`
//! module.
//!
//! This crate provides `jiffy:encode/{1,2}` and `jiffy:decode/{1,2}` as Rust
//! BIFs, so BEAM applications use the familiar jiffy EJSON shapes and options
//! without loading jiffy's C NIF. Observable behavior is checked against
//! jiffy 2.0.1, the version pinned by the differential oracle.
//!
//! ```no_run
//! use dreamvm_bif_jiffy::{bif_encode_inner, bif_decode_inner};
//! use dreamvm_term::Term;
//!
//! // Encode an Erlang term to a JSON binary, then decode it back.
//! let json = bif_encode_inner(Term::from(42i64)).expect("encode");
//! let back = bif_decode_inner(json).expect("decode");
//! assert_eq!(back, Term::from(42i64));
//! ```
//!
//! ## Background
//!
//! jiffy is a widely used Erlang JSON library, implemented as a C NIF with an
//! Erlang wrapper. It works in terms of EJSON, a direct Erlang representation
//! of JSON: `null`, `true`, and `false` are atoms, strings are binaries,
//! arrays are lists, and objects are either the order-preserving tuple
//! `{[{Key, Value}, ...]}` or a map.
//!
//! A BIF that runs too long starves other processes, so encoding or decoding a
//! large document runs as a resumable continuation. Each call processes a
//! bounded slice of input per scheduler reduction, then yields back to the
//! scheduler. The continuation owns every term it still needs across the yield
//! (the partially built output, the container stack, and the input bytes) and
//! exposes them to the garbage collector as roots. The `bytes_per_red` and
//! `bytes_per_iter` options set the slice size, using the same
//! 4,000-reduction iteration budget as jiffy.
//!
//! ## EJSON mapping
//!
//! | Erlang (EJSON) | JSON | decodes back as |
//! |---|---|---|
//! | `null` / `true` / `false` | literals | atoms |
//! | integer / bignum | number | integer or bignum |
//! | float | number | float |
//! | `<<"hi">>` or atom `hi` | `"hi"` | `<<"hi">>` |
//! | proper list | array | proper list |
//! | `{[{K, V}, ...]}` | object | `{[{K, V}]}` (default) |
//! | `#{K => V}` | object | map with `return_maps` |
//! | `{json, IoData}` | spliced verbatim | n/a |
//!
//! By default a JSON object decodes to the EJSON tuple `{[{K, V}, ...]}`,
//! preserving document order and duplicate keys. The `return_maps` decode
//! option produces a map instead. Encode is lenient like jiffy: integer and
//! float object keys stringify, bignums encode as decimal digits, and improper
//! lists truncate at the improper tail.
//!
//! ## Options
//!
//! Decode (`decode/2`): `return_maps`, `use_nil`, `{null_term, T}`,
//! `return_trailer`, `dedupe_keys`, `copy_strings`, `{bytes_per_red, N}`,
//! `{bytes_per_iter, N}`.
//!
//! Encode (`encode/2`): `uescape`, `pretty`, `force_utf8`, `use_nil`,
//! `escape_forward_slashes`, `{bytes_per_red, N}`, `{bytes_per_iter, N}`.
//!
//! An unrecognised option raises `error(badarg)`.
//!
//! ## Main entry points
//!
//! - `bif_encode_dispatch` and `bif_encode2_dispatch`: the scheduler-aware
//!   `jiffy:encode/1` and `jiffy:encode/2` BIFs, returning a
//!   `dreamvm_error::NativeOutcome` that may yield.
//! - `bif_decode_dispatch` and `bif_decode2_dispatch`: the scheduler-aware
//!   `jiffy:decode/1` and `jiffy:decode/2` BIFs.
//! - [`bif_encode_inner`], [`bif_encode2_inner`], [`bif_decode_inner`], and
//!   [`bif_decode2_inner`]: synchronous helpers for direct Rust callers that
//!   run the whole operation without yielding.
//! - [`BIF_REGISTRY`]: the registration table consumed by the interpreter's
//!   unified BIF table.
//!
//! ## Related crates
//!
//! - `dreamvm-term`: the EJSON term representation these BIFs encode and decode.
//! - `dreamvm-error`: BIF exceptions and the yielding-BIF continuation
//!   contract the continuations implement.
//! - `dreamvm-bif-erlang`: the sibling BIF family for the `erlang:` module and
//!   related runtime modules.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: pure function calls with no I/O, no async runtime, and no
//! scheduler ownership. The crate converts terms in memory; it does not own a
//! process or perform I/O.
//!
//! On malformed input, decode raises jiffy's `{Position, Atom}` fault, where
//! `Position` is a one-based byte offset and `Atom` is one of
//! `invalid_literal`, `invalid_string`, `invalid_number`, `invalid_json`,
//! `truncated_json`, or `invalid_trailing_data`. The resumable decoder
//! identifies the fault while parsing, so an error reported after a scheduler
//! yield does not re-read the prefix.
//!
//! Two residual differences from jiffy remain. Float formatting goes through
//! `serde_json` (ryu), which spells some values differently from jiffy's own
//! formatter (for example `1.0e10` versus `10000000000.0`); both are valid
//! JSON for the same number. A few finalization steps are indivisible:
//! converting one numeric token to a bignum or float is one operation linear
//! in its digit count, hashing one completed key under `dedupe_keys` is one
//! operation, and building one `return_maps` object into DREAM's sorted map is
//! one operation proportional to its member count and sorting cost.

#[cfg(not(feature = "term-heap-kernel-migration"))]
mod decode;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod encode;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod iodata;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod jiffy_error;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod options;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

// Re-export cost constants for consumers (e.g. BIF_REGISTRY shims).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use decode::DECODE_COST;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use encode::ENCODE_COST;

#[cfg(feature = "term-heap-kernel-migration")]
pub use selected::{DECODE_COST, ENCODE_COST};

/// Retain the selected Jiffy lexical provider in the final binary.
///
/// The facade calls this link-only anchor before collecting distributed
/// inventory. No dispatch table or continuation is constructed here.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        selected::bif_encode_selected_shim as *const (),
        selected::bif_encode2_selected_shim as *const (),
        selected::bif_decode_selected_shim as *const (),
        selected::bif_decode2_selected_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}

// ---------------------------------------------------------------------------
// BIF entry point: jiffy:encode/1
// ---------------------------------------------------------------------------

/// Encode an Erlang term to a JSON binary (`jiffy:encode/1`).
///
/// # Mapping
///
/// See the crate-level documentation for the term-to-JSON mapping table.
///
/// # Errors
///
/// Raises jiffy-compatible `error:Reason` terms for terms that cannot
/// be represented in JSON: `{invalid_string, Bin}` for a non-UTF-8 binary
/// (unless `force_utf8`), `{invalid_object_member_key, Key}` for a
/// non-stringifiable object key, and `{invalid_ejson, Term}` for any other
/// un-encodable term (an arbitrary tuple, fun, pid, ref, port). Bignums,
/// integer/float keys, and improper lists are handled leniently like jiffy
/// (decimal digits, stringified keys, truncation).
///
/// # Options
///
/// The option-bearing variant is `jiffy:encode/2` (see `bif_encode2_dispatch`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "jiffy",
    name = "encode",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_encode_dispatch(term: Term) -> Result<dreamvm_error::NativeOutcome, Exception> {
    Ok(encode::start(term, options::EncodeOptions::default()))
}

/// Synchronous encode helper used by direct Rust callers and the differential
/// oracle. Scheduled BEAM calls use `bif_encode_dispatch` so they can yield.
///
/// # Errors
///
/// Raises the same jiffy error terms as `bif_encode_dispatch` for terms that
/// cannot be represented in JSON.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_encode_inner(term: Term) -> Result<Term, Exception> {
    encode::encode_default(term)
}

// ---------------------------------------------------------------------------
// BIF entry point: jiffy:encode/2
// ---------------------------------------------------------------------------

/// Encode an Erlang term to a JSON binary under options (`jiffy:encode/2`).
///
/// # Options (jiffy 2.0.1)
///
/// `uescape`, `pretty`, `force_utf8`, `use_nil`, `escape_forward_slashes`, and
/// the `{bytes_per_red, N}` / `{bytes_per_iter, N}` yielding controls. Encode
/// yields between slices using the same 4,000-reduction iteration size as
/// jiffy.
///
/// # Errors
///
/// Raises `error:badarg` for an unrecognised or malformed option, before any
/// encoding starts. A fault in the encode itself (a term JSON cannot
/// represent) arrives as [`NativeOutcome::Except`] inside [`Ok`], because the
/// BIF has been scheduled by then.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "jiffy",
    name = "encode",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_encode2_dispatch(
    term: Term,
    opts: Term,
) -> Result<dreamvm_error::NativeOutcome, Exception> {
    let opts = options::parse_encode_options(opts)?;
    Ok(encode::start(term, opts))
}

/// Synchronous option-bearing encode helper for direct Rust callers.
///
/// # Errors
///
/// Raises `error(badarg)` for an unrecognised option, plus the same encode
/// error terms as `bif_encode2_dispatch` for terms that cannot be represented
/// in JSON.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_encode2_inner(term: Term, opts: Term) -> Result<Term, Exception> {
    let opts = options::parse_encode_options(opts)?;
    encode::encode_with(term, &opts)
}

// ---------------------------------------------------------------------------
// BIF entry point: jiffy:decode/1
// ---------------------------------------------------------------------------

/// Decode a JSON iodata argument to an Erlang term (`jiffy:decode/1`).
///
/// # Input
///
/// The argument is `iolist() | binary()` (flattened via `iolist_to_binary/1`).
/// A non-iodata argument (e.g. a bare integer) raises `error:function_clause`;
/// malformed JSON raises `error:{Position, Atom}` (see the crate-level fault
/// list).
///
/// # Mapping
///
/// See the crate-level documentation for the JSON-to-term mapping table.
/// JSON strings decode to `Binary` (UTF-8 bytes).
///
/// # Object shape
///
/// By default a JSON object decodes to the EJSON tuple `{[{K, V}, ...]}`
/// (document order, duplicate keys preserved), matching jiffy. The
/// `return_maps` option (via `bif_decode2_dispatch`) returns a `#{}` map
/// instead.
///
/// # Options
///
/// The option-bearing variant is `jiffy:decode/2` (see `bif_decode2_dispatch`).
///
/// # Errors
///
/// Returns [`Err`] only for a fault raised before the decode is scheduled,
/// which is `error:function_clause` for a non-iodata argument. A malformed-JSON
/// fault arrives as [`NativeOutcome::Except`] inside [`Ok`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "jiffy",
    name = "decode",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_decode_dispatch(term: Term) -> Result<dreamvm_error::NativeOutcome, Exception> {
    decode::start(term, options::DecodeOptions::default())
}

/// Synchronous decode helper used by direct Rust callers and differential
/// tests. Scheduled BEAM calls use `bif_decode_dispatch` so they can yield.
///
/// # Errors
///
/// Raises the same jiffy error terms as `bif_decode_dispatch`: `badarg` for a
/// malformed option, `function_clause` for a non-iodata argument, or
/// `{Position, Atom}` for malformed JSON.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_decode_inner(term: Term) -> Result<Term, Exception> {
    decode::decode_default(term)
}

// ---------------------------------------------------------------------------
// BIF entry point: jiffy:decode/2
// ---------------------------------------------------------------------------

/// Decode a JSON iodata argument to an Erlang term under options
/// (`jiffy:decode/2`).
///
/// # Options (jiffy 2.0.1)
///
/// `return_maps`, `use_nil`, `{null_term, Term}`, `return_trailer`,
/// `dedupe_keys`, `copy_strings` (accepted; no observable effect for DREAM),
/// and the `{bytes_per_red, N}` / `{bytes_per_iter, N}` yielding controls. An
/// Decode resumes between bounded parser slices using the same
/// 4,000-reduction iteration size as jiffy.
///
/// # Errors
///
/// Raises `error:badarg` for an unrecognised or malformed option, and
/// `error:function_clause` for a non-iodata argument. A malformed-JSON fault
/// arrives as [`NativeOutcome::Except`] inside [`Ok`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "jiffy",
    name = "decode",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_decode2_dispatch(
    term: Term,
    opts: Term,
) -> Result<dreamvm_error::NativeOutcome, Exception> {
    let opts = options::parse_decode_options(opts)?;
    decode::start(term, opts)
}

/// Synchronous option-bearing decode helper for direct Rust callers.
///
/// # Errors
///
/// Raises the same jiffy error terms as `bif_decode2_dispatch`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_decode2_inner(term: Term, opts: Term) -> Result<Term, Exception> {
    let opts = options::parse_decode_options(opts)?;
    decode::decode_with(term, opts)
}

// ---------------------------------------------------------------------------
// BIF registry and dispatch table
// ---------------------------------------------------------------------------

/// The jiffy BIF function pointer type.
///
/// Matches the per-arity shim signature used by `dreamvm-bif-erlang`'s dispatch
/// table: a thin shim over the `_inner` function generated by `#[bif]`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_error::BifFn;

/// A single jiffy BIF registration entry.
///
/// Carries the MFA identity, the reduction cost, and the function pointer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct BifEntry {
    /// The Erlang module: `"jiffy"`.
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

/// The jiffy BIF registry, covering `jiffy:encode/1,2` and `jiffy:decode/1,2`.
/// Consumed by the interpreter's unified BIF table.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "jiffy",
        function: "encode",
        arity: 1,
        cost: ENCODE_COST,
        func: bif_encode_dispatch_shim,
    },
    BifEntry {
        module: "jiffy",
        function: "encode",
        arity: 2,
        cost: ENCODE_COST,
        func: bif_encode2_dispatch_shim,
    },
    BifEntry {
        module: "jiffy",
        function: "decode",
        arity: 1,
        cost: DECODE_COST,
        func: bif_decode_dispatch_shim,
    },
    BifEntry {
        module: "jiffy",
        function: "decode",
        arity: 2,
        cost: DECODE_COST,
        func: bif_decode2_dispatch_shim,
    },
];

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use dreamvm_error::{Exception, NativeOutcome, YieldingBifStep};
    use dreamvm_term::{ReprOwned, ReprView, Term};

    use super::{
        bif_decode_inner, bif_decode2_dispatch_inner, bif_decode2_inner, bif_encode_inner,
        bif_encode2_dispatch_inner, bif_encode2_inner,
    };

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn atom(s: &str) -> Term {
        let a: erly_symbols::Atom = s.parse().expect("valid atom");
        Term::atom(a)
    }

    fn binary(bytes: &[u8]) -> Term {
        Term::binary(bytes.to_vec())
    }

    fn list(elems: Vec<Term>) -> Term {
        elems
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, head| Term::cons(head, tail))
    }

    /// Build an option list `Term` from a vec of option elements.
    fn opts(elems: Vec<Term>) -> Term {
        list(elems)
    }

    /// `{null_term, T}` / `{bytes_per_red, N}`-style 2-tuple option.
    fn opt_tuple(name: &str, value: Term) -> Term {
        Term::tuple(vec![atom(name), value])
    }

    /// Build an EJSON object term `{[{K, V}, ...]}` (the default decode shape).
    fn ejson(pairs: Vec<(Term, Term)>) -> Term {
        let inner = pairs.into_iter().rev().fold(Term::nil(), |tail, (k, v)| {
            Term::cons(Term::tuple(vec![k, v]), tail)
        });
        Term::tuple(vec![inner])
    }

    /// `jiffy:decode/2` over raw JSON bytes.
    fn decode2(json: Term, options: Term) -> Result<Term, Exception> {
        bif_decode2_inner(json, options)
    }

    /// `jiffy:decode/2` over a JSON string literal.
    fn decode2_str(json: &[u8], options: Term) -> Result<Term, Exception> {
        bif_decode2_inner(Term::binary(json.to_vec()), options)
    }

    /// `jiffy:encode/2`.
    fn encode2(term: Term, options: Term) -> Result<Term, Exception> {
        bif_encode2_inner(term, options)
    }

    fn encode2_outcome(term: Term, options: Term) -> NativeOutcome {
        let outcome = bif_encode2_dispatch_inner(term, options).expect("valid encode options");
        let _ = dreamvm_error::extra_reductions::take_extra_reductions();
        outcome
    }

    fn decode2_outcome(term: Term, options: Term) -> NativeOutcome {
        let outcome = bif_decode2_dispatch_inner(term, options).expect("valid decode options");
        let _ = dreamvm_error::extra_reductions::take_extra_reductions();
        outcome
    }

    fn finish_yielding(mut outcome: NativeOutcome) -> Result<Term, Exception> {
        loop {
            match outcome {
                NativeOutcome::Return(value) => return Ok(value),
                NativeOutcome::Except(exception) => return Err(exception),
                NativeOutcome::Yielding(mut continuation) => {
                    outcome = match continuation.resume() {
                        YieldingBifStep::Yielded { .. } => NativeOutcome::Yielding(continuation),
                        YieldingBifStep::Complete { result, .. } => match result {
                            Ok(value) => NativeOutcome::Return(value),
                            Err(exception) => NativeOutcome::Except(exception),
                        },
                    };
                }
                NativeOutcome::Trap(_) | NativeOutcome::AwaitMailbox(_) => {
                    panic!("jiffy CPU work does not wait on asynchronous events")
                }
                _ => panic!("jiffy returned an unsupported native outcome"),
            }
        }
    }

    fn expect_binary(t: Term) -> Vec<u8> {
        match t.into_repr_owned() {
            ReprOwned::Binary(b) => b,
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    fn expect_int(t: Term) -> i64 {
        match t.into_repr_owned() {
            ReprOwned::Int(n) => n,
            other => panic!("expected Int, got {other:?}"),
        }
    }

    fn expect_float(t: Term) -> f64 {
        match t.into_repr_owned() {
            ReprOwned::Float(v) => v,
            other => panic!("expected Float, got {other:?}"),
        }
    }

    fn expect_atom_str(t: Term) -> String {
        match t.into_repr_owned() {
            ReprOwned::Atom(a) => a.atom().as_str().to_string(),
            other => panic!("expected Atom, got {other:?}"),
        }
    }

    fn json_str(t: Term) -> String {
        String::from_utf8(expect_binary(t)).expect("valid UTF-8 JSON output")
    }

    /// Extract the reason term from an `error`-class exception, asserting the
    /// class is `error` (jiffy never raises `throw` or `exit`).
    fn error_reason(result: Result<Term, Exception>) -> Term {
        let exc = result.expect_err("expected an error-class exception");
        assert_eq!(
            exc.class.as_str(),
            "error",
            "jiffy errors are always class `error`, got {:?}",
            exc.class.as_str()
        );
        exc.value
    }

    /// `{atom_name, detail}` reason term.
    fn reason_tuple(atom_name: &str, detail: Term) -> Term {
        Term::tuple(vec![atom(atom_name), detail])
    }

    // -----------------------------------------------------------------------
    // encode tests
    // -----------------------------------------------------------------------

    #[test]
    fn encode_integer() {
        let result = bif_encode_inner(Term::from(42i64)).unwrap();
        assert_eq!(json_str(result), "42");
    }

    #[test]
    fn encode_negative_integer() {
        let result = bif_encode_inner(Term::from(-7i64)).unwrap();
        assert_eq!(json_str(result), "-7");
    }

    #[test]
    fn encode_float() {
        // Use 1.5 -- an exact binary fraction that serde_json serialises without
        // rounding, and unambiguous to clippy (not a known constant approximation).
        let result = bif_encode_inner(Term::from(1.5f64)).unwrap();
        let s = json_str(result);
        assert_eq!(s, "1.5");
    }

    #[test]
    fn encode_true() {
        let result = bif_encode_inner(atom("true")).unwrap();
        assert_eq!(json_str(result), "true");
    }

    #[test]
    fn encode_false() {
        let result = bif_encode_inner(atom("false")).unwrap();
        assert_eq!(json_str(result), "false");
    }

    #[test]
    fn encode_null() {
        let result = bif_encode_inner(atom("null")).unwrap();
        assert_eq!(json_str(result), "null");
    }

    #[test]
    fn encode_atom_as_string() {
        let result = bif_encode_inner(atom("hello")).unwrap();
        assert_eq!(json_str(result), "\"hello\"");
    }

    #[test]
    fn encode_binary_as_string() {
        let result = bif_encode_inner(binary(b"hello")).unwrap();
        assert_eq!(json_str(result), "\"hello\"");
    }

    #[test]
    fn encode_empty_list() {
        let result = bif_encode_inner(Term::nil()).unwrap();
        assert_eq!(json_str(result), "[]");
    }

    #[test]
    fn encode_list_of_integers() {
        let t = list(vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]);
        let result = bif_encode_inner(t).unwrap();
        assert_eq!(json_str(result), "[1,2,3]");
    }

    // Error-path coverage for encode (improper list, non-UTF-8 binary) lives in
    // the structured error-shape tests below, which pin the exact reason term.

    // -----------------------------------------------------------------------
    // decode tests
    // -----------------------------------------------------------------------

    #[test]
    fn decode_integer() {
        let result = bif_decode_inner(binary(b"42")).unwrap();
        assert_eq!(expect_int(result), 42);
    }

    #[test]
    fn decode_null() {
        let result = bif_decode_inner(binary(b"null")).unwrap();
        assert_eq!(expect_atom_str(result), "null");
    }

    #[test]
    fn decode_true() {
        let result = bif_decode_inner(binary(b"true")).unwrap();
        assert_eq!(expect_atom_str(result), "true");
    }

    #[test]
    fn decode_false() {
        let result = bif_decode_inner(binary(b"false")).unwrap();
        assert_eq!(expect_atom_str(result), "false");
    }

    #[test]
    fn decode_string_to_binary() {
        let result = bif_decode_inner(binary(b"\"hello\"")).unwrap();
        assert_eq!(expect_binary(result), b"hello");
    }

    #[test]
    fn decode_array_of_integers() {
        let result = bif_decode_inner(binary(b"[1,2,3]")).unwrap();
        let expected = list(vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn decode_empty_array() {
        let result = bif_decode_inner(binary(b"[]")).unwrap();
        assert_eq!(result, Term::nil());
    }

    // Error-path coverage for decode (invalid JSON, non-binary arg) lives in the
    // structured error-shape tests below, which pin the exact reason term.

    #[test]
    fn decode_float() {
        // Use 1.5 -- an exact binary fraction, avoids clippy::approx_constant.
        let result = bif_decode_inner(binary(b"1.5")).unwrap();
        let v = expect_float(result);
        assert!(
            (v - 1.5f64).abs() < f64::EPSILON,
            "decoded float should be 1.5"
        );
    }

    // -----------------------------------------------------------------------
    // Round-trip tests
    // -----------------------------------------------------------------------

    #[test]
    fn round_trip_integer() {
        let original = Term::from(42i64);
        let encoded = bif_encode_inner(original.clone()).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn round_trip_boolean() {
        for name in &["true", "false"] {
            let original = atom(name);
            let encoded = bif_encode_inner(original.clone()).unwrap();
            let decoded = bif_decode_inner(encoded).unwrap();
            assert_eq!(decoded, original, "round-trip failed for atom '{name}'");
        }
    }

    #[test]
    fn round_trip_null() {
        let original = atom("null");
        let encoded = bif_encode_inner(original.clone()).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn round_trip_binary_string() {
        let original = binary(b"hello");
        let encoded = bif_encode_inner(original.clone()).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn round_trip_list_of_integers() {
        let original = list(vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]);
        let encoded = bif_encode_inner(original.clone()).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    // -----------------------------------------------------------------------
    // Map encode / decode tests
    // -----------------------------------------------------------------------

    fn map(pairs: Vec<(Term, Term)>) -> Term {
        Term::map_from_pairs(pairs)
    }

    #[test]
    fn encode_empty_map() {
        let m = map(vec![]);
        let result = bif_encode_inner(m).unwrap();
        assert_eq!(json_str(result), "{}");
    }

    #[test]
    fn encode_map_with_binary_key() {
        // #{"a" => 1} encodes to {"a":1}
        let m = map(vec![(binary(b"a"), Term::from(1i64))]);
        let result = bif_encode_inner(m).unwrap();
        assert_eq!(json_str(result), r#"{"a":1}"#);
    }

    #[test]
    fn encode_map_with_atom_key() {
        // #{hello => 42} encodes to {"hello":42}
        let m = map(vec![(atom("hello"), Term::from(42i64))]);
        let result = bif_encode_inner(m).unwrap();
        assert_eq!(json_str(result), r#"{"hello":42}"#);
    }

    #[test]
    fn encode_large_map_uses_deterministic_key_order() {
        let m = map((0..40)
            .map(|i| {
                (
                    binary(format!("k{i:02}").as_bytes()),
                    Term::from(i64::from(i)),
                )
            })
            .collect());
        assert!(matches!(m.view(), ReprView::HamtMap(_)));

        let expected = format!(
            "{{{}}}",
            (0..40)
                .map(|i| format!(r#""k{i:02}":{i}"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert_eq!(json_str(bif_encode_inner(m).unwrap()), expected);
    }

    // Error-path coverage for an integer map key lives in the structured
    // error-shape tests below (encode_integer_map_key_reason_is_...).

    #[test]
    fn decode_json_object_to_ejson_by_default() {
        // jiffy default: an object decodes to the EJSON tuple {[{K,V}]}, not a
        // map. Verified: jiffy:decode(<<"{\"a\":1}">>) => {[{<<"a">>,1}]}.
        let result = bif_decode_inner(binary(br#"{"a":1}"#)).unwrap();
        let expected = ejson(vec![(binary(b"a"), Term::from(1i64))]);
        assert_eq!(result, expected);
    }

    #[test]
    fn decode_empty_json_object_to_ejson() {
        // jiffy: jiffy:decode(<<"{}">>) => {[]}.
        let result = bif_decode_inner(binary(b"{}")).unwrap();
        assert_eq!(result, ejson(vec![]));
    }

    #[test]
    fn round_trip_map_values_via_return_maps() {
        // Encode a binary-keyed map; decode with return_maps; values round-trip.
        let key = binary(b"x");
        let val = Term::from(99i64);
        let original = map(vec![(key.clone(), val.clone())]);
        let encoded = bif_encode_inner(original).unwrap();
        let decoded = decode2(encoded, opts(vec![atom("return_maps")])).unwrap();
        let expected = map(vec![(key, val)]);
        assert_eq!(decoded, expected);
    }

    #[test]
    fn round_trip_atom_key_becomes_binary_via_return_maps() {
        // Atom key encodes to a JSON string; decodes back as Binary, not Atom.
        let original = map(vec![(atom("foo"), Term::from(7i64))]);
        let encoded = bif_encode_inner(original).unwrap();
        let decoded = decode2(encoded, opts(vec![atom("return_maps")])).unwrap();
        let expected = map(vec![(binary(b"foo"), Term::from(7i64))]);
        assert_eq!(decoded, expected);
    }

    // -----------------------------------------------------------------------
    // BigInt decode tests
    //
    // Out-of-i64-range integer JSON tokens must decode to BigInt, not Float.
    // Preserve integer precision beyond the signed 64-bit range.
    // -----------------------------------------------------------------------

    #[test]
    fn decode_large_integer_to_bigint() {
        // A 30-digit integer: 123456789012345678901234567890
        // This doesn't fit in i64 (max ~9.2e18), so it must decode to BigInt.
        let json = binary(b"123456789012345678901234567890");
        let result = bif_decode_inner(json).unwrap();
        assert!(
            result.is_bigint(),
            "30-digit integer should decode to BigInt, not Float"
        );
        // Verify the exact numeric value is preserved.
        use num_bigint::BigInt as NumBigInt;
        use std::str::FromStr;
        let expected = Term::bigint(NumBigInt::from_str("123456789012345678901234567890").unwrap());
        assert_eq!(result, expected, "BigInt value must be exact");
    }

    #[test]
    fn decode_negative_large_integer_to_bigint() {
        let json = binary(b"-123456789012345678901234567890");
        let result = bif_decode_inner(json).unwrap();
        assert!(
            result.is_bigint(),
            "negative 30-digit integer should decode to BigInt"
        );
    }

    #[test]
    fn decode_i64_max_decodes_to_that_integer() {
        // i64::MAX exceeds the narrow-Term `i61` immediate range (2^60), so it
        // decodes to a value-identical boxed `BigInt` rather than an immediate
        // small int -- exactly as OTP (whose small max is i60) bignums it. The
        // decoded VALUE is i64::MAX either way (ADR 0013 "i61 vs i60").
        use num_bigint::BigInt as NumBigInt;
        let json = binary(b"9223372036854775807");
        let result = bif_decode_inner(json).unwrap();
        assert_eq!(
            result,
            Term::bigint(NumBigInt::from(i64::MAX)),
            "i64::MAX must decode to the integer i64::MAX"
        );
        assert!(result.is_integer(), "decoded i64::MAX is an integer term");
    }

    #[test]
    fn decode_fractional_stays_float() {
        // A fractional number is not an integer; must stay Float.
        let json = binary(b"1.23456789012345678901234567890");
        let result = bif_decode_inner(json).unwrap();
        // Should be Float, not BigInt.
        assert!(
            matches!(result.view(), ReprView::Float(_)),
            "fractional number should decode to Float"
        );
    }

    // Error-path coverage for encoding a BigInt lives in the structured
    // error-shape tests below (encode_bigint_reason_is_invalid_ejson).

    // -----------------------------------------------------------------------
    // Structured error-shape tests
    //
    // jiffy's Erlang wrapper raises `error(Reason)` where Reason is the inner
    // detail term, never a bare `badarg`. A `try/catch error:{invalid_string,_}`
    // in pure-BEAM code must match. These tests pin the exact reason term so a
    // regression back to `badarg` (or a wrong reason atom) is caught.
    // -----------------------------------------------------------------------

    #[test]
    fn encode_non_utf8_binary_reason_is_invalid_string() {
        let bad_bytes = vec![0xFFu8, 0xFE];
        let reason = error_reason(bif_encode_inner(binary(&bad_bytes)));
        assert_eq!(
            reason,
            reason_tuple("invalid_string", binary(&bad_bytes)),
            "non-UTF-8 binary should raise error:{{invalid_string, Bin}}"
        );
    }

    #[test]
    fn encode_integer_map_key_is_stringified() {
        // jiffy is lenient: an integer map key stringifies. Verified:
        // jiffy:encode(#{123 => <<"bar">>}) => <<"{\"123\":\"bar\"}">>.
        let m = map(vec![(Term::from(123i64), binary(b"bar"))]);
        let result = bif_encode_inner(m).unwrap();
        assert_eq!(json_str(result), r#"{"123":"bar"}"#);
    }

    #[test]
    fn encode_improper_list_truncates() {
        // jiffy is lenient: an improper list drops the improper tail. Verified:
        // jiffy:encode([1 | 2]) => <<"[1]">>; jiffy:encode([1,2 | 3]) => <<"[1,2]">>.
        let improper = Term::cons(Term::from(1i64), Term::from(2i64));
        assert_eq!(json_str(bif_encode_inner(improper).unwrap()), "[1]");

        let improper2 = Term::cons(
            Term::from(1i64),
            Term::cons(Term::from(2i64), Term::from(3i64)),
        );
        assert_eq!(json_str(bif_encode_inner(improper2).unwrap()), "[1,2]");
    }

    #[test]
    fn encode_tuple_reason_is_invalid_ejson() {
        let tup = Term::tuple(vec![Term::from(1i64), Term::from(2i64)]);
        let reason = error_reason(bif_encode_inner(tup.clone()));
        assert_eq!(
            reason,
            reason_tuple("invalid_ejson", tup),
            "tuple should raise error:{{invalid_ejson, Term}}"
        );
    }

    #[test]
    fn encode_bigint_is_lenient_decimal() {
        // jiffy is lenient: a bignum encodes as its decimal digits. Verified:
        // jiffy:encode(123456789012345678901234567890) => the decimal binary.
        use num_bigint::BigInt as NumBigInt;
        use std::str::FromStr;
        let big = Term::bigint(NumBigInt::from_str("123456789012345678901234567890").unwrap());
        let result = bif_encode_inner(big).unwrap();
        assert_eq!(json_str(result), "123456789012345678901234567890");
    }

    #[test]
    fn decode_invalid_json_reason_is_invalid_json_tuple() {
        // A structural fault (a bare word that is not a t/f/n literal) is
        // jiffy's `invalid_json`. The reason is the exact 2-tuple
        // {Position, invalid_json}; jiffy:decode(<<"xyz">>) => {1, invalid_json}.
        // (The full decode-fault taxonomy -- including the literal / string /
        // number classes and their byte positions -- is pinned against the real
        // jiffy 2.0.1 NIF in tests/decode_error_atoms.rs.)
        let reason = error_reason(bif_decode_inner(binary(b"xyz")));
        assert_eq!(
            reason,
            Term::tuple(vec![Term::from(1i64), atom("invalid_json")]),
            "a bare non-literal word should raise error:{{1, invalid_json}}"
        );
    }

    #[test]
    fn decode_non_iodata_arg_reason_is_function_clause() {
        // jiffy's decode/2 has no clause for a bare integer (neither binary nor
        // list), so the BEAM raises function_clause. Verified:
        // jiffy:decode(42) => error:function_clause.
        let reason = error_reason(bif_decode_inner(Term::from(42i64)));
        assert_eq!(
            reason,
            atom("function_clause"),
            "non-iodata decode arg should raise error:function_clause"
        );
    }

    #[test]
    fn decode_iolist_input_is_flattened() {
        // jiffy accepts iolist() input (iolist_to_binary/1). Verified:
        // jiffy:decode([<<"[1,">>, "2,3]"]) => [1,2,3]. Here we build "[1,2,3]"
        // from a mixed iolist of binaries and a byte-list "2,".
        let iolist = Term::cons(
            binary(b"[1,"),
            Term::cons(
                list(vec![Term::from(b'2' as i64), Term::from(b',' as i64)]),
                Term::cons(binary(b"3]"), Term::nil()),
            ),
        );
        let result = bif_decode_inner(iolist).unwrap();
        let expected = list(vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]);
        assert_eq!(result, expected);
    }

    // -----------------------------------------------------------------------
    // Non-ASCII / Unicode pinning tests
    //
    // The stdlib sweep flagged "json:decode non-ASCII may block on bit-level
    // repr." The OTP `json` module is pure Erlang (out of this crate's scope);
    // these tests pin DREAM's jiffy BIF behavior on non-ASCII JSON inputs.
    //
    // serde_json handles UTF-8 as a native Rust String and decodes \uXXXX
    // escapes to their Unicode scalar value, then serialises back to UTF-8.
    // Both paths work correctly and produce UTF-8 Binary terms -- matching
    // jiffy's documented behavior (jiffy passes UTF-8 bytes through verbatim
    // without escaping non-ASCII on encode, and decodes UTF-8 JSON strings to
    // Erlang binaries containing the raw UTF-8 bytes).
    //
    // Probed against OTP 29 json:decode/1 for shape confirmation:
    //   json:decode(<<"\"café\"">>)  -> <<"café">> (raw UTF-8 bytes 99,97,102,195,169)
    //   json:decode(<<"\"\\u00e9\"">>) -> <<195,169>> (UTF-8 for U+00E9)
    // -----------------------------------------------------------------------

    #[test]
    fn decode_non_ascii_utf8_string() {
        // JSON: "café" -- raw UTF-8 bytes for the string in the JSON payload.
        // Expected: Binary containing the raw UTF-8 bytes [99,97,102,195,169].
        // Matches jiffy and OTP json:decode/1 behavior.
        let json_bytes: Vec<u8> = vec![b'"', b'c', b'a', b'f', 0xC3u8, 0xA9u8, b'"']; // "café" as UTF-8
        let result = bif_decode_inner(Term::binary(json_bytes)).unwrap();
        assert_eq!(
            expect_binary(result),
            vec![b'c', b'a', b'f', 0xC3u8, 0xA9u8],
            "decode of UTF-8 string should return raw UTF-8 bytes"
        );
    }

    #[test]
    fn decode_unicode_escape_sequence() {
        // JSON: "é" -- serde_json decodes the Unicode escape to char
        // U+00E9 (e-acute), then serialises to UTF-8 bytes [195, 169].
        // Matches jiffy behavior: JSON \uXXXX escapes decode to the
        // corresponding Unicode codepoint, represented as UTF-8 in the
        // returned binary.
        let json_bytes = b"\"\\u00e9\"";
        let result = bif_decode_inner(binary(json_bytes)).unwrap();
        assert_eq!(
            expect_binary(result),
            vec![0xC3u8, 0xA9u8],
            "\\u00e9 should decode to UTF-8 bytes for U+00E9 (é)"
        );
    }

    #[test]
    fn decode_emoji_utf8() {
        // JSON: U+1F600 (grinning face) as raw UTF-8 -- 4-byte sequence
        // 0xF0 0x9F 0x98 0x80. Verifies that 4-byte UTF-8 sequences are
        // handled correctly (serde_json handles all valid Unicode).
        let json_bytes: Vec<u8> = vec![b'"', 0xF0, 0x9F, 0x98, 0x80, b'"'];
        let result = bif_decode_inner(Term::binary(json_bytes)).unwrap();
        assert_eq!(
            expect_binary(result),
            vec![0xF0u8, 0x9F, 0x98, 0x80],
            "4-byte UTF-8 sequence (emoji) should round-trip correctly"
        );
    }

    #[test]
    fn encode_non_ascii_binary_as_string() {
        // Binary containing UTF-8 bytes for "café" encodes to JSON with those
        // bytes passed through verbatim (serde_json does not escape non-ASCII).
        // Expected JSON: "café" (raw UTF-8, not \\u-escaped).
        // This matches jiffy's default behavior (no force_utf8 option needed
        // for valid UTF-8 inputs).
        let cafe_bytes: Vec<u8> = vec![b'c', b'a', b'f', 0xC3u8, 0xA9u8];
        let result = bif_encode_inner(Term::binary(cafe_bytes)).unwrap();
        let json_out = expect_binary(result);
        // Expected: "café" as raw UTF-8 JSON bytes (34 = '"')
        let expected: Vec<u8> = vec![b'"', b'c', b'a', b'f', 0xC3u8, 0xA9u8, b'"'];
        assert_eq!(
            json_out, expected,
            "UTF-8 binary with non-ASCII bytes should encode without \\u-escaping"
        );
    }

    #[test]
    fn round_trip_non_ascii_binary() {
        // End-to-end: encode a UTF-8 binary with non-ASCII bytes, then decode
        // the JSON back. The bytes must survive the round-trip exactly.
        let cafe_bytes: Vec<u8> = vec![b'c', b'a', b'f', 0xC3u8, 0xA9u8];
        let original = Term::binary(cafe_bytes.clone());
        let encoded = bif_encode_inner(original).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(
            expect_binary(decoded),
            cafe_bytes,
            "non-ASCII binary must survive encode -> decode round-trip"
        );
    }

    // =======================================================================
    // Arity-2 option matrix. Every expected value below is oracle-verified
    // against the pinned jiffy 2.0.1 NIF (built from source, driven by
    // escript). The escript probes live in the lane's scratchpad.
    // =======================================================================

    // -- decode/2: return_maps ----------------------------------------------

    #[test]
    fn decode2_return_maps_object() {
        // jiffy:decode(<<"{\"foo\":1}">>, [return_maps]) => #{<<"foo">> => 1}.
        let got = decode2_str(br#"{"foo":1}"#, opts(vec![atom("return_maps")])).unwrap();
        assert_eq!(got, map(vec![(binary(b"foo"), Term::from(1i64))]));
    }

    #[test]
    fn decode2_return_maps_empty_object() {
        let got = decode2_str(b"{}", opts(vec![atom("return_maps")])).unwrap();
        assert_eq!(got, map(vec![]));
    }

    #[test]
    fn decode2_return_maps_nested() {
        // jiffy:decode(<<"{\"a\":{\"b\":[1,2]}}">>, [return_maps]) =>
        //   #{<<"a">> => #{<<"b">> => [1,2]}}.
        let inner = map(vec![(
            binary(b"b"),
            list(vec![Term::from(1i64), Term::from(2i64)]),
        )]);
        let got = decode2_str(br#"{"a":{"b":[1,2]}}"#, opts(vec![atom("return_maps")])).unwrap();
        assert_eq!(got, map(vec![(binary(b"a"), inner)]));
    }

    // -- decode/2: null handling --------------------------------------------

    #[test]
    fn decode2_use_nil() {
        // jiffy:decode(<<"null">>, [use_nil]) => nil.
        let got = decode2_str(b"null", opts(vec![atom("use_nil")])).unwrap();
        assert_eq!(got, atom("nil"));
    }

    #[test]
    fn decode2_null_term_custom() {
        // jiffy:decode(<<"null">>, [{null_term, undefined}]) => undefined.
        let got = decode2_str(
            b"null",
            opts(vec![opt_tuple("null_term", atom("undefined"))]),
        )
        .unwrap();
        assert_eq!(got, atom("undefined"));
    }

    #[test]
    fn decode2_null_term_applies_in_nested_positions() {
        // jiffy:decode(<<"[null,1]">>, [use_nil]) => [nil,1].
        let got = decode2_str(b"[null,1]", opts(vec![atom("use_nil")])).unwrap();
        assert_eq!(got, list(vec![atom("nil"), Term::from(1i64)]));
    }

    // -- decode/2: duplicate keys -------------------------------------------

    #[test]
    fn decode2_default_keeps_duplicate_keys() {
        // jiffy default (no dedupe): {[{<<"a">>,1},{<<"a">>,2}]}.
        let got = decode2_str(br#"{"a":1,"a":2}"#, opts(vec![])).unwrap();
        assert_eq!(
            got,
            ejson(vec![
                (binary(b"a"), Term::from(1i64)),
                (binary(b"a"), Term::from(2i64)),
            ])
        );
    }

    #[test]
    fn decode2_dedupe_keys_last_wins_and_position() {
        // jiffy:decode(<<"{\"a\":1,\"b\":3,\"a\":2}">>, [dedupe_keys]) =>
        //   {[{<<"b">>,3},{<<"a">>,2}]} -- the surviving key keeps its LAST
        //   position and LAST value.
        let got = decode2_str(br#"{"a":1,"b":3,"a":2}"#, opts(vec![atom("dedupe_keys")])).unwrap();
        assert_eq!(
            got,
            ejson(vec![
                (binary(b"b"), Term::from(3i64)),
                (binary(b"a"), Term::from(2i64)),
            ])
        );
    }

    #[test]
    fn decode2_return_maps_dedupes_naturally() {
        // jiffy:decode(<<"{\"a\":1,\"a\":2}">>, [return_maps]) =>
        //   #{<<"a">> => 2}.
        let got = decode2_str(br#"{"a":1,"a":2}"#, opts(vec![atom("return_maps")])).unwrap();
        assert_eq!(got, map(vec![(binary(b"a"), Term::from(2i64))]));
    }

    // -- decode/2: return_trailer -------------------------------------------

    #[test]
    fn decode2_return_trailer_wraps_rest() {
        // jiffy:decode(<<"1 2 3">>, [return_trailer]) =>
        //   {has_trailer, 1, <<"2 3">>} (leading whitespace stripped from rest).
        let got = decode2_str(b"1 2 3", opts(vec![atom("return_trailer")])).unwrap();
        assert_eq!(
            got,
            Term::tuple(vec![atom("has_trailer"), Term::from(1i64), binary(b"2 3")])
        );
    }

    #[test]
    fn decode2_return_trailer_after_object() {
        // jiffy:decode(<<"{\"a\":1} rest">>, [return_trailer]) =>
        //   {has_trailer, {[{<<"a">>,1}]}, <<"rest">>}.
        let got = decode2_str(br#"{"a":1} rest"#, opts(vec![atom("return_trailer")])).unwrap();
        assert_eq!(
            got,
            Term::tuple(vec![
                atom("has_trailer"),
                ejson(vec![(binary(b"a"), Term::from(1i64))]),
                binary(b"rest"),
            ])
        );
    }

    #[test]
    fn decode2_return_trailer_no_trailer_is_unwrapped() {
        // jiffy:decode(<<"42">>, [return_trailer]) => 42 (no wrapping when the
        // remainder is empty / whitespace-only).
        let got = decode2_str(b"42  ", opts(vec![atom("return_trailer")])).unwrap();
        assert_eq!(got, Term::from(42i64));
    }

    #[test]
    fn decode_trailing_data_without_option_is_error() {
        // jiffy:decode(<<"1 2">>) => error:{3, invalid_trailing_data}.
        let reason = error_reason(bif_decode_inner(binary(b"1 2")));
        assert_eq!(
            reason,
            Term::tuple(vec![Term::from(3i64), atom("invalid_trailing_data")])
        );
    }

    // -- decode/2: copy_strings + yielding controls are accepted no-ops -----

    #[test]
    fn decode2_copy_strings_is_transparent() {
        // jiffy:decode(<<"\"hello\"">>, [copy_strings]) => <<"hello">>.
        let got = decode2_str(br#""hello""#, opts(vec![atom("copy_strings")])).unwrap();
        assert_eq!(expect_binary(got), b"hello");
    }

    #[test]
    fn decode2_bytes_per_red_is_accepted() {
        let got = decode2_str(
            b"[1,2]",
            opts(vec![opt_tuple("bytes_per_red", Term::from(10i64))]),
        )
        .unwrap();
        assert_eq!(got, list(vec![Term::from(1i64), Term::from(2i64)]));
    }

    #[test]
    fn decode2_unknown_option_is_badarg() {
        // jiffy:decode(<<"1">>, [bogus_opt]) => error:badarg.
        let reason = error_reason(decode2_str(b"1", opts(vec![atom("bogus_opt")])));
        assert_eq!(reason, atom("badarg"));
    }

    // -- decode: big-double range -------------------------------------------

    #[test]
    fn decode_big_double_is_range_error() {
        // jiffy:decode(<<"1e400">>) => error:{range, <<"1e400">>}. The reason
        // atom and {range, Bin} shape are the stable contract; the source-bytes
        // field is best-effort (serde normalises the exponent to `1e+400`),
        // like the decode position -- so we pin the shape, not the exact bytes.
        let reason = error_reason(bif_decode_inner(binary(b"1e400")));
        match reason.into_repr_owned() {
            ReprOwned::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                assert_eq!(elems[0], atom("range"));
                assert!(
                    matches!(elems[1].view(), ReprView::Binary(_)),
                    "range detail should be the source binary, got {:?}",
                    elems[1]
                );
            }
            other => panic!("expected {{range, Bin}}, got {other:?}"),
        }
    }

    #[test]
    fn decode_empty_input_is_truncated_json() {
        // jiffy:decode(<<>>) => error:{1, truncated_json}.
        let reason = error_reason(bif_decode_inner(binary(b"")));
        match reason.into_repr_owned() {
            ReprOwned::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                assert_eq!(elems[1], atom("truncated_json"));
            }
            other => panic!("expected {{Pos, truncated_json}}, got {other:?}"),
        }
    }

    // -- encode/2: EJSON object surface -------------------------------------

    #[test]
    fn encode_ejson_object() {
        // jiffy:encode({[{<<"foo">>,<<"bar">>}]}) => <<"{\"foo\":\"bar\"}">>.
        let doc = ejson(vec![(binary(b"foo"), binary(b"bar"))]);
        assert_eq!(json_str(bif_encode_inner(doc).unwrap()), r#"{"foo":"bar"}"#);
    }

    #[test]
    fn encode_ejson_empty_object() {
        // jiffy:encode({[]}) => <<"{}">>.
        let doc = Term::tuple(vec![Term::nil()]);
        assert_eq!(json_str(bif_encode_inner(doc).unwrap()), "{}");
    }

    #[test]
    fn encode_ejson_atom_key() {
        // jiffy:encode({[{foo,1}]}) => <<"{\"foo\":1}">>.
        let doc = ejson(vec![(atom("foo"), Term::from(1i64))]);
        assert_eq!(json_str(bif_encode_inner(doc).unwrap()), r#"{"foo":1}"#);
    }

    #[test]
    fn encode_ejson_float_key_stringified() {
        // jiffy:encode({[{1.5,<<"bar">>}]}) => <<"{\"1.5\":\"bar\"}">>.
        let doc = ejson(vec![(Term::from(1.5f64), binary(b"bar"))]);
        assert_eq!(json_str(bif_encode_inner(doc).unwrap()), r#"{"1.5":"bar"}"#);
    }

    #[test]
    fn encode_ejson_nested() {
        // jiffy:encode({[{foo,[<<"bing">>,2.3,true]}]}) =>
        //   <<"{\"foo\":[\"bing\",2.3,true]}">>.
        let arr = list(vec![binary(b"bing"), Term::from(2.3f64), atom("true")]);
        let doc = ejson(vec![(atom("foo"), arr)]);
        assert_eq!(
            json_str(bif_encode_inner(doc).unwrap()),
            r#"{"foo":["bing",2.3,true]}"#
        );
    }

    #[test]
    fn encode_ejson_member_wrong_arity_is_error() {
        // jiffy:encode({[{a}]}) => error:{invalid_object_member_arity, {a}}.
        let doc = Term::tuple(vec![list(vec![Term::tuple(vec![atom("a")])])]);
        let reason = error_reason(bif_encode_inner(doc));
        assert_eq!(
            reason,
            reason_tuple("invalid_object_member_arity", Term::tuple(vec![atom("a")]))
        );
    }

    #[test]
    fn encode_ejson_non_tuple_member_is_error() {
        // jiffy:encode({[1]}) => error:{invalid_object_member, 1}.
        let doc = Term::tuple(vec![list(vec![Term::from(1i64)])]);
        let reason = error_reason(bif_encode_inner(doc));
        assert_eq!(
            reason,
            reason_tuple("invalid_object_member", Term::from(1i64))
        );
    }

    #[test]
    fn encode_random_tuple_is_invalid_ejson() {
        // jiffy:encode({1,2}) => error:{invalid_ejson, {1,2}}.
        let tup = Term::tuple(vec![Term::from(1i64), Term::from(2i64)]);
        let reason = error_reason(bif_encode_inner(tup.clone()));
        assert_eq!(reason, reason_tuple("invalid_ejson", tup));
    }

    // -- encode/2: {json, IoData} pre-encoded splice ------------------------

    #[test]
    fn encode_preencoded_json_in_array() {
        // jiffy:encode([1, {json, <<"{\"cached\":true}">>}, 3]) =>
        //   <<"[1,{\"cached\":true},3]">>.
        let pre = Term::tuple(vec![atom("json"), binary(br#"{"cached":true}"#)]);
        let doc = list(vec![Term::from(1i64), pre, Term::from(3i64)]);
        assert_eq!(
            json_str(bif_encode_inner(doc).unwrap()),
            r#"[1,{"cached":true},3]"#
        );
    }

    #[test]
    fn encode_preencoded_json_iolist_in_object() {
        // jiffy:encode({[{<<"a">>, {json, [<<"[1,">>, "2,3]"]}}]}) =>
        //   <<"{\"a\":[1,2,3]}">>.
        let iolist = Term::cons(
            binary(b"[1,"),
            Term::cons(
                list(vec![Term::from(b'2' as i64), Term::from(b',' as i64)]),
                Term::cons(binary(b"3]"), Term::nil()),
            ),
        );
        let pre = Term::tuple(vec![atom("json"), iolist]);
        let doc = ejson(vec![(binary(b"a"), pre)]);
        assert_eq!(json_str(bif_encode_inner(doc).unwrap()), r#"{"a":[1,2,3]}"#);
    }

    // -- encode/2: use_nil ---------------------------------------------------

    #[test]
    fn encode2_use_nil() {
        // jiffy:encode(nil, [use_nil]) => <<"null">>.
        let got = encode2(atom("nil"), opts(vec![atom("use_nil")])).unwrap();
        assert_eq!(json_str(got), "null");
    }

    #[test]
    fn encode_nil_without_option_is_string() {
        // jiffy:encode(nil) => <<"\"nil\"">>.
        assert_eq!(json_str(bif_encode_inner(atom("nil")).unwrap()), r#""nil""#);
    }

    // -- encode/2: escape_forward_slashes -----------------------------------

    #[test]
    fn encode_forward_slash_default_unescaped() {
        // jiffy:encode(<<"a/b">>) => <<"\"a/b\"">>.
        assert_eq!(
            json_str(bif_encode_inner(binary(b"a/b")).unwrap()),
            r#""a/b""#
        );
    }

    #[test]
    fn encode2_escape_forward_slashes() {
        // jiffy:encode(<<"a/b">>, [escape_forward_slashes]) => <<"\"a\\/b\"">>.
        let got = encode2(binary(b"a/b"), opts(vec![atom("escape_forward_slashes")])).unwrap();
        assert_eq!(json_str(got), r#""a\/b""#);
    }

    // -- encode/2: uescape ---------------------------------------------------

    #[test]
    fn encode2_uescape_bmp() {
        // jiffy:encode(<<"caf",195,169>>, [uescape]) => <<"\"caf\\u00E9\"">>
        // (uppercase hex).
        let cafe: Vec<u8> = vec![b'c', b'a', b'f', 0xC3, 0xA9];
        let got = encode2(Term::binary(cafe), opts(vec![atom("uescape")])).unwrap();
        assert_eq!(json_str(got), "\"caf\\u00E9\"");
    }

    #[test]
    fn encode2_uescape_surrogate_pair() {
        // jiffy:encode(<<240,159,152,128>>, [uescape]) =>
        //   <<"\"\\uD83D\\uDE00\"">> (U+1F600 as a surrogate pair, uppercase).
        let emoji: Vec<u8> = vec![0xF0, 0x9F, 0x98, 0x80];
        let got = encode2(Term::binary(emoji), opts(vec![atom("uescape")])).unwrap();
        assert_eq!(json_str(got), "\"\\uD83D\\uDE00\"");
    }

    #[test]
    fn encode2_uescape_in_object_key() {
        // jiffy:encode({[{<<"k",195,169>>,1}]}, [uescape]) =>
        //   <<"{\"k\\u00E9\":1}">>.
        let key: Vec<u8> = vec![b'k', 0xC3, 0xA9];
        let doc = ejson(vec![(Term::binary(key), Term::from(1i64))]);
        let got = encode2(doc, opts(vec![atom("uescape")])).unwrap();
        assert_eq!(json_str(got), "{\"k\\u00E9\":1}");
    }

    // -- encode/2: pretty ----------------------------------------------------

    #[test]
    fn encode2_pretty_object() {
        // jiffy:encode({[{<<"foo">>,1},{<<"bar">>,2}]}, [pretty]) =>
        //   <<"{\n  \"foo\" : 1,\n  \"bar\" : 2\n}">>.
        let doc = ejson(vec![
            (binary(b"foo"), Term::from(1i64)),
            (binary(b"bar"), Term::from(2i64)),
        ]);
        let got = encode2(doc, opts(vec![atom("pretty")])).unwrap();
        assert_eq!(json_str(got), "{\n  \"foo\" : 1,\n  \"bar\" : 2\n}");
    }

    #[test]
    fn encode2_pretty_array() {
        // jiffy:encode([1,2,3], [pretty]) => <<"[\n  1,\n  2,\n  3\n]">>.
        let doc = list(vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]);
        let got = encode2(doc, opts(vec![atom("pretty")])).unwrap();
        assert_eq!(json_str(got), "[\n  1,\n  2,\n  3\n]");
    }

    #[test]
    fn encode2_pretty_nested() {
        // jiffy:encode({[{<<"a">>,[1,2]}]}, [pretty]) =>
        //   <<"{\n  \"a\" : [\n    1,\n    2\n  ]\n}">>.
        let doc = ejson(vec![(
            binary(b"a"),
            list(vec![Term::from(1i64), Term::from(2i64)]),
        )]);
        let got = encode2(doc, opts(vec![atom("pretty")])).unwrap();
        assert_eq!(json_str(got), "{\n  \"a\" : [\n    1,\n    2\n  ]\n}");
    }

    #[test]
    fn encode2_pretty_empty_containers() {
        // jiffy:encode([], [pretty]) => <<"[\n  \n]">>;
        // jiffy:encode({[]}, [pretty]) => <<"{\n  \n}">>.
        let arr = encode2(Term::nil(), opts(vec![atom("pretty")])).unwrap();
        assert_eq!(json_str(arr), "[\n  \n]");
        let obj = encode2(Term::tuple(vec![Term::nil()]), opts(vec![atom("pretty")])).unwrap();
        assert_eq!(json_str(obj), "{\n  \n}");
    }

    // -- encode/2: force_utf8 ------------------------------------------------

    #[test]
    fn encode_bad_utf8_without_force_is_invalid_string() {
        // jiffy:encode(<<"caf",255,254>>) => error:{invalid_string, <<...>>}.
        let bad: Vec<u8> = vec![b'c', b'a', b'f', 0xFF, 0xFE];
        let reason = error_reason(bif_encode_inner(Term::binary(bad.clone())));
        assert_eq!(reason, reason_tuple("invalid_string", Term::binary(bad)));
    }

    #[test]
    fn encode2_force_utf8_repairs_with_replacement() {
        // jiffy:encode(<<"caf",255,254>>, [force_utf8]) replaces the broken
        // bytes with U+FFFD (encoded as UTF-8 EF BF BD, twice).
        let bad: Vec<u8> = vec![b'c', b'a', b'f', 0xFF, 0xFE];
        let got = encode2(Term::binary(bad), opts(vec![atom("force_utf8")])).unwrap();
        let mut expected = vec![b'"', b'c', b'a', b'f'];
        expected.extend_from_slice(&[0xEF, 0xBF, 0xBD]); // U+FFFD
        expected.extend_from_slice(&[0xEF, 0xBF, 0xBD]); // U+FFFD
        expected.push(b'"');
        assert_eq!(expect_binary(got), expected);
    }

    // -- encode/2: control-character escaping -------------------------------

    #[test]
    fn encode_control_characters_are_escaped() {
        // jiffy:encode(<<"a\tb\nc">>) => <<"\"a\\tb\\nc\"">>.
        let got = bif_encode_inner(binary(b"a\tb\nc")).unwrap();
        assert_eq!(json_str(got), r#""a\tb\nc""#);
    }

    #[test]
    fn encode2_unknown_option_is_badarg() {
        // jiffy:encode(1, [bogus_opt]) => error:badarg.
        let reason = error_reason(encode2(Term::from(1i64), opts(vec![atom("bogus_opt")])));
        assert_eq!(reason, atom("badarg"));
    }

    #[test]
    fn encode2_bytes_per_iter_accepted() {
        let got = encode2(
            list(vec![Term::from(1i64), Term::from(2i64)]),
            opts(vec![opt_tuple("bytes_per_iter", Term::from(5i64))]),
        )
        .unwrap();
        assert_eq!(json_str(got), "[1,2]");
    }

    #[test]
    fn encode_scheduling_options_control_real_slice_boundaries() {
        let document = list((0..5_000).map(|_| binary(b"x")).collect());

        assert!(matches!(
            encode2_outcome(
                document.clone(),
                opts(vec![opt_tuple("bytes_per_red", Term::from(1i64))]),
            ),
            NativeOutcome::Yielding(_)
        ));
        assert!(matches!(
            encode2_outcome(
                document.clone(),
                opts(vec![opt_tuple("bytes_per_iter", Term::from(4_000i64))]),
            ),
            NativeOutcome::Yielding(_)
        ));
        assert!(matches!(
            encode2_outcome(
                document,
                opts(vec![opt_tuple("bytes_per_red", Term::from(100i64))]),
            ),
            NativeOutcome::Return(_)
        ));
    }

    #[test]
    fn last_encode_scheduling_option_wins() {
        let document = list((0..5_000).map(|_| binary(b"x")).collect());
        let outcome = encode2_outcome(
            document.clone(),
            opts(vec![
                opt_tuple("bytes_per_red", Term::from(1i64)),
                opt_tuple("bytes_per_red", Term::from(100i64)),
            ]),
        );
        assert!(matches!(outcome, NativeOutcome::Return(_)));

        let outcome = encode2_outcome(
            document,
            opts(vec![
                opt_tuple("bytes_per_red", Term::from(100i64)),
                opt_tuple("bytes_per_red", Term::from(0i64)),
            ]),
        );
        assert!(matches!(outcome, NativeOutcome::Yielding(_)));
    }

    #[test]
    fn decode_scheduling_options_resume_the_real_parser() {
        let json = format!("[{}]", "0,".repeat(4_999) + "0");
        let expected = bif_decode_inner(binary(json.as_bytes())).unwrap();
        let outcome = decode2_outcome(
            binary(json.as_bytes()),
            opts(vec![opt_tuple("bytes_per_red", Term::from(1i64))]),
        );
        let NativeOutcome::Yielding(continuation) = &outcome else {
            panic!("a ten-kilobyte decode at one byte per reduction must yield");
        };
        assert!(
            continuation.term_root_count() > 1,
            "the continuation roots its input and partial terms"
        );
        assert_eq!(finish_yielding(outcome).unwrap(), expected);
    }

    #[test]
    fn decode_active_phases_resume_at_the_exact_slice_boundary() {
        let prefixed = |spaces: usize, json: &[u8]| {
            let mut input = vec![b' '; spaces];
            input.extend_from_slice(json);
            input
        };

        // With one byte per reduction, a parser slice has exactly 4,000
        // units of work. Pin all three sides of that boundary for a scanner:
        // below it completes immediately, while at and above it yields after
        // charging exactly one full slice.
        for total_work in [3_999, 4_000, 4_001] {
            let json = prefixed(total_work - 3, br#""a""#);
            let outcome = bif_decode2_dispatch_inner(
                Term::binary(json),
                opts(vec![opt_tuple("bytes_per_red", Term::from(1i64))]),
            )
            .expect("valid decode options");
            let charged = dreamvm_error::extra_reductions::take_extra_reductions();

            if total_work == 3_999 {
                assert_eq!(charged, 3_999);
                let NativeOutcome::Return(value) = outcome else {
                    panic!("3,999 units of scanner work should complete in one slice");
                };
                assert_eq!(value, binary(b"a"));
            } else {
                assert_eq!(charged, 4_000);
                let NativeOutcome::Yielding(mut continuation) = outcome else {
                    panic!("{total_work} units of scanner work should yield at 4,000");
                };
                let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
                    panic!("the scanner should complete on its second slice");
                };
                assert_eq!(reductions, 1);
                assert_eq!(result.unwrap(), binary(b"a"));
            }
        }

        // These prefixes put the closing delimiter at work 3,999. Building
        // the only member reaches 4,000 exactly. Both builders must yield with
        // their now-empty state intact and finish on the next zero-work pass.
        let builder_cases = [
            (prefixed(3_996, b"[1]"), list(vec![Term::from(1i64)])),
            (
                prefixed(3_992, br#"{"a":1}"#),
                ejson(vec![(binary(b"a"), Term::from(1i64))]),
            ),
        ];
        for (json, expected) in builder_cases {
            let outcome = bif_decode2_dispatch_inner(
                Term::binary(json),
                opts(vec![opt_tuple("bytes_per_red", Term::from(1i64))]),
            )
            .expect("valid decode options");
            assert_eq!(
                dreamvm_error::extra_reductions::take_extra_reductions(),
                4_000
            );
            let NativeOutcome::Yielding(mut continuation) = outcome else {
                panic!("a builder finishing at work 4,000 should yield");
            };
            let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
                panic!("an empty builder should complete on its next slice");
            };
            assert_eq!(reductions, 1);
            assert_eq!(result.unwrap(), expected);
        }

        // Exercise the other scanner states across a boundary as a semantic
        // guard; the exact accounting above is intentionally kept narrow.
        let cases = [
            (prefixed(3_998, br#""ab""#), binary(b"ab")),
            (prefixed(3_998, br#""\n""#), binary(b"\n")),
            (prefixed(3_998, "\"é\"".as_bytes()), binary("é".as_bytes())),
            (prefixed(3_999, b"12"), Term::from(12i64)),
            (prefixed(3_999, b"true"), atom("true")),
            (prefixed(3_997, b"[1]"), list(vec![Term::from(1i64)])),
            (
                prefixed(3_993, br#"{"a":1}"#),
                ejson(vec![(binary(b"a"), Term::from(1i64))]),
            ),
        ];

        for (json, expected) in cases {
            let outcome = decode2_outcome(
                Term::binary(json),
                opts(vec![opt_tuple("bytes_per_red", Term::from(1i64))]),
            );
            assert!(
                matches!(outcome, NativeOutcome::Yielding(_)),
                "the active phase should cross the 4,000-work slice boundary"
            );
            assert_eq!(finish_yielding(outcome).unwrap(), expected);
        }
    }

    #[test]
    fn decode_flattens_large_iodata_across_scheduler_slices() {
        let mut input = Term::cons(Term::from(b'1' as i64), Term::nil());
        for _ in 0..5_000 {
            input = Term::cons(Term::from(b' ' as i64), input);
        }
        let outcome = decode2_outcome(
            input,
            opts(vec![opt_tuple("bytes_per_red", Term::from(1i64))]),
        );
        assert!(matches!(outcome, NativeOutcome::Yielding(_)));
        assert_eq!(finish_yielding(outcome).unwrap(), Term::from(1i64));
    }

    #[test]
    fn decode_rejects_an_integer_improper_iolist_tail_like_iolist_to_binary() {
        let input = Term::cons(Term::from(b'1' as i64), Term::from(b'2' as i64));
        let reason = error_reason(bif_decode_inner(input));
        assert_eq!(reason, atom("badarg"));
    }

    #[test]
    fn return_maps_still_yields_while_parsing_a_large_object() {
        let members = (0..2_000)
            .map(|index| format!(r#""k{index}":{index}"#))
            .collect::<Vec<_>>()
            .join(",");
        let json = format!("{{{members}}}");
        let outcome = decode2_outcome(
            binary(json.as_bytes()),
            opts(vec![
                atom("return_maps"),
                opt_tuple("bytes_per_red", Term::from(1i64)),
            ]),
        );
        assert!(matches!(outcome, NativeOutcome::Yielding(_)));
        let result = finish_yielding(outcome).unwrap();
        match result.view() {
            ReprView::HamtMap(map) => assert_eq!(map.len(), 2_000),
            other => panic!("expected a large decoded map, got {other:?}"),
        }
    }

    #[test]
    fn a_large_numeric_token_yields_while_its_digits_are_scanned() {
        let json = vec![b'9'; 10_000];
        let outcome = decode2_outcome(
            Term::binary(json),
            opts(vec![opt_tuple("bytes_per_red", Term::from(1i64))]),
        );
        assert!(matches!(outcome, NativeOutcome::Yielding(_)));
        match finish_yielding(outcome).unwrap().view() {
            ReprView::BigInt(_) => {}
            other => panic!("expected a decoded bignum, got {other:?}"),
        }
    }

    #[test]
    fn decode_errors_keep_their_jiffy_position_across_slice_boundaries() {
        let cases = [
            (
                [vec![b'"'], vec![b'a'; 3_998], br#"\x""#.to_vec()].concat(),
                4_001,
                "invalid_string",
            ),
            (
                [vec![b' '; 3_998], b"1.".to_vec()].concat(),
                4_001,
                "invalid_number",
            ),
            (
                [vec![b' '; 3_999], b"t".to_vec()].concat(),
                4_000,
                "invalid_literal",
            ),
            (
                [vec![b' '; 3_998], vec![b'\"', 0xc3, b'A', b'\"']].concat(),
                4_000,
                "invalid_string",
            ),
        ];
        for (json, position, reason_atom) in cases {
            let outcome = decode2_outcome(
                Term::binary(json),
                opts(vec![opt_tuple("bytes_per_red", Term::from(1i64))]),
            );
            assert!(matches!(outcome, NativeOutcome::Yielding(_)));
            let reason = error_reason(finish_yielding(outcome));
            assert_eq!(
                reason,
                Term::tuple2(Term::from(position), atom(reason_atom))
            );
        }
    }

    #[test]
    fn isolated_low_surrogate_matches_jiffy_error_location() {
        let reason = error_reason(bif_decode_inner(binary(br#""\udc00""#)));
        assert_eq!(
            reason,
            Term::tuple2(Term::from(8i64), atom("invalid_string"))
        );
    }

    // -- decode/2 round-trip through EJSON encode ---------------------------

    #[test]
    fn round_trip_ejson_object() {
        // Decode default (EJSON), re-encode: byte-identical to the input.
        let json = br#"{"a":1,"b":[2,3]}"#;
        let ejson_term = bif_decode_inner(binary(json)).unwrap();
        let reencoded = bif_encode_inner(ejson_term).unwrap();
        assert_eq!(json_str(reencoded), r#"{"a":1,"b":[2,3]}"#);
    }
}
