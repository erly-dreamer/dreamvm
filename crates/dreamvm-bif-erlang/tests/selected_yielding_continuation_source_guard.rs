//! Selected resident yielding-BIF ownership and settlement guard.

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_yielding_entries_are_live_in_the_runtime_table() {
    let mut table = dreamvm_bif_erlang::BifTable::new();
    table.extend_process_bif_resolver();
    let process_table = dreamvm_bif_erlang::ProcessBifTable::new();
    for (module, function, arity) in [
        ("binary", "longest_common_prefix", 1),
        ("binary", "longest_common_suffix", 1),
        ("binary", "join", 2),
        ("erlang", "crc32", 1),
        ("erlang", "crc32", 2),
        ("erlang", "length", 1),
        ("erlang", "max", 2),
        ("erlang", "min", 2),
        ("erlang", "binary_to_list", 1),
        ("erlang", "term_to_binary", 1),
        ("erlang", "term_to_binary", 2),
        ("erlang", "binary_to_term", 1),
        ("erlang", "binary_to_term", 2),
    ] {
        assert!(
            table.lookup(module, function, arity).is_some(),
            "selected yielding entry is missing: {module}:{function}/{arity}"
        );
        if matches!(
            (module, function, arity),
            ("erlang", "term_to_binary" | "binary_to_term", 1 | 2)
        ) {
            assert!(
                process_table.lookup(module, function, arity).is_none(),
                "selected ETF entry must not enter the process BIF table: {module}:{function}/{arity}"
            );
            let resolved = table
                .lookup(module, function, arity)
                .expect("ordinary selected ETF entry resolves");
            assert!(
                table.process_bif_index(resolved).is_none(),
                "selected ETF entry must not carry a process-BIF sentinel: {module}:{function}/{arity}"
            );
        }
    }
}

#[test]
fn selected_entries_admit_the_existing_yielding_state_machines() {
    let binary = include_str!("../src/binary_mod.rs");
    let checksum = include_str!("../src/checksum.rs");
    let stdlib = include_str!("../src/stdlib.rs");
    let etf = include_str!("../src/term_to_binary.rs");

    for required in [
        "pub fn bif_binary_longest_common_prefix_1_selected<'call>(",
        "pub fn bif_binary_longest_common_suffix_1_selected<'call>(",
        "pub fn bif_binary_join_2_selected<'call>(",
        "pub fn bif_crc32_1_selected<'call>(",
        "pub fn bif_crc32_2_selected<'call>(",
        "pub fn bif_length_selected<'call>(",
        "pub fn bif_max_selected<'call>(",
        "pub fn bif_min_selected<'call>(",
        "pub fn bif_binary_to_list_selected<'call>(",
        "pub fn bif_term_to_binary_1_selected<'call>(",
        "pub fn bif_term_to_binary_2_selected<'call>(",
        "pub fn bif_binary_to_term_1_selected<'call>(",
        "pub fn bif_binary_to_term_2_selected<'call>(",
        "crate::cmp::start_maximum()",
        "crate::cmp::start_minimum()",
        ") -> dreamvm_bif_traits::NativeOutcome<'call> {",
        "dreamvm_bif_traits::NativeOutcome::YieldingBifStart(",
    ] {
        assert!(
            binary.contains(required)
                || checksum.contains(required)
                || stdlib.contains(required)
                || etf.contains(required),
            "missing selected yielding entry law: {required}"
        );
    }

    for forbidden in [
        "fn start_longest_common(\n    _bins: Term,",
        "fn start_binary_join(_first: Term",
        "fn start_crc32(hasher: crc32fast::Hasher, _data: Term",
        "fn start_length(_list: Term)",
        "fn start_binary_to_list(_binary: Term",
    ] {
        assert!(
            !binary.contains(forbidden)
                && !checksum.contains(forbidden)
                && !stdlib.contains(forbidden),
            "selected admission must not retain a dummy Term parameter: {forbidden}"
        );
    }

    for selected in [
        "bif_binary_longest_common_prefix_1_selected",
        "bif_binary_longest_common_suffix_1_selected",
        "bif_binary_join_2_selected",
        "bif_crc32_1_selected",
        "bif_crc32_2_selected",
        "bif_length_selected",
        "bif_max_selected",
        "bif_min_selected",
        "bif_binary_to_list_selected",
        "bif_term_to_binary_1_selected",
        "bif_term_to_binary_2_selected",
        "bif_binary_to_term_1_selected",
        "bif_binary_to_term_2_selected",
    ] {
        let source = if selected.contains("term_to_binary") || selected.contains("binary_to_term") {
            etf
        } else if selected.starts_with("bif_binary_") && !selected.contains("to_list") {
            binary
        } else if selected.starts_with("bif_crc32") {
            checksum
        } else {
            stdlib
        };
        let prefix = source
            .split(&format!("pub fn {selected}"))
            .next()
            .expect("selected entry name is present");
        let entry = prefix
            .rsplit_once("#[cfg(feature = \"term-heap-kernel-migration\")]\n")
            .map(|(_, entry)| entry)
            .expect("selected entry remains feature-qualified");
        assert!(
            entry.starts_with("#[dreamvm_bif_macro::bif(\n") && entry.ends_with(")]\n"),
            "selected entry must be emitted through the canonical BIF macro: {selected}"
        );
    }
}

#[test]
fn selected_starts_reach_the_single_scheduler_resume_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let beam = include_str!("../../dreamvm-sched/src/beam.rs");
    let kernel = include_str!("../../dreamvm-sched/src/process_kernel.rs");
    let run_loop = include_str!("../../dreamvm-sched/src/run_loop/mod.rs");

    for required in [
        "Ok(SelectedNativeOutcome::YieldingBifStart(start))",
        "install_yielding_bif_from_arguments(start, &holder.arguments, origin_bif)",
        "pub fn has_resident_yielding_bif(&self) -> bool",
    ] {
        assert!(
            interp.contains(required),
            "missing selected yielding interpreter consumer: {required}"
        );
    }
    for required in [
        "pub(crate) fn resume_running_yielding_bif(",
        "let mut context = dreamvm_error::YieldingResumeContext::new(&mut destination);",
        "task.interp.retire_resident_yielding_bif();",
        "pub(crate) fn test_has_resident_yielding_bif(&self, pid: &DreamPid) -> bool",
        "task.interp.has_resident_yielding_bif()",
    ] {
        assert!(
            kernel.contains(required),
            "missing selected yielding scheduler terminal: {required}"
        );
    }
    assert!(beam.contains("pub fn test_has_resident_yielding_bif(&self, pid: &DreamPid) -> bool"));
    assert!(beam.contains("self.kernel.test_has_resident_yielding_bif(pid)"));
    for required in [
        "if task.interp.has_resident_yielding_bif()",
        "active_kernel.resume_running_yielding_bif(task, &mut heap_scope)",
    ] {
        assert!(
            run_loop.contains(required),
            "missing selected yielding run-loop consumer: {required}"
        );
    }
}

#[test]
fn selected_continuations_keep_only_opaque_roots_and_host_state() {
    let binary = include_str!("../src/binary_mod.rs");
    let checksum = include_str!("../src/checksum.rs");
    let stdlib = include_str!("../src/stdlib.rs");

    for required in [
        "binaries: Vec<(YieldingRootId, usize)>",
        "list: YieldingRootId",
        "separator: YieldingRootId",
        "context.return_root(first)?",
    ] {
        assert!(
            binary.contains(required),
            "missing selected binary law: {required}"
        );
    }
    for required in [
        "work: Vec<YieldingRootId>",
        "root: YieldingRootId",
        "context.small_integer(root)?",
        ".with_binary_window(",
    ] {
        assert!(
            checksum.contains(required),
            "missing selected checksum law: {required}"
        );
    }
    let selected_crc = checksum
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl YieldingBifContinuation for Crc32Continuation")
        .nth(1)
        .and_then(|tail| tail.split("crc32_combine(CRC1").next())
        .expect("selected CRC continuation remains delimited");
    assert!(!selected_crc.contains("copy_binary_window"));
    assert!(!selected_crc.contains("Vec::new()"));
    for required in [
        "original: YieldingRootId",
        "cursor: YieldingRootId",
        "binary: YieldingRootId",
        "acc: YieldingRootId",
        "context.replace_root_from_binary_window(",
        "context.raise_length_badarg(self.original)?",
    ] {
        assert!(
            stdlib.contains(required),
            "missing selected stdlib law: {required}"
        );
    }

    for (source, legacy) in [
        (binary, "struct LongestCommonContinuation"),
        (binary, "struct BinaryJoinContinuation"),
        (checksum, "struct Crc32Continuation"),
        (stdlib, "struct LengthContinuation"),
        (stdlib, "struct BinaryToListContinuation"),
    ] {
        let gate = format!("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n{legacy}");
        assert!(
            source.contains(&gate),
            "legacy continuation must be excluded from selected builds: {legacy}"
        );
    }

    let selected_common = binary
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl YieldingBifContinuation for LongestCommonContinuation")
        .nth(1)
        .and_then(|tail| tail.split("binary:part/{2,3}").next())
        .expect("selected longest-common continuation remains delimited");
    assert!(selected_common.contains(".with_binary_window_pair("));
    assert!(!selected_common.contains("let mut first = [0_u8;"));
    assert!(!selected_common.contains("let mut other = [0_u8;"));
}

#[test]
fn selected_continuations_pin_root_census_and_otp_reduction_boundaries() {
    let binary = include_str!("../src/binary_mod.rs");
    let checksum = include_str!("../src/checksum.rs");
    let stdlib = include_str!("../src/stdlib.rs");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");

    assert!(binary.contains("COMMON_BITS_PER_SLICE as isize"));
    assert!(binary.contains("JOIN_UNITS_PER_SLICE - units"));
    assert!(checksum.contains("CRC32_BYTES_PER_SLICE - processed"));
    assert!(stdlib.contains("visited < LENGTH_CELLS_PER_SLICE"));
    assert!(stdlib.contains("remaining.min(BINARY_TO_LIST_BYTES_PER_SLICE)"));

    for required in [
        "continuation.visit_roots_mut(",
        "self.roots.visit_roots_mut(&mut visit);",
        "for snapshot in &mut self.map_snapshots.slots",
        "for root in &mut snapshot.semantic_roots",
        "for root in &mut self.semantic_pair.semantic_roots",
        "session.visit_roots_mut(visit);",
    ] {
        assert!(
            interp.contains(required),
            "selected yielding root visitation lost: {required}"
        );
    }
    assert!(interp.contains("map_or(0, ResidentYieldingBif::root_count)"));
    assert!(interp.contains("next_yielding_bif_generation"));
    assert!(interp.contains("YieldingResumeFailure::GenerationExhausted"));
}

#[test]
fn selected_binary_join_lends_segments_and_retires_completed_roots() {
    let binary = include_str!("../src/binary_mod.rs");
    let selected_join = binary
        .split(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl YieldingBifContinuation for BinaryJoinContinuation",
        )
        .nth(1)
        .and_then(|tail| tail.split("binary:encode_unsigned/{1,2}").next())
        .expect("selected binary join continuation remains delimited");

    for required in [
        "fn reserve_output(",
        "Self::reserve_output(output, take)?",
        "fn append_segment(",
        "context.with_binary_window(root, *offset, take",
        "let Some(()) = appended else",
        "output.extend_from_slice(bytes)",
    ] {
        assert!(
            binary.contains(required),
            "missing selected join support law: {required}"
        );
    }
    for required in [
        "context.release_root(cursor.root)",
        "self.part = Some(cursor);",
    ] {
        assert!(
            selected_join.contains(required),
            "missing selected join law: {required}"
        );
    }
    assert!(!selected_join.contains("context.copy_binary_window("));
    assert!(!selected_join.contains("let mut bytes = Vec::new()"));

    for evidence in [
        "selected_join_preserves_empty_single_and_multi_shapes",
        "selected_join_releases_many_small_parts_at_the_slice_boundary",
        "selected_join_late_improper_tail_keeps_work_and_raises_badarg",
        "selected_join_rejection_never_advances_or_publishes",
        "assert_eq!(destination.max_occupied, 4)",
        "assert_eq!(destination.max_slots, 4)",
    ] {
        assert!(
            selected_join.contains(evidence),
            "missing selected join evidence: {evidence}"
        );
    }
}

#[test]
fn selected_binary_to_list_builds_inside_the_window_loan() {
    let error = include_str!("../../dreamvm-error/src/lib.rs");
    let stdlib = include_str!("../src/stdlib.rs");
    let selected = stdlib
        .split(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl YieldingBifContinuation for BinaryToListContinuation",
        )
        .nth(1)
        .and_then(|tail| tail.split("erlang:binary_to_list/3").next())
        .expect("selected binary-to-list continuation remains delimited");

    for required in [
        "pub fn replace_root_from_binary_window(",
        "PreparedTermBuildPlan::build(local_root_count",
        "let Some(plan) = plan else",
        "YieldingBuildTarget::Retained(target)",
    ] {
        assert!(
            error.contains(required),
            "missing binary-window build law: {required}"
        );
    }
    for required in [
        "context.replace_root_from_binary_window(",
        "for &byte in bytes.iter().rev()",
        "if !installed",
        "self.remaining = Some(chunk_start);",
        "selected_binary_to_list_preserves_empty_and_one_byte_shapes",
        "selected_binary_to_list_keeps_exact_slice_and_slice_plus_one_charges",
        "selected_binary_to_list_retries_projection_and_install_atomically",
    ] {
        assert!(
            selected.contains(required),
            "missing selected binary-to-list law: {required}"
        );
    }
    assert!(!selected.contains("context.copy_binary_window("));
    assert!(!selected.contains("let mut bytes = Vec::new()"));
    assert!(!selected.contains("context.replace_root(acc, &[acc]"));
    assert!(
        selected.find("if !installed").expect("install check")
            < selected
                .find("self.remaining = Some(chunk_start);")
                .expect("progress update"),
        "binary-to-list progress changes only after installation"
    );
}

#[test]
fn selected_etf_magic_saves_use_scheduler_authority_without_replay() {
    let error = include_str!("../../dreamvm-error/src/lib.rs");
    let etf = include_str!("../src/term_to_binary.rs");
    let kernel = include_str!("../../dreamvm-sched/src/process_kernel.rs");

    for required in [
        "fn save_etf_magic_reference(",
        "pub fn save_etf_magic_reference(",
        "self.destination\n            .save_etf_magic_reference(reference, payload)",
    ] {
        assert!(
            error.contains(required),
            "missing typed MagicRef save boundary: {required}"
        );
    }
    for required in [
        "SelectedEtfRuntime::EncodeMagicSave {",
        "let (reference, payload) = request.into_parts();",
        "context.save_etf_magic_reference(&reference, &payload)",
        "magic: Some(remaining)",
    ] {
        assert!(
            etf.contains(required),
            "missing deferred MagicRef save law: {required}"
        );
    }
    assert!(
        !etf.contains("request.publish()"),
        "lexical ETF continuation must not publish MagicRef identity effects"
    );
    assert!(kernel.contains("Ok(payload.save_reference(reference).is_ok())"));
    assert!(
        etf.find("context.save_etf_magic_reference(&reference, &payload)")
            .expect("scheduler save call")
            < etf
                .rfind("magic: Some(remaining)")
                .expect("cursor advance after save"),
        "the cursor advances only after scheduler publication succeeds"
    );
}

#[test]
fn selected_yielding_map_lexical_authority_is_ephemeral_and_purpose_private() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let gc = include_str!("../../dreamvm-gc/src/heap.rs");
    let inventory = include_str!("../../dreamvm-sched/src/root_inventory.rs");
    let kernel = include_str!("../../dreamvm-sched/src/process_kernel.rs");
    let run_loop = include_str!("../../dreamvm-sched/src/run_loop/mod.rs");

    let authority = interp
        .split("/// Move-only authority for one current selected dispatch's lexical semantics.")
        .nth(1)
        .and_then(|tail| tail.split("impl std::ops::Deref").next())
        .expect("the current-dispatch authority remains delimited");
    for required in [
        "#[doc(hidden)]",
        "#[must_use = \"the current dispatch authority must be consumed by one stopped transaction\"]",
        "_thread_bound: core::marker::PhantomData<std::rc::Rc<()>>",
        "pub fn consume<R>(",
        "impl for<'owner> FnOnce(ActivatedModuleLiteralSemanticCapability<'owner>) -> R",
    ] {
        assert!(
            authority.contains(required),
            "missing move-only lexical authority law: {required}"
        );
    }
    for forbidden in ["#[derive(Clone", "impl Clone", "pub owner:"] {
        assert!(
            !authority.contains(forbidden),
            "the lexical authority must remain private and move-only: {forbidden}"
        );
    }
    for retired in [
        "with_current_literal_semantic_capability",
        "with_literal_semantic_capability",
    ] {
        assert!(
            !interp.contains(retired),
            "the move-only authority must remain the sole lexical capability lender: {retired}"
        );
    }

    for retained in [
        "struct ResidentYieldingBif {",
        "pub struct YieldingMapSnapshotSemanticRootAdmission {",
    ] {
        let body = interp
            .split(retained)
            .nth(1)
            .and_then(|tail| tail.split("}\n").next())
            .expect("retained interpreter state remains delimited");
        assert!(
            !body.contains("CurrentDispatchLiteralSemanticAuthority"),
            "lexical authority must not enter retained state: {retained}"
        );
    }
    for retained in [
        "pub struct ProcessRegionPostCollection<'roots> {",
        "pub struct ProcessRegionYieldingMapSnapshotPostCollection<'roots> {",
    ] {
        let body = gc
            .split(retained)
            .nth(1)
            .and_then(|tail| tail.split("}\n").next())
            .expect("postcollection state remains delimited");
        assert!(
            !body.contains("CurrentDispatchLiteralSemanticAuthority"),
            "lexical authority must not enter postcollection state: {retained}"
        );
    }

    let postcollection = gc
        .split("fn run(\n")
        .nth(1)
        .and_then(|tail| tail.split("fn assert_process_region_capabilities").next())
        .expect("postcollection refresh remains delimited");
    let snapshots = postcollection
        .split("for snapshot in self.yielding_map_snapshots")
        .nth(1)
        .and_then(|tail| {
            tail.split("if let Some(pair) = self.yielding_semantic_pair")
                .next()
        })
        .expect("yielding snapshot refresh remains delimited");
    assert!(
        snapshots.contains(".refresh_lexical_map_update_candidate_semantics_after_collection(")
    );
    assert!(!snapshots.contains(".refresh_map_update_candidate_semantics_after_collection("));
    let other_refreshes = postcollection
        .replace(snapshots, "")
        .matches(".refresh_map_update_candidate_semantics_after_collection(")
        .count();
    assert_eq!(
        other_refreshes, 4,
        "only yielding map snapshots switch to lexical refresh authority"
    );

    assert!(inventory.contains("fulfill_lexical_map_update_resident_semantic_root("));
    assert!(kernel.contains("lexical_authority.consume(|capability|"));
    assert!(run_loop.contains("lexical_authority\n                        .consume(|capability|"));
    for retained_source in [interp, gc, inventory, kernel, run_loop] {
        assert!(
            !retained_source.contains(
                "CurrentDispatchLiteralSemanticAuthority: CurrentDispatchLiteralSemanticAuthority"
            ),
            "the authority must never be retained in a named field"
        );
    }
}
