//! Source guard for selected Rustler dirty-provider containment.
//!
//! The selected term-heap kernel excludes the legacy dirty registration and
//! execution authority while retaining the process query and effect traits
//! used by runtime assembly. The BIF macro must also reject dirty declarations
//! at compile time in the selected configuration.

fn assert_selected_hidden(source: &str, declaration: &str) {
    let selector = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let offset = source
        .find(declaration)
        .unwrap_or_else(|| panic!("dirty provider declaration exists: {declaration}"));
    assert!(
        source[..offset]
            .lines()
            .rev()
            .take(4)
            .any(|line| line == selector),
        "selected dirty provider still exposes: {declaration}"
    );
}

#[test]
fn selected_provider_excludes_legacy_dirty_registration_and_execution() {
    let source = include_str!("../src/dirty_rustler_vm.rs");

    for declaration in [
        "pub type RustlerDirtyBifFn",
        "pub struct RustlerDirtyRegistration",
        "inventory::collect!(RustlerDirtyRegistration);",
        "pub fn run_admitted",
        "pub fn run_unbound",
        "fn rust_panic_exception",
    ] {
        assert_selected_hidden(source, declaration);
    }

    assert!(
        source.contains(
            "#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]\n\
             mod completion_wake_tests"
        ),
        "legacy dirty completion tests must not enter the selected build"
    );
}

#[test]
fn selected_provider_preserves_process_capability_vocabulary() {
    let source = include_str!("../src/dirty_rustler_vm.rs");
    let selector = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";

    for declaration in [
        "pub trait RustlerDirtyProcessQueries",
        "pub trait RustlerDirtyProcessEffects",
    ] {
        let offset = source
            .find(declaration)
            .unwrap_or_else(|| panic!("dirty process capability exists: {declaration}"));
        assert!(
            !source[..offset].ends_with(&format!("{selector}\n")),
            "runtime assembly vocabulary was hidden with dirty dispatch: {declaration}"
        );
    }
}

#[test]
fn selected_dirty_declarations_remain_compile_fail() {
    let macro_source = include_str!("../../dreamvm-bif-macro/src/lib.rs");
    assert!(macro_source.contains(
        "compile_error!(\"selected stateless dispatch rejects dirty BIF registrations\");"
    ));
    assert!(macro_source.contains("fn dirty_rows_fail_closed_at_the_selected_pole()"));
}
