//! `zstd` NIF registration: the low-level leaf `*_nif` functions are registered

#![cfg(any(
    feature = "default-only-providers",
    feature = "term-heap-kernel-migration"
))]
//! in the merged BIF dispatch table via `dreamvm-bif-zstd`'s inventory.
//!
//! DREAM does not intercept the high-level `zstd:compress`/`decompress` as native
//! BIFs; those run as the real `zstd.beam` bytecode, which orchestrates over the
//! low-level leaves (the same shape OTP ships), so the merged table carries the
//! leaves rather than `compress/1`. End-to-end behaviour (one-shot, streaming,
//! dict, params; interop with OTP 29 and the `zstd` CLI) is covered by
//! `dreamvm-test/tests/zstd_diff.rs`.
#[test]
fn zstd_codec_nif_leaves_are_in_the_merged_table() {
    let table = dreamvm::build_bif_table();
    for (f, a) in [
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
    ] {
        assert!(
            table.lookup("zstd", f, a).is_some(),
            "zstd:{f}/{a} must be registered in the merged BIF table"
        );
    }
}
