//! DREAM-native implementation of the ported NIF example.

use dreamvm_native::bif::register_nif_interception;
use dreamvm_native::bif::{CancelToken, Exception, Term, bif, bif_module};
use dreamvm_native::codec::{BigInt, Bytes};
use dreamvm_native::env::EnvOps;
use dreamvm_native::process::{Atom, Pid, Ref, atom};

register_nif_interception! {
    package: "ported_nif",
    modules: ["Elixir.PortedNif.Native"],
    library: "libported_nif",
    functions: [
        CHECKSUM_BIF,
        NOOP_BIF,
        SCALE_BIF,
        TAG_BIF,
        STATUS_BIF,
        ECHO_ATOM_BIF,
        CLASSIFY_BIF,
        HEAVY_SUM_BIF,
        DIRTY_FALLIBLE_BIF,
        CONSUME_FULL_TIMESLICE_BIF,
        DIRTY_CONSUME_FULL_TIMESLICE_BIF,
        BIG_DOUBLE_BIF,
        SUBRANGE_SUM_BIF,
        BUILD_BYTES_BIF,
        ECHO_PID_BIF,
        ECHO_REF_BIF,
        ECHO_TERM_BIF,
        CUSTOM_CODEC_BIF,
        ALIAS_TERM_BIF,
        ERROR_BADARG_BIF,
        ERROR_ATOM_BIF,
        ERROR_RAISE_ATOM_BIF,
        ERROR_RAISE_TERM_BIF,
        ERROR_TERM_BIF,
        SELECTED_RETURN_BIF,
        PANIC_DECODE_BIF,
        PANIC_ENCODE_BIF,
        PANIC_WITH_TERM_BIF,
    ],
    load: already_loaded,
    verified: {
        min: "0.1.0",
        max: "0.1.0",
        provenance: "ported-nif example 0.1.0",
    },
}

// `bif_module!` names the BEAM module once (statement form), `name` and `arity`
// derive from the fn ident and signature, and `cost` defaults where it is not
// size-proportional -- so each function is a flat, top-level bare `#[bif]` with
// an identical body to its Rustler `#[nif]` counterpart in
// `../rustler/src/lib.rs`. This DREAM-native module reads character-for-
// character like its Rustler twin: one module line, then the functions.
bif_module!("Elixir.PortedNif.Native");

#[bif]
fn noop() {}

#[bif(cost = "len(arg1) / 16 + 1")]
fn checksum(binary: &[u8]) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

#[bif(cost = "len(arg1) / 16 + 1")]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|value| value.saturating_mul(factor))
        .collect()
}

#[bif]
fn tag(label: String, number: i64) -> (String, i64) {
    let characters = label.chars().count() as i64;
    (format!("{label}:{number}"), characters)
}

#[bif]
fn status(which: i64) -> Atom {
    if which == 0 {
        atom("ready")
    } else {
        atom("custom.status")
    }
}

#[bif]
fn echo_atom(a: Atom) -> Atom {
    a
}

// The DREAM-native twin of the fallible Rustler `classify`: same observable
// values (a bare atom on the negative path, the doubled integer otherwise),
// produced through a raw `Term` since the two arms differ in type.
#[bif]
fn classify(n: i64) -> Term {
    if n < 0 {
        Term::atom(atom("negative"))
    } else {
        Term::int(n * 2)
    }
}

// The DREAM-native twin of the dirty Rustler `heavy_sum`. Native `#[bif]`s
// spell out the dirty body contract's trailing `CancelToken`; the same body
// runs to completion. Same observable result as the Rustler twin.
#[bif(schedule = "dirty_cpu")]
fn heavy_sum(values: Vec<i64>, _token: CancelToken) -> i64 {
    values.iter().sum()
}

// Hand-written twin of the Rustler fallible dirty-IO NIF. The native surface
// keeps DREAM's explicit token contract, while producing the same success,
// returned-atom, and raised-atom observations.
#[bif(schedule = "dirty_io")]
fn dirty_fallible(n: i64, _token: CancelToken) -> Result<Term, Exception> {
    match n.cmp(&0) {
        std::cmp::Ordering::Less => Err(Exception::error(Term::atom(atom("dirty_negative")))),
        std::cmp::Ordering::Equal => Ok(Term::atom(atom("dirty_zero"))),
        std::cmp::Ordering::Greater => Ok(Term::int(n * 3)),
    }
}

// DREAM-native twins of Rustler consume_timeslice's normal and dirty
// observations. The shim path above exercises the unchanged Rustler source;
// these spell the native contract directly for the comparison path.
#[bif(wants_env = true, charge_owner = "body")]
fn consume_full_timeslice(env: &mut dyn EnvOps) -> bool {
    env.charge(4000);
    env.should_yield()
}

#[bif(schedule = "dirty_cpu")]
fn dirty_consume_full_timeslice(_token: CancelToken) -> bool {
    false
}

// DREAM-native twins of the leaf-type NIFs (roadmap 4). Same observable values
// as their Rustler counterparts, built on DREAM's own codec types.
#[bif]
fn big_double(n: BigInt) -> BigInt {
    &n + &n
}

#[bif]
fn subrange_sum(binary: &[u8], offset: usize, length: usize) -> u64 {
    binary[offset..offset + length]
        .iter()
        .map(|&b| u64::from(b))
        .sum()
}

#[bif]
fn build_bytes(n: i64) -> Bytes {
    Bytes::from((0..n).map(|i| i as u8).collect::<Vec<u8>>())
}

#[bif]
fn echo_pid(p: Pid) -> Pid {
    p
}

#[bif]
fn echo_ref(r: Ref) -> Ref {
    r
}

#[bif]
fn echo_term(term: Term) -> Term {
    term
}

#[bif]
fn custom_codec(value: i64) -> i64 {
    value + 1
}

#[bif]
fn alias_term(term: Term) -> Term {
    term
}

#[bif]
fn error_badarg() -> Result<Term, Exception> {
    Err(Exception::badarg())
}

#[bif]
fn error_atom() -> Term {
    Term::atom(atom("semantic_atom"))
}

#[bif]
fn error_raise_atom() -> Result<Term, Exception> {
    Err(Exception::error(Term::atom(atom("semantic_raise"))))
}

#[bif]
fn error_raise_term() -> Result<Term, Exception> {
    Err(Exception::error(Term::int(77)))
}

#[bif]
fn error_term() -> (Atom, i64) {
    (atom("error"), 88)
}

#[bif]
fn selected_return(term: Term, fail: bool) -> Term {
    if fail {
        Term::atom(atom("selected_error"))
    } else {
        term
    }
}

#[bif]
fn panic_decode(_term: Term) -> Result<i64, Exception> {
    Err(Exception::error(Term::atom(atom("nif_panicked"))))
}

#[bif]
fn panic_encode() -> Result<i64, Exception> {
    Err(Exception::error(Term::atom(atom("nif_panicked"))))
}

#[bif]
fn panic_with_term(_term: Term) -> Result<Term, Exception> {
    Err(Exception::error(Term::atom(atom("nif_panicked"))))
}
