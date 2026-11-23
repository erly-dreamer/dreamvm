//! Compile-fail: `#[bif(typed, schedule = "dirty_cpu")]` rejects borrowed `&str` / `&[u8]`.

use dreamvm_bif_macro::bif;

#[bif(module = "demo", typed, schedule = "dirty_cpu")]
fn hash_slice(input: &[u8]) -> u64 {
    input.len() as u64
}

fn main() {}
