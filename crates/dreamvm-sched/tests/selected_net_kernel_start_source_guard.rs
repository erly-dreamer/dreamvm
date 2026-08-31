//! Source law for the selected `net_kernel:start/1,2` and `stop/0` transaction.

#[test]
fn selected_net_kernel_start_is_lexical_bounded_and_destination_owned() {
    let term_store = include_str!("../../dreamvm-term/src/execution_word/persistent_map_store.rs");
    let term_storage = include_str!("../../dreamvm-term/src/execution_word/region_set/storage.rs");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");

    let projection_start = term_store
        .find("pub(super) fn lexical_atom_map_scalar")
        .expect("bounded atom-map projection");
    let projection_end = term_store[projection_start..]
        .find("\npub(super) fn lexical_is_tagged_tuple")
        .map(|offset| projection_start + offset)
        .expect("end of bounded atom-map projection");
    let projection = &term_store[projection_start..projection_end];
    assert!(projection.contains("if pair_count > pair_limit"));
    assert!(projection.contains("for index in 0..pair_count"));
    assert!(projection.contains("pair_count + index"));
    assert!(term_storage.contains("pub fn atom_map_scalar("));
    assert!(term_storage.contains("lexical_atom_map_scalar(&source, key.as_str(), pair_limit)"));

    assert!(interp.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn parse_net_kernel_start_list"
    ));
    assert!(interp.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn parse_net_kernel_start_map"
    ));
    let selected_parser_start = interp
        .find("fn parse_selected_net_kernel_start_list(")
        .expect("selected list decoder");
    let selected_parser_end = interp[selected_parser_start..]
        .find("\n/// OTP layouts each library")
        .map(|offset| selected_parser_start + offset)
        .expect("end of selected net-kernel decoders");
    let selected_parsers = &interp[selected_parser_start..selected_parser_end];
    assert!(selected_parsers.contains(".visit_list(4"));
    assert!(selected_parsers.contains("let LexicalTermClass::Map { pairs }"));
    assert!(selected_parsers.contains("if pairs > 5"));
    assert!(selected_parsers.contains("map.atom_map_scalar(&key, 5)"));
    assert!(selected_parsers.contains("if recognized != pairs"));
    assert!(!selected_parsers.contains("ReprView"));
    assert!(!selected_parsers.contains("&Term"));

    assert!(interp.contains("NetKernelStartStopResult"));
    assert!(interp.contains("enum NetKernelResultAnswer"));
    assert!(interp.contains("selected_net_kernel_result_replay_ready"));
    assert!(interp.contains("prepare_selected_net_kernel_result"));
    assert!(interp.contains("replay_selected_net_kernel_result"));
    assert!(interp.contains("TrapCompletion::Resume(dreamvm_error::resume::return_build"));
    assert!(kernel.contains("dreamvm_interp::ResidentBifTarget::NetKernelStartStopResult"));
}

#[test]
fn selected_net_kernel_evidence_remains_real_and_pinned() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_net_kernel_start_diff.rs");
    assert!(oracle.contains("erlang/29.0.5"));
    assert!(oracle.contains("net_kernel:start([otpref,shortnames])"));
    assert!(oracle.contains("net_kernel:start(tickmap"));
    assert!(oracle.contains("net_kernel:stop()"));
    assert!(oracle.contains("UNKNOWN_KEY"));
    assert!(oracle.contains("LIST_IMPROPER"));
}
