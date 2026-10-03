//! Registration costs for the selected prim_buffer providers.
//!
//! The real CLI prim_buffer differential covers buffer lifecycle, ordered
//! reads, invalid resources, iovec segments, byte search, and advisory locking.

use dreamvm_bif_erlang::BifTable;

#[test]
fn all_prim_buffer_bifs_registered_with_cost_one() {
    let t = BifTable::new();
    for (func, arity) in [
        ("new", 0u32),
        ("size", 1),
        ("peek_head", 1),
        ("copying_read", 2),
        ("write", 2),
        ("skip", 2),
        ("find_byte_index", 2),
        ("try_lock", 1),
        ("unlock", 1),
    ] {
        let bif_ref = t
            .lookup("prim_buffer", func, arity)
            .unwrap_or_else(|| panic!("prim_buffer:{func}/{arity} must be registered"));
        let view = t.entry_view(bif_ref).expect("entry_view");
        assert_eq!(
            view.cost_model.constant(),
            Some(1),
            "prim_buffer:{func}/{arity} cost must be 1"
        );
    }
}
