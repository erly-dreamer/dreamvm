#![no_main]

use libfuzzer_sys::fuzz_target;

// Contract (resilience.md): `binary_to_term` must return `Err` on any
// malformed input -- never panic. A panic here is a P1 bug per the resilience
// guarantee that format-boundary crates treat user-supplied bytes as data,
// not as trusted input that may trigger undefined control flow.
fuzz_target!(|data: &[u8]| {
    let _ = dreamvm_etf::binary_to_term(data);
});
