#![cfg(feature = "beam")]

//! Verify that the committed append fixture retains its real call_ext opcode.

#[test]
fn committed_append_fixture_retains_real_call_ext() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("call_ext_append_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned append fixture");
    let module = dreamvm_ir::lower(&repr, &dreamvm_bif_erlang::BifTable::new())
        .expect("lower pinned append fixture");
    let append_calls = module
        .instructions
        .iter()
        .filter(|instruction| {
            let dreamvm_ir::Instruction::CallExt { arity, dest } = instruction else {
                return false;
            };
            *arity == 2
                && dest.arity == 2
                && module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "++")
        })
        .count();
    assert_eq!(append_calls, 1, "append/2 must retain one real call_ext");

    let named_append_calls = module
        .instructions
        .iter()
        .filter(|instruction| {
            let dreamvm_ir::Instruction::CallExt { arity, dest } = instruction else {
                return false;
            };
            *arity == 2
                && dest.arity == 2
                && module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "append")
        })
        .count();
    assert_eq!(
        named_append_calls, 1,
        "named_append/2 must retain the named BIF call_ext"
    );

    let tail_append_calls = module
        .instructions
        .iter()
        .filter(|instruction| {
            let dreamvm_ir::Instruction::CallExtOnly { arity, dest } = instruction else {
                return false;
            };
            *arity == 2
                && dest.arity == 2
                && module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "++")
        })
        .count();
    assert_eq!(
        tail_append_calls, 1,
        "append_tail/2 must retain one real call_ext_only"
    );
}
