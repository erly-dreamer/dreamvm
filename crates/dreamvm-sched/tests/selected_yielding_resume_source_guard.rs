//! Source guards for selected yielding-BIF destination resume.

fn section<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    source
        .split(start)
        .nth(1)
        .and_then(|tail| tail.split(end).next())
        .expect("the guarded production section remains present")
}

#[test]
fn production_constructs_one_destination_scoped_resume_context() {
    let kernel = include_str!("../src/process_kernel.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let resume = section(
        kernel,
        "pub(crate) fn resume_running_yielding_bif",
        "pub(crate) fn identity_domain",
    );

    assert!(kernel.contains("impl dreamvm_error::YieldingResumeDestination for"));
    assert_eq!(resume.matches("YieldingResumeContext::new").count(), 1);
    assert_eq!(resume.matches("continuation.resume(").count(), 1);
    assert_eq!(
        resume
            .matches("charge_resident_yielding_reductions")
            .count(),
        3,
        "yield, completion, and trap transfer each charge their returned slice"
    );
    assert!(resume.contains("restore_resident_yielding_continuation"));
    assert!(resume.contains("retire_resident_yielding_bif"));
    assert!(resume.contains("resident_yielding_trap_is_unguarded"));
    assert!(resume.contains("ResidentOwner::install_pending_trap"));
    assert!(resume.contains("RunningYieldingSlice::TrapInstalled"));
    assert!(run_loop.contains("has_resident_yielding_bif"));
    assert!(run_loop.contains("resume_running_yielding_bif"));
    assert!(run_loop.contains("RunningYieldingSlice::TrapInstalled"));
}

#[test]
fn selected_scheduler_is_the_only_yielding_resume_authority() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let run_slot = section(
        interp,
        "fn run_slot<const JIT: bool>",
        "// A resolved static native external fun selected by a higher-order BIF",
    );
    let inline_apply = section(
        interp,
        "fn apply_fun_inner(",
        "fn resolve_export_call_cached(",
    );

    assert!(run_slot.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if let Some(mut continuation) = self.process.yielding_bif.take()"
    ));
    assert!(inline_apply.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n                    NativeOutcome::Yielding(_) => Err(inline_apply_suspended_exception("
    ));
    assert_eq!(
        kernel.matches("continuation.resume(&mut context)").count(),
        1,
        "selected continuation work has one scheduler-owned resume terminal"
    );
}

#[test]
fn selected_bif_opcodes_never_reach_the_legacy_yielding_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected = section(
        interp,
        "fn dispatch_resident_stateless_opcode(",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    #[allow(clippy::too_many_arguments)]\n    fn op_gc_bif2(",
    );

    assert!(selected.contains("prepare_resident_stateless_bif_operands("));
    assert!(selected.contains("finish_resident_stateless_bif_replay()"));
    assert!(!selected.contains("bif_opcode_yielding_step"));
    assert!(interp.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn bif_opcode_yielding_step("
    ));
    assert_eq!(
        interp.matches("self.bif_opcode_yielding_step(").count(),
        6,
        "every legacy caller remains in one of the default-only BIF opcode bodies"
    );
}

#[test]
fn scoped_binary_bridge_reaches_the_installed_resident_root() {
    let error = include_str!("../../dreamvm-error/src/lib.rs");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");

    assert!(error.contains("pub trait YieldingBinaryWindowVisitor"));
    let bridge = section(
        error,
        "pub fn with_binary_window<R>",
        "pub fn small_integer",
    );
    assert!(bridge.contains("impl for<'bytes> FnOnce(&'bytes [u8]) -> R"));
    assert!(bridge.contains("YieldingResumeFailure::BackendInvariant"));

    let projection = section(
        interp,
        "pub fn visit_resident_yielding_binary_window",
        "pub fn resident_yielding_small_integer",
    );
    assert!(projection.contains("with_term_ref"));
    assert!(projection.contains("with_binary_window(start, len"));
    assert!(!projection.contains("Vec<u8>"));
    assert!(!projection.contains("copy_binary_window"));

    let pair_bridge = section(
        error,
        "pub fn with_binary_window_pair<R>",
        "pub fn small_integer",
    );
    assert!(pair_bridge.contains("impl for<'bytes> FnOnce(&'bytes [u8], &'bytes [u8]) -> R"));
    assert!(pair_bridge.contains("YieldingResumeFailure::BackendInvariant"));

    let pair_projection = section(
        interp,
        "pub fn visit_resident_yielding_binary_window_pair",
        "pub fn resident_yielding_small_integer",
    );
    assert!(pair_projection.contains("with_term_ref_pair"));
    assert_eq!(pair_projection.matches(".with_binary_window(").count(), 2);
    assert!(!pair_projection.contains("Vec<u8>"));
}

#[test]
fn yielding_builds_join_the_complete_category_major_inventory() {
    let kernel = include_str!("../src/process_kernel.rs");
    let roots = include_str!("../src/root_inventory.rs");
    let destination = section(
        kernel,
        "impl dreamvm_error::YieldingResumeDestination for",
        "struct PreparedBeamTerminal",
    );

    assert!(roots.contains("yielding_bif_term_build_root_map"));
    assert!(roots.contains("yielding_bif_complete_ordinal"));
    assert!(destination.contains("with_running_root_inventory"));
    assert!(destination.contains("resident_yielding_map_snapshot_result_partition"));
    assert!(destination.contains("resident_yielding_build_result_partition"));
    assert!(destination.contains("publish_resident_yielding_guard_failure"));
}

#[test]
fn selected_map_snapshots_retain_source_free_progress_across_collection() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let inventory = include_str!("../src/root_inventory.rs");
    let gc = include_str!("../../dreamvm-gc/src/heap.rs");
    let maps = include_str!("../../dreamvm-bif-maps/src/snapshot.rs");
    let install = section(
        kernel,
        "fn install_map_snapshot_step(",
        "fn open_map_snapshot(",
    );
    let heap_step = section(
        gc,
        "pub fn install_persistent_map_snapshot_step",
        "/// Install the current GetMapElements value",
    );
    let snapshot_visit = section(
        interp,
        "fn visit_roots_mut<'roots>(\n        &'roots mut self,",
        "fn take_continuation(",
    );
    let execution_visit = section(
        interp,
        "pub fn visit_execution_roots_mut<'roots>(",
        "pub fn execution_root_counts(",
    );

    assert!(install.contains("start_or_resume_resident_yielding_map_snapshot"));
    for reservation in ["Pair", "Binding", "ResidentIdentity", "Schedule"] {
        assert!(install.contains(&format!("YieldingMapSnapshotReservation::{reservation}")));
    }
    assert!(install.contains("prepare_resident_yielding_map_snapshot_semantic_root"));
    assert!(install.contains("fulfill_yielding_map_snapshot_semantic_root"));
    assert!(install.contains("finish_resident_yielding_map_snapshot_semantic_root"));
    assert!(install.contains("cancel_resident_yielding_map_snapshot_semantic_root"));
    assert!(install.contains("retire_resident_yielding_map_snapshot_duplicate_root"));
    assert!(install.contains("Progress::Ready { work_charged, .. } => return pending"));
    assert!(install.contains("entry().base_checkpoint()"));
    assert!(install.contains("resident_yielding_map_snapshot_semantic_category_ordinal"));
    assert!(install.contains("PreparedTermBuildPlan::build"));
    assert!(install.contains("resident_yielding_map_snapshot_result_partition"));
    assert!(install.contains("drop(retained_zero_roots)"));
    assert!(install.contains(".publish_committed()"));
    assert!(heap_step.contains("slot_mut(accumulator_root_ordinal)"));
    assert!(heap_step.contains("commit.exported_root"));
    assert!(!heap_step.contains("built_result: ProcessBuiltTerm"));

    assert!(snapshot_visit.contains("postcollection_source_category_ordinal"));
    assert!(snapshot_visit.contains(".category_ordinal(map)"));
    assert!(!snapshot_visit.contains("map.resident_parts().1"));
    assert!(execution_visit.contains("retain_yielding_map_snapshot"));
    assert!(inventory.contains("fulfill_yielding_map_snapshot_semantic_root"));
    assert!(inventory.contains("YieldingMapSnapshotPostCollectionAuthority::new"));
    assert!(inventory.contains("with_yielding_map_snapshots"));
    assert!(gc.contains("ProcessRegionYieldingMapSnapshotPostCollection"));
    assert!(gc.contains("snapshot.snapshot_generation"));
    assert!(gc.contains("core::slice::from_ref(&source)"));
    assert!(gc.contains("refresh_map_update_candidate_semantics_after_collection"));
    assert!(maps.contains("YieldingMapSnapshotStep::Pending { reductions }"));
}

#[test]
fn selected_crc_lends_each_window_without_copy_scratch() {
    let checksum = include_str!("../../dreamvm-bif-erlang/src/checksum.rs");
    let selected = section(
        checksum,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl YieldingBifContinuation for Crc32Continuation",
        "crc32_combine(CRC1",
    );

    assert!(selected.contains(".with_binary_window("));
    assert!(!selected.contains("copy_binary_window"));
    assert!(!selected.contains("Vec::new()"));
    assert!(checksum.contains("scoped_crc32_hashes_otp_slice_boundary_without_copying"));
}

#[test]
fn selected_longest_common_compares_paired_windows_without_scratch() {
    let binary = include_str!("../../dreamvm-bif-erlang/src/binary_mod.rs");
    let selected = section(
        binary,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl YieldingBifContinuation for LongestCommonContinuation",
        "binary:part/{2,3}",
    );

    assert!(selected.contains(".with_binary_window_pair("));
    assert!(!selected.contains("copy_binary_window"));
    assert!(!selected.contains("[0_u8; COMMON_STRIDE_BYTES]"));
    assert!(binary.contains("paired_windows_keep_the_otp_budget_and_reject_without_advancing"));
}
