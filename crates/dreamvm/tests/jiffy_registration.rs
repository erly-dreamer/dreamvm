//! `jiffy:encode/1,2` + `decode/1,2` are registered in the merged BIF dispatch
//! table (via `dreamvm-bif-jiffy`'s `#[bif]` inventory).

#![cfg(feature = "default-only-providers")]
//!
//! Guards the arity-2 option-matrix surface: the arity-1 forms shipped earlier,
//! and the arity-2 forms (`encode/2`, `decode/2`) were added with the jiffy
//! option matrix. This is the cheap cross-crate registration check that the
//! per-crate jiffy oracle tests (which call the Rust `_inner` fns directly) do
//! not exercise.
#[test]
fn jiffy_bifs_are_in_the_merged_table() {
    let table = dreamvm::build_bif_table();
    for (f, a) in [("encode", 1), ("encode", 2), ("decode", 1), ("decode", 2)] {
        let bif = table
            .lookup("jiffy", f, a)
            .unwrap_or_else(|| panic!("jiffy:{f}/{a} must be registered in the merged BIF table"));
        assert!(
            !table.requires_wrapper(bif),
            "jiffy:{f}/{a} is native-only and must not trigger wrapper loading"
        );
    }

    let zstd = table
        .lookup("zstd", "init_compress_nif", 0)
        .expect("zstd:init_compress_nif/0 must be registered");
    assert!(
        table.requires_wrapper(zstd),
        "the validated zstd interception must classify its BIFs as wrapper-required"
    );
}
