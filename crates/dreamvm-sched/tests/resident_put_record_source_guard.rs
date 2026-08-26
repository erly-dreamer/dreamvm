//! Source guards for the fresh resident native-record authority.

#[test]
fn fresh_put_record_uses_one_mixed_root_transaction() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let roots = include_str!("../src/root_inventory.rs");
    let term = include_str!("../../dreamvm-term/src/execution_word/region_set/storage.rs");

    assert!(interp.contains("PutRecordMaterializationRequest"));
    assert!(interp.contains("same_dispatch_owner(&request.execution_owner)"));
    assert!(interp.contains("same_activated_generation(request)"));
    assert!(kernel.contains("prepare_same_vm_native_record_term_build"));
    assert!(roots.contains("put_record_input_term_build_root_map"));
    assert!(term.contains("PreparedTermBuildRootBinding::ExistingThenImported"));
    assert!(term.contains("TermBuildNode::NativeRecord"));
}

#[test]
fn fresh_put_record_preserves_otp_error_priority_and_jit_deopt() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let jit = include_str!("../../dreamvm-jit-cranelift/src/shims.rs");

    let unknown = interp
        .find("if let Some((field, _)) = unknown")
        .expect("fresh create checks for badfield");
    let missing = interp
        .find("if let Some(field) = missing")
        .expect("fresh create checks for novalue");
    assert!(unknown < missing, "badfield must override delayed novalue");
    assert!(jit.contains("Fresh creation belongs to the interpreter's atomic resident"));
    assert!(jit.contains("return 1;"));
}

#[test]
fn portable_defaults_do_not_recover_a_legacy_term_bridge() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let create = interp
        .split("pub fn build_created_record")
        .nth(1)
        .and_then(|tail| tail.split("pub fn build_updated_record").next())
        .expect("native-record create helper remains delimited");

    assert!(!create.contains("default.as_term"));
}
