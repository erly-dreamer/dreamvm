//! DREAM-native implementation of the ported NIF example.

use dreamvm_native::bif::bif;
use dreamvm_native::bif::register_nif_interception;

register_nif_interception! {
    package: "ported_nif",
    modules: ["Elixir.PortedNif.Native"],
    library: "libported_nif",
    functions: [CHECKSUM_BIF, NOOP_BIF, SCALE_BIF, TAG_BIF],
    load: already_loaded,
    verified: {
        min: "0.1.0",
        max: "0.1.0",
        provenance: "ported-nif example 0.1.0",
    },
}

// `name` and `arity` are derived (the fn ident and signature carry them), so a
// terse `#[bif]` reads like a Rustler `#[nif]`. `module` is named per fn here;
// a `bif_module!` block hoists even that. `cost` is written only where it is
// size-proportional (checksum/scale); a defaulted cost stands in for the flat
// guesses (noop/tag).

#[bif(module = "Elixir.PortedNif.Native")]
fn noop() {}

#[bif(module = "Elixir.PortedNif.Native", cost = "len(arg1) / 16 + 1")]
fn checksum(binary: &[u8]) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

#[bif(module = "Elixir.PortedNif.Native", cost = "len(arg1) / 16 + 1")]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|value| value.saturating_mul(factor))
        .collect()
}

#[bif(module = "Elixir.PortedNif.Native")]
fn tag(label: String, number: i64) -> (String, i64) {
    let characters = label.chars().count() as i64;
    (format!("{label}:{number}"), characters)
}
