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
        "context.copy_binary_window(",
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
        "context.raise_length_badarg(self.original)?",
        "context.replace_root(acc, &[acc]",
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
