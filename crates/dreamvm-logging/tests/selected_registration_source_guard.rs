//! Source guards for the selected logging registration composition.

fn migration_feature(manifest: &str) -> &str {
    manifest
        .split("term-heap-kernel-migration = [")
        .nth(1)
        .and_then(|tail| tail.split(']').next())
        .expect("the manifest declares the migration feature")
}

#[test]
fn selected_logging_forwards_one_coherent_runtime_boundary() {
    let manifest = include_str!("../Cargo.toml");
    let feature = migration_feature(manifest);
    for dependency in [
        "dreamvm-bif-traits",
        "dreamvm-code-server",
        "dreamvm-error",
        "dreamvm-resources",
        "dreamvm-term",
    ] {
        assert!(
            feature.contains(&format!("{dependency}/term-heap-kernel-migration")),
            "selected logging omits {dependency}"
        );
    }

    let interp = include_str!("../../dreamvm-interp/Cargo.toml");
    assert!(migration_feature(interp).contains("dreamvm-logging/term-heap-kernel-migration"));
}

#[test]
fn selected_logging_hides_only_the_legacy_dispatch_registry() {
    let library = include_str!("../src/lib.rs");
    let dispatch = include_str!("../src/dispatch.rs");
    let selector = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";

    for declaration in [
        "pub mod dispatch;",
        "pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn};",
    ] {
        let offset = library
            .find(declaration)
            .expect("the default logging registry remains exported");
        assert!(library[..offset].ends_with(&format!("{selector}\n")));
    }

    for legacy in [
        "pub use dreamvm_error::BifFn",
        "pub struct BifEntry",
        "pub static BIF_REGISTRY",
        "fn shim_emit_log_event_1(args: &[Term])",
    ] {
        assert!(dispatch.contains(legacy));
    }
    assert!(library.contains("pub mod backend;"));
    assert!(library.contains("pub mod bifs;"));
    assert!(!library.contains("pub use dreamvm_bif_traits::BifFn"));
}
