//! Type-test registration costs for the selected providers.
//! Behavioral evidence uses the scheduler's real fixtures and pinned OTP.
//! See selected_get_map_elements_oracle for integer, range, atom, and record
//! predicates, and the CLI prim_buffer differential for resource references.

use dreamvm_bif_erlang::BIF_REGISTRY;

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

#[test]
fn is_integer_cost_is_1() {
    assert_eq!(find_bif("is_integer", 1).cost_model.constant(), Some(1));
}

#[test]
fn is_integer_3_cost_is_2() {
    assert_eq!(find_bif("is_integer", 3).cost_model.constant(), Some(2));
}

#[test]
fn is_atom_cost_is_1() {
    assert_eq!(find_bif("is_atom", 1).cost_model.constant(), Some(1));
}
