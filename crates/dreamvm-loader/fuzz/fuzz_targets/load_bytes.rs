#![no_main]

use libfuzzer_sys::fuzz_target;

// Contract (resilience.md): `parse_beam` must return `Err` on any malformed
// input -- never panic. A panic here is a P1 bug per the resilience guarantee
// that the loader treats user-supplied `.beam` bytes as data, not as trusted
// input that may trigger undefined control flow.
fuzz_target!(|data: &[u8]| {
    let _ = dreamvm_loader::parse_beam(data);
});
