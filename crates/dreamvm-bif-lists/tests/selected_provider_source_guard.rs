fn migration_feature(manifest: &str) -> &str {
    manifest
        .split("term-heap-kernel-migration = [")
        .nth(1)
        .and_then(|tail| tail.split(']').next())
        .expect("provider declares the migration feature")
}

#[test]
fn providers_select_one_stateless_traits_boundary() {
    let providers = [
        (
            "erlang",
            include_str!("../../dreamvm-bif-erlang/Cargo.toml"),
        ),
        ("file", include_str!("../../dreamvm-bif-file/Cargo.toml")),
        ("inet", include_str!("../../dreamvm-bif-inet/Cargo.toml")),
        ("lists", include_str!("../Cargo.toml")),
        (
            "crypto",
            include_str!("../../dreamvm-bif-crypto/Cargo.toml"),
        ),
    ];

    for (name, manifest) in providers {
        assert!(
            migration_feature(manifest).contains("dreamvm-bif-traits/term-heap-kernel-migration"),
            "{name} must select the stateless traits boundary"
        );
    }

    assert!(
        migration_feature(providers_manifest("erlang"))
            .contains("dreamvm-bif-file/term-heap-kernel-migration")
    );
    assert!(
        migration_feature(providers_manifest("file"))
            .contains("dreamvm-bif-inet/term-heap-kernel-migration")
    );
}

fn providers_manifest(name: &str) -> &'static str {
    match name {
        "erlang" => include_str!("../../dreamvm-bif-erlang/Cargo.toml"),
        "file" => include_str!("../../dreamvm-bif-file/Cargo.toml"),
        _ => panic!("unknown provider manifest"),
    }
}

#[test]
fn interpreter_forwards_every_direct_selected_provider() {
    let manifest = include_str!("../../dreamvm-interp/Cargo.toml");
    let feature = migration_feature(manifest);
    for dependency in [
        "dreamvm-bif-erlang",
        "dreamvm-bif-file",
        "dreamvm-bif-crypto",
        "dreamvm-bif-inet",
        "dreamvm-bif-lists",
        "dreamvm-bif-maps",
        "dreamvm-bif-password",
        "dreamvm-bif-traits",
    ] {
        assert!(
            feature.contains(&format!("{dependency}/term-heap-kernel-migration")),
            "interpreter migration feature omits {dependency}"
        );
    }
}

#[test]
fn selected_lists_keeps_only_the_higher_order_table() {
    let dispatch = include_str!("../src/dispatch.rs");
    let library = include_str!("../src/lib.rs");
    let selector = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";

    for legacy in [
        "use crate::construction",
        "pub use dreamvm_error::BifFn",
        "pub struct BifEntry",
        "pub static BIF_REGISTRY",
        "pub struct BifTable",
    ] {
        let offset = dispatch
            .find(legacy)
            .expect("legacy lists declaration exists");
        assert!(
            dispatch[..offset].ends_with(&format!("{selector}\n")),
            "legacy lists declaration lacks the selected exclusion: {legacy}"
        );
    }

    assert!(library.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n\
         pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};"
    ));
    for retained in ["pub static HO_BIF_REGISTRY", "pub struct HoBifTable"] {
        let offset = dispatch
            .find(retained)
            .expect("higher-order lists declaration exists");
        assert!(
            !dispatch[..offset].ends_with(&format!("{selector}\n")),
            "higher-order lists declaration was hidden: {retained}"
        );
    }
}

#[test]
fn selected_single_pole_providers_hide_legacy_dispatch_modules() {
    for (name, library) in [
        (
            "crypto",
            include_str!("../../dreamvm-bif-crypto/src/lib.rs"),
        ),
        ("file", include_str!("../../dreamvm-bif-file/src/lib.rs")),
        ("inet", include_str!("../../dreamvm-bif-inet/src/lib.rs")),
    ] {
        let selector = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
        for legacy in ["mod dispatch;", "pub use dispatch::{"] {
            let offset = library
                .find(legacy)
                .unwrap_or_else(|| panic!("{name} retains its default dispatch declaration"));
            assert!(
                library[..offset].ends_with(&format!("{selector}\n")),
                "{name} selected build exposes legacy dispatch through {legacy}"
            );
        }
    }
}
