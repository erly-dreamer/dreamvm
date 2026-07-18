//! Stock-BEAM oracle for the ported NIF example.

use rustler::{Atom, Binary};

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
