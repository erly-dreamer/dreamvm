//! The JIT compiles a module only up to `JIT_MODULE_INSN_LIMIT` instructions;
//! a larger one, such as `unicode_util`'s generated tables, stays interpreted.

use std::sync::Arc;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_jit::{JIT_MODULE_INSN_LIMIT, JitCompileError, JitEngine, admits};
use dreamvm_core_word::AtomTable;

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures/otp")
        .join(format!("{name}.beam"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn modules_over_the_bound_stay_interpreted() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut code_server = CodeServer::new();
    let mut ids = Vec::new();
    for name in ["binary", "unicode_util"] {
        let module = load_beam_module(&fixture(name), &atoms).expect("fixture loads");
        assert_eq!(
            admits(&module),
            module.insns.len() <= JIT_MODULE_INSN_LIMIT,
            "{name}"
        );
        code_server.register_module(module);
        ids.push(
            code_server
                .active_id_of(atoms.intern(name))
                .expect("registered"),
        );
    }
    let mut jit = JitEngine::new(false).expect("host Cranelift");

    jit.get_or_compile(&code_server, ids[0])
        .expect("binary is under the bound and compiles");
    let unicode_util = code_server.get_by_id(ids[1]).expect("registered");
    assert!(unicode_util.insns.len() > JIT_MODULE_INSN_LIMIT);
    assert!(matches!(
        jit.get_or_compile(&code_server, ids[1]),
        Err(JitCompileError::NotAdmitted { insns }) if insns == unicode_util.insns.len()
    ));
    assert!(jit.compiled_module(ids[1]).is_none());
    assert_eq!(
        unicode_util
            .module_rx_entry_ptr
            .load(std::sync::atomic::Ordering::Acquire),
        0,
        "an unadmitted module publishes no native entry"
    );
}
