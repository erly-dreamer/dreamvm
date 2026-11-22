//! Per-function Cranelift JIT admission and compilation for large OTP modules
//! (`lists`, `unicode_util`, etc.) without whole-module size caps.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeServer, JIT_STATE_READY, JIT_WHOLE_MODULE_INSN_LIMIT};
use dreamvm_core_jit::{JIT_UNIT_INSN_LIMIT, JitEngine, admits, admits_function};
use dreamvm_core_word::AtomTable;

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures/otp")
        .join(format!("{name}.beam"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn large_modules_admit_and_compile_per_function() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut code_server = CodeServer::new();
    let mut ids = Vec::new();
    for name in ["lists", "unicode_util"] {
        let module = load_beam_module(&fixture(name), &atoms).expect("fixture loads");
        assert!(
            module.insns.len() > JIT_WHOLE_MODULE_INSN_LIMIT,
            "{name} should exceed whole-module threshold ({})",
            module.insns.len()
        );
        assert!(admits(&module), "{name} must be admitted per function");
        code_server.register_module(module);
        ids.push(
            code_server
                .active_id_of(atoms.intern(name))
                .expect("registered"),
        );
    }

    let mut jit = JitEngine::new(false).expect("host Cranelift");

    // Compile individual functions from `lists` (`> 6,000` insns) and `unicode_util` (`> 21,000` insns).
    for (name, mod_id) in [("lists", ids[0]), ("unicode_util", ids[1])] {
        let module = code_server.get_by_id(mod_id).expect("registered");
        let target_idx = (0..module.functions.len())
            .find(|&fi| admits_function(module, fi))
            .unwrap_or_else(|| panic!("{name} has at least one admitted function"));
        let (s, e) = module.function_pc_range(target_idx).expect("range");
        assert!(e - s <= JIT_UNIT_INSN_LIMIT);

        let compiled = jit
            .get_or_compile_function(&code_server, mod_id, target_idx)
            .unwrap_or_else(|err| panic!("{name}[{target_idx}] should compile: {err}"));
        assert!(compiled.artifact.code_len() > 0);
        let rx = module.func_jit_slots[target_idx]
            .rx_entry_ptr
            .load(Ordering::Acquire);
        assert_ne!(rx, 0, "{name}[{target_idx}] must publish non-zero RX entry");
        assert_eq!(
            module.func_jit_slots[target_idx]
                .state
                .load(Ordering::Acquire),
            JIT_STATE_READY
        );
        assert_eq!(
            module.module_rx_entry_ptr.load(Ordering::Acquire),
            0,
            "{name} compiles per function without whole-module publication"
        );
        assert_eq!(
            module.rx_entry_for_pc(module.functions[target_idx].entry_pc),
            rx
        );
        assert!(
            module
                .jit_keepalive_for_pc(module.functions[target_idx].entry_pc)
                .is_some()
        );
    }
}
