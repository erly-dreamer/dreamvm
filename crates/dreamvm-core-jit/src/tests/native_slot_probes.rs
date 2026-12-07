//! Generated code reads the code server's function-slot publications with acquire loads.

#![forbid(unsafe_code)]

use dreamvm_core_code::beam_loader::load_beam_module;

use super::*;
use crate::module_admission::fixture;

/// A native call into a separately compiled function of a large module probes the callee's
/// slot, which the code server fills with a release store after the callee's code exists.
/// AArch64 orders those loads only when they are `LDAR`s.
#[test]
fn aarch64_function_slot_probes_are_acquire_loads() {
    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(&fixture("unicode_util"), &atoms).expect("load");
    let triple = "aarch64-unknown-linux-gnu"
        .parse::<Triple>()
        .expect("triple");
    let jit = JitCompiler::new_for_triple(triple, true, true).expect("aarch64 compiler");
    let probing = (0..module.functions.len())
        .filter(|&fi| {
            jit.compile_function_with_context(&module, fi, Some(&atoms), None)
                .is_ok_and(|code| code.disasm.to_ascii_lowercase().contains("ldar"))
        })
        .count();
    assert!(probing > 0, "no function compiled a slot probe");
}
