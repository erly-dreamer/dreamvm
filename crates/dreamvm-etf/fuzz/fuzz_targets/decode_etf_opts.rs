#![no_main]

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::{DecodeLimits, binary_to_term_with_opts};
use libfuzzer_sys::fuzz_target;

// Contract (resilience.md): the `binary_to_term/2` path -- safe-mode atom
// prescan plus depth/size limit enforcement -- must return `Err` on any
// malformed input, never panic. `decode_etf` covers the /1 path; this target
// covers the raw-byte scanners (`prescan_atoms_safe`, `term_byte_width`,
// `check_depth`) that only the /2 path reaches.
//
// We drive both `safe = true` (exercises the prescan over arbitrary bytes) and
// the default limits, and a tight limit set (exercises the depth/size guards),
// so the fuzzer hits every scanner branch. A panic in any of them is a P1 bug.
fuzz_target!(|data: &[u8]| {
    let table = AtomTable::default();

    // Safe-mode prescan over arbitrary bytes, default limits.
    let _ = binary_to_term_with_opts(data, true, &table, DecodeLimits::default());

    // Non-safe with tight limits to drive the depth/size guards.
    let tight = DecodeLimits {
        max_depth: 4,
        max_size_bytes: 64,
    };
    let _ = binary_to_term_with_opts(data, false, &table, tight);
});
