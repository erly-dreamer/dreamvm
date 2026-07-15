#![no_main]

use libfuzzer_sys::fuzz_target;

// Contract (resilience.md): `parse_beam` must return `Err` on any malformed
// input -- never panic. The loader treats user-supplied `.beam` bytes as data,
// not as trusted input that may trigger undefined control flow.
fuzz_target!(|data: &[u8]| {
    let _ = dreamvm_loader::parse_beam(data);
});
