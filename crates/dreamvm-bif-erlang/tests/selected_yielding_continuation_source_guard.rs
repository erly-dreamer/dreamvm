//! Selected resident yielding-BIF ownership and settlement guard.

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

    assert!(interp.contains("continuation.visit_roots_mut(|slot|"));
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
