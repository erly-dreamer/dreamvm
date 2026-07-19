//! Compile contracts for Rustler 0.37's product-shape derives.
//!
//! Regenerate snapshots after an intentional diagnostic change with
//! `TRYBUILD=overwrite cargo test -p rustler --test derive_ui`.

#[test]
fn product_derives_preserve_valid_source_and_reject_invalid_declarations() {
    let tests = trybuild::TestCases::new();
    tests.pass("tests/ui/derive/product_shapes.rs");
    tests.pass("tests/ui/derive/directional.rs");
    tests.pass("tests/ui/derive/generics.rs");

    for case in [
        "invalid_map_target",
        "invalid_tuple_target",
        "invalid_record_target",
        "invalid_struct_target",
        "invalid_exception_target",
        "invalid_map_fields",
        "invalid_struct_fields",
        "invalid_exception_fields",
        "missing_record_tag",
        "missing_struct_module",
        "missing_exception_module",
        "malformed_tag",
        "malformed_module",
        "unknown_option",
        "malformed_rustler_attribute",
    ] {
        tests.compile_fail(format!("tests/ui/derive/{case}.rs"));
    }
}
