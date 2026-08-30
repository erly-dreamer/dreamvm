//! Guards the selected provider graph against legacy table re-entry.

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
        ("maps", include_str!("../../dreamvm-bif-maps/Cargo.toml")),
        (
            "os-mon",
            include_str!("../../dreamvm-bif-os-mon/Cargo.toml"),
        ),
        (
            "password",
            include_str!("../../dreamvm-bif-password/Cargo.toml"),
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
        "dreamvm-bif-os-mon",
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

#[test]
fn selected_maps_keeps_only_the_higher_order_table() {
    let dispatch = include_str!("../../dreamvm-bif-maps/src/dispatch.rs");
    let library = include_str!("../../dreamvm-bif-maps/src/lib.rs");
    let selector = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";

    for legacy in [
        "use crate::access",
        "pub use dreamvm_error::BifFn",
        "pub struct BifEntry",
        "pub static BIF_REGISTRY",
        "pub struct BifTable",
    ] {
        let offset = dispatch
            .find(legacy)
            .expect("legacy maps declaration exists");
        assert!(
            dispatch[..offset].ends_with(&format!("{selector}\n")),
            "legacy maps declaration lacks the selected exclusion: {legacy}"
        );
    }

    assert!(library.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n\
         pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};"
    ));
    for retained in ["pub static HO_BIF_REGISTRY", "pub struct HoBifTable"] {
        let offset = dispatch
            .find(retained)
            .expect("higher-order maps declaration exists");
        assert!(
            !dispatch[..offset].ends_with(&format!("{selector}\n")),
            "higher-order maps declaration was hidden: {retained}"
        );
    }
}

#[test]
fn selected_scoped_providers_hide_only_legacy_tables() {
    let selector = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    for (name, dispatch, library, retained) in [
        (
            "os-mon",
            include_str!("../../dreamvm-bif-os-mon/src/dispatch.rs"),
            include_str!("../../dreamvm-bif-os-mon/src/lib.rs"),
            "pub const OS_MON_MODULES",
        ),
        (
            "password",
            include_str!("../../dreamvm-bif-password/src/dispatch.rs"),
            include_str!("../../dreamvm-bif-password/src/lib.rs"),
            "pub const PASSWORD_NIF_MODULES",
        ),
    ] {
        for legacy in [
            "pub use dreamvm_error::BifFn",
            "pub struct BifEntry",
            "pub static BIF_REGISTRY",
        ] {
            let offset = dispatch
                .find(legacy)
                .unwrap_or_else(|| panic!("{name} legacy declaration exists"));
            assert!(
                dispatch[..offset].ends_with(&format!("{selector}\n")),
                "{name} legacy declaration lacks the selected exclusion: {legacy}"
            );
        }
        assert!(library.contains(selector));
        let offset = dispatch
            .find(retained)
            .unwrap_or_else(|| panic!("{name} routing scope exists"));
        assert!(
            !dispatch[..offset].ends_with(&format!("{selector}\n")),
            "{name} routing scope was hidden: {retained}"
        );
    }
}
