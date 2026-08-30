//! Source guards for resident native-record construction and updates.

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
    assert!(create.contains("default_record_field_value(activation, default)"));
    assert!(create.contains("RecordBuild::ResidentDefault"));

    let default_value = rust_item(interp, "fn default_record_field_value(");
    assert!(default_value.contains("activation.with_default_operand(value, Clone::clone)"));
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_update_reads_once_after_source_free_capacity_admission() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let update = rust_item(interp, "fn put_record_update_resident(");

    let first_capacity = update
        .find("fields\n            .try_reserve_exact")
        .expect("field identity capacity is admitted");
    let final_capacity = update
        .rfind(".try_reserve_exact")
        .expect("record update recipe capacity is admitted");
    let read = update
        .find("with_lexical_operand(")
        .expect("record metadata uses one lexical read");
    assert!(first_capacity < final_capacity);
    assert!(final_capacity < read);
    assert_eq!(update.matches("with_lexical_operand(").count(), 1);

    let visitor = &update[read..update
        .find("match observation")
        .expect("lexical observation is settled after the read")];
    assert!(visitor.contains("with_native_record"));
    assert!(!visitor.contains("try_reserve"));
    assert!(!visitor.contains("Vec::"));
    assert!(!visitor.contains("collect::<"));
    assert!(!visitor.contains("eval_operand"));
}

#[test]
fn selected_update_is_one_prearmed_shallow_build_transaction() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let term = include_str!("../../dreamvm-term/src/execution_word/region_set/storage.rs");

    let update = rust_item(interp, "fn put_record_update_resident(");
    assert!(update.contains("PutRecordBuildRecipe::RecordUpdate"));
    assert!(update.contains("ResidentRecordFieldSource::Existing"));
    assert!(update.contains("ResidentActivatedOperandCoordinate"));
    assert!(!update.contains("TermBuilder"));
    assert!(!update.contains("OffHeapTerm"));

    let validate = rust_item(interp, "fn validate_put_record_request(");
    assert!(validate.contains("prepared_operand_destination_matches"));
    let finish = rust_item(interp, "fn finish_ready_put_record(");
    assert!(finish.contains("prepared_operand_destination_slot"));
    assert!(finish.contains("holder.continuation_ip"));
    assert!(!finish.contains("store_register"));
    assert!(!finish.contains("self.ip +="));

    let initialize = rust_item(term, "fn initialize_term_build_native_record_update(");
    assert!(term.contains("TermBuildNode::NativeRecordUpdate"));
    assert!(initialize.contains("initialized_draft_native_record"));
    assert!(initialize.contains("field_names.extend(source_record.field_names.iter().cloned())"));
    assert!(initialize.contains("children.extend(source_record.children.slots.iter().copied())"));
    assert!(initialize.contains("for (field, value) in updates.iter().copied()"));
}

#[test]
fn legacy_native_record_update_remains_default_only() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let opcode = rust_item(interp, "fn op_put_record(");
    let selected = opcode
        .find("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected put_record branch exists");
    let legacy = opcode
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy put_record body is default-only");
    assert!(selected < legacy);

    let legacy_update = interp
        .find("fn put_record_update(")
        .expect("default native-record update helper remains");
    let cfg = interp[..legacy_update]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy update helper is cfg-default");
    assert!(legacy_update - cfg < 256);
}
