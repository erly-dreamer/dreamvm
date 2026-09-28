//! Real BEAM lowering remains available in the selected interpreter runtime.

#![cfg(feature = "term-heap-kernel-migration")]

use std::sync::Arc;

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_jit_cranelift::JitCompiler;
use dreamvm_loader::parse_beam;

mod support;
use support::{activate, activated_function};

#[test]
fn arith_add_lowers_without_a_generated_execution_entry() {
    let bif_table = Arc::new(BifTable::new());
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("pinned arith BEAM fixture parses");
    let module = activate(lower(&repr, bif_table.as_ref()).expect("arith BEAM fixture lowers"));
    let add = activated_function(&module, "add", 2);

    let mut compiler = JitCompiler::new(bif_table).expect("JIT compiler constructs");
    let compiled = compiler
        .compile_function(&module, add, 2)
        .expect("arith:add/2 lowers under the selected term profile");
    assert_eq!(compiled.arity, 2);
    assert!(!compiled.code_ptr.is_null());
}
