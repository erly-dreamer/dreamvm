//! Arithmetic registration costs for the selected providers.
//! Behavioral evidence uses the scheduler's real fixtures and pinned OTP.
//! See selected_get_map_elements_oracle for div/rem/trunc/round and the
//! selected_arithmetic_boundary test for arithmetic terminal failures.

use dreamvm_bif_erlang::BIF_REGISTRY;

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

#[test]
fn add_cost_is_2() {
    assert_eq!(find_bif("+", 2).cost_model.constant(), Some(2));
}

#[test]
fn sub_cost_is_2() {
    assert_eq!(find_bif("-", 2).cost_model.constant(), Some(2));
}

#[test]
fn mul_cost_is_2() {
    assert_eq!(find_bif("*", 2).cost_model.constant(), Some(2));
}

#[test]
fn div_cost_is_2() {
    assert_eq!(find_bif("div", 2).cost_model.constant(), Some(2));
}

#[test]
fn rem_cost_is_2() {
    assert_eq!(find_bif("rem", 2).cost_model.constant(), Some(2));
}
