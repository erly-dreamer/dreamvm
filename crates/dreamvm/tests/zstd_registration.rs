//! NIF-5: `zstd:compress/1` + `decompress/1` are registered in the merged BIF
//! dispatch table (via `dreamvm-bif-zstd`'s BIF_REGISTRY extend + inventory).
//!
//! NOTE: registration is necessary but NOT sufficient for the BIFs to *answer* a
//! `zstd:compress` call: the CallExt dispatch must route a module-qualified call
//! to the native BIF (native-BIF-wins) rather than run the loaded `zstd.beam`
//! bytecode. That end-to-end path is exercised by the (currently `#[ignore]`d)
//! `dreamvm-test/tests/zstd_diff.rs` and is blocked on the dispatch decision
//! flagged to the lead.
#[test]
fn zstd_codec_bifs_are_in_the_merged_table() {
    let table = dreamvm::build_bif_table();
    assert!(
        table.lookup("zstd", "compress", 1).is_some(),
        "zstd:compress/1 must be registered"
    );
    assert!(
        table.lookup("zstd", "decompress", 1).is_some(),
        "zstd:decompress/1 must be registered"
    );
}
