//! Source contracts for the selected Zstd provider boundary.

#![cfg(feature = "term-heap-kernel-migration")]

#[test]
fn all_otp_leaves_use_process_owned_yielding_admission() {
    let source = include_str!("../src/selected.rs");

    assert_eq!(source.matches("#[dreamvm_bif_macro::bif(").count(), 24);
    assert_eq!(
        source
            .matches("NativeOutcome::YieldingBifStart(ZstdSeed::start(")
            .count(),
        24
    );
    for leaf in [
        "init_compress_nif",
        "load_compress_dictionary_nif",
        "ref_compress_dictionary_nif",
        "set_compress_parameter_nif",
        "get_compress_parameter_nif",
        "set_pledged_src_size_nif",
        "compress_stream_nif",
        "compress_reset_nif",
        "compress_close_nif",
        "init_decompress_nif",
        "load_decompress_dictionary_nif",
        "ref_decompress_dictionary_nif",
        "set_decompress_parameter_nif",
        "get_decompress_parameter_nif",
        "decompress_stream_nif",
        "decompress_reset_nif",
        "decompress_close_nif",
        "create_cdict_nif",
        "create_ddict_nif",
        "getDictId_fromCDict_nif",
        "getDictId_fromDDict_nif",
        "getDictId_fromDict_nif",
        "getDictId_fromFrame_nif",
        "get_frame_header_nif",
    ] {
        assert_eq!(
            source.matches(&format!("name = \"{leaf}\"")).count(),
            1,
            "selected provider must register zstd:{leaf} exactly once"
        );
    }
}

#[test]
fn selected_inventory_publishes_exactly_the_otp_leaf_set() {
    assert_eq!(dreamvm_bif_zstd::ZSTD_LEAF_COUNT, 24);
    let mut actual: Vec<_> = inventory::iter::<dreamvm_error::BifDeclaration>()
        .filter(|entry| entry.module == "zstd")
        .map(|entry| (entry.function, entry.arity))
        .collect();
    actual.sort_unstable();

    let mut expected = vec![
        ("init_compress_nif", 0),
        ("load_compress_dictionary_nif", 2),
        ("ref_compress_dictionary_nif", 2),
        ("set_compress_parameter_nif", 3),
        ("get_compress_parameter_nif", 2),
        ("set_pledged_src_size_nif", 2),
        ("compress_stream_nif", 3),
        ("compress_reset_nif", 1),
        ("compress_close_nif", 1),
        ("init_decompress_nif", 0),
        ("load_decompress_dictionary_nif", 2),
        ("ref_decompress_dictionary_nif", 2),
        ("set_decompress_parameter_nif", 3),
        ("get_decompress_parameter_nif", 2),
        ("decompress_stream_nif", 3),
        ("decompress_reset_nif", 1),
        ("decompress_close_nif", 1),
        ("create_cdict_nif", 2),
        ("create_ddict_nif", 1),
        ("getDictId_fromCDict_nif", 1),
        ("getDictId_fromDDict_nif", 1),
        ("getDictId_fromDict_nif", 1),
        ("getDictId_fromFrame_nif", 1),
        ("get_frame_header_nif", 1),
    ];
    expected.sort_unstable();
    assert_eq!(actual, expected);
}

#[test]
fn dirty_workers_receive_only_host_owned_sources_and_semantic_results() {
    let source = include_str!("../src/selected.rs");
    let worker = source
        .split_once("fn dirty_trap<OP>")
        .expect("dirty admission helper")
        .1
        .split_once("impl YieldingBifContinuation for ZstdContinuation")
        .expect("selected continuation follows dirty leaves")
        .0;

    assert_eq!(worker.matches("dirty_trap(context").count(), 4);
    assert!(worker.contains("Resource<CompressCtx>"));
    assert!(worker.contains("Resource<DecompressCtx>"));
    assert!(source.contains("bytes: Option<Vec<u8>>"));
    assert!(worker.contains("DetachedTerminal"));
    for forbidden in ["OffHeapTerm", "PreparedTermBuildPlan", "ExecutionWord"] {
        assert!(
            !worker.contains(forbidden),
            "dirty worker leaked {forbidden}"
        );
    }
}

#[test]
fn lexical_collection_and_trap_transition_conserve_authority() {
    let source = include_str!("../src/selected.rs");
    let error = include_str!("../../dreamvm-error/src/lib.rs");
    let resources = include_str!("../../dreamvm-resources/src/native_trap.rs");
    let kernel = include_str!("../../dreamvm-sched/src/process_kernel.rs");

    assert!(source.contains("context.resource_ref(root)?"));
    assert!(source.contains("context.copy_binary_window("));
    assert!(source.contains("trap_blocking_resume_future_with("));
    assert!(error.contains("Trap { future: TrapFuture, reductions: u32 }"));
    assert!(resources.contains("CancelOnDrop::new(cancel.clone())"));
    assert!(kernel.contains("resident_yielding_trap_is_unguarded"));
    assert!(kernel.contains("ResidentOwner::install_pending_trap"));
    assert!(kernel.contains("RunningYieldingSlice::TrapInstalled"));
}
