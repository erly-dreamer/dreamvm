//! Source laws for the selected process-dictionary transaction.

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
}

#[test]
fn selected_pdict_request_reserves_before_any_dictionary_effect() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let request = declaration_body(interp, "fn request_process_dictionary_settlement(");
    let destination_at = request
        .find("reserve_operand_destination(Register::X(0))")
        .expect("pdict request reserves X0");
    let capacity_at = request
        .find("self.pdict.try_reserve(1)")
        .expect("put reserves dictionary capacity");
    let request_at = request
        .find("ProcessDictionarySettlementRequested")
        .expect("pdict request publishes one rootless effect");
    assert!(destination_at < capacity_at && capacity_at < request_at);
    assert!(!request.contains("self.pdict.push"));
    assert!(!request.contains("self.pdict.remove"));
    assert!(!request.contains("self.pdict.clear"));
}

#[test]
fn selected_pdict_semantics_use_exact_resident_roots_and_exact_equality() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let prepare = declaration_body(interp, "pub fn prepare_process_dictionary_settlement(");
    assert!(prepare.contains("process_dictionary_exact_equal"));
    assert!(prepare.contains("ProcessDictionaryBuildRoot::Key"));
    assert!(prepare.contains("ProcessDictionaryBuildRoot::Value"));
    assert!(prepare.contains("shape.prepare_plan(roots.len())"));
    assert!(!prepare.contains("Term::"));
    assert!(!prepare.contains("OffHeapTerm"));

    let equality = declaration_body(interp, "fn process_dictionary_exact_equal(");
    assert!(equality.contains("with_term_ref_pair"));
    assert!(equality.contains("left.exact_equal(&right)"));
    assert!(!equality.contains("equivalent_equal"));
    assert!(!equality.contains("cmp_equiv_eq"));
}

#[test]
fn selected_pdict_build_uses_one_complete_running_inventory_before_commit() {
    let inventory = include_str!("../src/root_inventory.rs");
    let map = declaration_body(
        inventory,
        "pub(crate) fn process_dictionary_term_build_root_map(",
    );
    assert!(map.contains("RootCategory::ProcessDictionaryKey"));
    assert!(map.contains("RootCategory::ProcessDictionaryValue"));
    assert!(map.contains("TermBuildRootMap::from_complete_inventory_ordinals"));

    let kernel = include_str!("../src/process_kernel.rs");
    let install = declaration_body(
        kernel,
        "pub(crate) fn install_running_process_dictionary_settlement(",
    );
    let plan_at = install
        .find("prepare_process_dictionary_settlement")
        .expect("semantic request prepares first");
    let inventory_at = install
        .find("with_running_root_inventory")
        .expect("one complete running inventory is admitted");
    let build_at = install
        .find("prepare_term_build")
        .expect("result is built under that inventory");
    let commit_at = install
        .find("finish_process_dictionary_settlement")
        .expect("dictionary mutation and X0 publication are terminal");
    assert!(plan_at < inventory_at && inventory_at < build_at && build_at < commit_at);
}

#[test]
fn selected_pdict_commit_is_allocation_free_and_replays_the_call_once() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let finish = declaration_body(interp, "pub fn finish_process_dictionary_settlement(");
    let mutate_at = finish
        .find("match target.operation")
        .expect("commit selects its exact mutation");
    let publish_at = finish
        .find("prepared_operand_destination_slot")
        .expect("commit publishes X0");
    let ready_at = finish
        .find("resident_process_dictionary_ready = Some")
        .expect("commit arms one same-IP completion");
    assert!(mutate_at < publish_at && publish_at < ready_at);
    assert!(!finish.contains("reserve"));
    assert!(!finish.contains("PreparedTermBuildPlan"));

    let dispatch = declaration_body(interp, "fn dispatch_selected_pdict_intercept(");
    let ready_at = dispatch
        .find("consume_process_dictionary_ready")
        .expect("replay first consumes the ready terminal");
    let advance_at = dispatch
        .find("advance_after_intercept")
        .expect("ready replay advances or returns exactly once");
    let request_at = dispatch
        .find("request_process_dictionary_settlement")
        .expect("an unready call requests scheduler settlement");
    assert!(ready_at < advance_at && advance_at < request_at);
}

#[test]
fn legacy_raw_term_dictionary_authority_is_default_only() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    for declaration in [
        "pub fn pdict_get(",
        "pub fn pdict_put(",
        "pub fn pdict_erase(",
        "pub fn pdict_to_list(",
        "pub fn pdict_erase_all(",
        "pub fn pdict_keys(",
        "pub fn pdict_keys_for_value(",
        "fn drain_pending_pdict_writes<",
        "fn dispatch_pdict_intercept(",
        "fn try_pdict_bif_0(",
        "fn try_pdict_bif_1(",
        "fn try_pdict_bif_2(",
    ] {
        let declaration_at = interp
            .find(declaration)
            .unwrap_or_else(|| panic!("missing legacy declaration: {declaration}"));
        let prefix = &interp[declaration_at.saturating_sub(160)..declaration_at];
        assert!(
            prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "legacy declaration must be default-only: {declaration}",
        );
    }
}

#[test]
fn real_pdict_fixture_remains_registered_with_pinned_otp_differential() {
    let fixtures = include_str!("../../dreamvm-test-fixtures/src/lib.rs");
    assert!(fixtures.contains("convergence_apply_pdict.beam"));
    assert!(fixtures.contains("\"convergence_apply_pdict\""));
    assert!(fixtures.contains("selected_process_dictionary.beam"));
    assert!(fixtures.contains("\"selected_process_dictionary\""));

    let source =
        include_str!("../../dreamvm-test-fixtures/sources/selected_process_dictionary.erl");
    assert!(source.contains("FloatKeyMiss = apply(M, get, [1.0])"));
    assert!(source.contains("FloatValueKeys = apply(M, get_keys, [1.0])"));
    assert!(source.contains("undefined = FloatKeyMiss"));
    assert!(source.contains("[] = FloatValueKeys"));

    let differential = include_str!("../../dreamvm/tests/convergence_semantics_diff.rs");
    let oracle = declaration_body(
        differential,
        "fn apply_process_local_state_matches_pinned_otp(",
    );
    assert!(oracle.contains("assert_matches_otp"));
    assert!(oracle.contains("convergence_apply_pdict"));

    let selected = include_str!("selected_process_dictionary_oracle.rs");
    assert!(selected.contains("selected_process_dictionary_matches_exact_otp_semantics"));
    assert!(selected.contains("run_pinned_otp"));
}
