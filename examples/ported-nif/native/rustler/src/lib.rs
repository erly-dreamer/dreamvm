//! Stock-BEAM oracle for the ported NIF example.

use rustler::{Atom, BigInt, Binary, LocalPid, OwnedBinary, Reference};

rustler::atoms! { ready, custom_status = "custom.status" }

#[rustler::nif]
fn checksum(binary: Binary<'_>) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

#[rustler::nif]
fn status(which: i64) -> Atom {
    if which == 0 { ready() } else { custom_status() }
}

#[rustler::nif]
fn echo_atom(a: Atom) -> Atom {
    a
}

// Fallible: `Ok` returns the doubled value; `Err(Error::Atom(_))` returns the
// bare atom (Rustler's return semantics -- NOT `{:error, atom}`).
#[rustler::nif]
fn classify(n: i64) -> rustler::NifResult<i64> {
    if n < 0 {
        Err(rustler::Error::Atom("negative"))
    } else {
        Ok(n * 2)
    }
}

// A dirty NIF: an ordinary Rustler body with a schedule flag and NO token
// parameter (Rustler dirty NIFs are not cancellable). Unchanged, it runs on
// both runtimes.
#[rustler::nif(schedule = "DirtyCpu")]
fn heavy_sum(values: Vec<i64>) -> i64 {
    values.iter().sum()
}

// A fallible dirty-IO NIF exercises all three return paths through the same
// source on stock BEAM and DREAM: success, a returned bare atom, and a raised
// atom. Repeated options prove Rustler's last-value-wins behavior too.
#[rustler::nif(
    name = "discarded_dirty_fallible",
    schedule = "Normal",
    schedule = "DirtyCpu",
    name = "dirty_fallible",
    schedule = "DirtyIo"
)]
fn dirty_fallible_impl(n: i64) -> rustler::NifResult<i64> {
    match n.cmp(&0) {
        std::cmp::Ordering::Less => Err(rustler::Error::RaiseAtom("dirty_negative")),
        std::cmp::Ordering::Equal => Err(rustler::Error::Atom("dirty_zero")),
        std::cmp::Ordering::Greater => Ok(n * 3),
    }
}

// The first supported call-scoped Env verb. A full normal timeslice reports
// exhaustion; OTP and DREAM both make the same request a no-op on dirty work.
#[rustler::nif]
fn consume_full_timeslice(env: rustler::Env<'_>) -> bool {
    rustler::schedule::consume_timeslice(env, 100)
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_consume_full_timeslice(env: rustler::Env<'_>) -> bool {
    rustler::schedule::consume_timeslice(env, 100)
}

// An arbitrary-precision integer (past the i64/u64 range). Doubling via
// addition is portable across `num_bigint` versions.
#[rustler::nif]
fn big_double(n: BigInt) -> BigInt {
    &n + &n
}

// Uses `Binary::make_subbinary` on a decoded binary and returns a scalar.
#[rustler::nif]
fn subrange_sum(binary: Binary<'_>, offset: usize, length: usize) -> rustler::NifResult<u64> {
    let sub = binary.make_subbinary(offset, length)?;
    Ok(sub.iter().map(|&b| u64::from(b)).sum())
}

// Allocates a mutable owned binary, writes into it, returns it.
#[rustler::nif]
fn build_bytes(n: i64) -> OwnedBinary {
    let mut bin = OwnedBinary::new(n as usize).expect("allocation");
    for (i, byte) in bin.as_mut_slice().iter_mut().enumerate() {
        *byte = i as u8;
    }
    bin
}

#[rustler::nif]
fn echo_pid(p: LocalPid) -> LocalPid {
    p
}

#[rustler::nif]
fn echo_ref(r: Reference) -> Reference {
    r
}

// The same copyable call-scoped Term source runs against stock Rustler and
// DREAM's safe arena-backed handle. The assertion proves that the argument and
// explicit Env belong to one call; `in_env` exercises the same-call fast path.
#[rustler::nif]
fn echo_term(term: rustler::Term<'_>) -> rustler::Term<'_> {
    let env = term.get_env();
    let copied = term;
    copied.in_env(env)
}

// Both runtimes must turn a body panic into `error:nif_panicked`, rather than
// exposing DREAM's generic BIF panic label.
#[rustler::nif]
fn panic_with_term(_term: rustler::Term<'_>) -> rustler::Term<'_> {
    panic!("ported NIF term panic")
}

#[rustler::nif]
fn noop() {}

#[rustler::nif]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|value| value.saturating_mul(factor))
        .collect()
}

#[rustler::nif]
fn tag(label: String, number: i64) -> (String, i64) {
    let characters = label.chars().count() as i64;
    (format!("{label}:{number}"), characters)
}

rustler::init!("Elixir.PortedNif.Native");
