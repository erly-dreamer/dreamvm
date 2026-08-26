//! Source guards for the selected port registration and trap boundary.

const MANIFEST: &str = include_str!("../Cargo.toml");
const LIB_SOURCE: &str = include_str!("../src/lib.rs");
const PORT_SOURCE: &str = include_str!("../src/port.rs");

#[test]
fn selected_composition_forwards_the_process_owner_boundary() {
    assert!(
        MANIFEST.contains("dreamvm-process/term-heap-kernel-migration"),
        "selected port composition omits the process owner"
    );
}

#[test]
fn selected_composition_does_not_export_the_legacy_dispatch_table() {
    let gate = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let module = LIB_SOURCE
        .find("mod dispatch;")
        .expect("port dispatch module declaration");
    let export = LIB_SOURCE
        .find("pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};")
        .expect("default port dispatch export");

    assert!(LIB_SOURCE[..module].ends_with(&format!("{gate}\n")));
    assert!(LIB_SOURCE[..export].ends_with(&format!("{gate}\n")));
}

#[test]
fn selected_write_trap_carries_a_host_completion_into_the_destination() {
    let future_start = PORT_SOURCE
        .find("let fut = async move {")
        .expect("port write future");
    let selected_marker = "#[cfg(feature = \"term-heap-kernel-migration\")]\n        let outcome = \
         dreamvm_bif_inet::trap_io(";
    let selected_start = PORT_SOURCE[future_start..]
        .find(selected_marker)
        .map(|offset| future_start + offset)
        .expect("selected destination-scoped trap call");
    let producer = &PORT_SOURCE[future_start..selected_start];

    assert!(producer.contains("PortWriteCompletion::Success"));
    assert!(producer.contains("PortWriteCompletion::Error"));
    assert!(!producer.contains("Term::"));
    assert!(!producer.contains("OffHeapTerm"));
    assert!(!producer.contains("Rc<"));

    let selected = &PORT_SOURCE[selected_start..];
    assert!(selected.contains("PortWriteCompletion::into_term,"));
    assert!(selected.contains("builder.atom(erly_symbols::Atom::known(\"true\"))?"));
    assert!(selected.contains("builder.atom(erly_symbols::Atom::known(\"error\"))?"));
    assert!(selected.contains("builder.select_result(result)"));
}
