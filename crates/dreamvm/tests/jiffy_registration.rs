//! `jiffy:encode/1,2` + `decode/1,2` are registered in the merged BIF dispatch
//! table (via `dreamvm-bif-jiffy`'s `#[bif]` inventory).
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
        assert!(
            table.lookup("jiffy", f, a).is_some(),
            "jiffy:{f}/{a} must be registered in the merged BIF table"
        );
    }
}
