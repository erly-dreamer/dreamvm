use super::*;

#[test]
fn enumerable_rows_are_the_dispatch_selector_authority() {
    let rows: Vec<_> = iter_native_entry_intercept_mfas().collect();
    assert_eq!(
        rows[..NATIVE_ENTRY_INTERCEPTS.len()],
        vec![
            ("erlang", "apply", 2),
            ("erlang", "apply", 3),
            ("erlang", "send", 2),
            ("erlang", "send", 3),
            ("erlang", "!", 2),
        ]
    );
    for &(module, function, arity) in &rows {
        assert!(
            native_entry_intercept_kind(module, function, arity).is_some()
                || module == "ets" && selected_public_ets_operation(function, arity).is_some()
        );
    }
    assert_eq!(native_entry_intercept_kind("erlang", "apply", 1), None);
    assert!(selected_public_ets_operation("first_lookup", 0).is_none());
    assert!(selected_public_ets_operation("first_lookup", 2).is_none());
    assert!(selected_public_ets_operation("select", 4).is_none());
    assert!(rows.contains(&("ets", "first_lookup", 1)));
    assert!(rows.contains(&("ets", "last_lookup", 1)));
    assert!(selected_public_ets_operation("foldl", 3).is_some());
    assert!(!rows.contains(&("ets", "foldl", 3)));
    assert!(!rows.contains(&("ets", "foldr", 3)));
}
