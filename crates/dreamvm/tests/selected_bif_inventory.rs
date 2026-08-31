//! Selected-facade proof for stateless BIF linkage and legacy omission.

#![cfg(feature = "term-heap-kernel-migration")]

use dreamvm_error::NativeAuthoringSurface;
use dreamvm_term::{BifRef, BifResolver};

fn atom(name: &str) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(name.as_bytes()).expect("fixture atom")
}

#[test]
fn selected_facade_retains_the_exact_lexical_stateless_inventory() {
    let table = dreamvm::build_bif_table();

    assert_eq!(
        table.total_len(),
        table.inventory_len(),
        "the selected facade must not append a legacy or manual extension row",
    );

    let actual: Vec<_> = (0..table.inventory_len())
        .map(|index| {
            let entry = table
                .entry_view(BifRef::new(index as u32))
                .expect("every inventory index has an inspection row");
            assert_eq!(entry.capability, None);
            if entry.module == "jiffy" {
                assert_eq!(entry.native_impl, "dreamvm-bif-jiffy");
                assert_eq!(
                    entry.cost_metadata.authoring_surface,
                    NativeAuthoringSurface::DreamBif,
                    "selected Jiffy entries must come from the canonical lexical macro",
                );
            } else {
                assert_eq!(entry.native_impl, "dreamvm-persistent-term");
                assert_eq!(
                    entry.origin,
                    "dreamvm_persistent_term::dispatch::selected_runtime_intercept_required",
                );
                assert_eq!(
                    entry.cost_metadata.authoring_surface,
                    NativeAuthoringSurface::LegacyManual,
                    "the explicit runtime-intercept sentinel remains a lexical inventory exception, not a facade extension",
                );
            }
            (entry.module, entry.function, entry.arity)
        })
        .collect();

    assert_eq!(
        actual,
        [
            ("jiffy", "decode", 1),
            ("jiffy", "decode", 2),
            ("jiffy", "encode", 1),
            ("jiffy", "encode", 2),
            ("persistent_term", "erase", 1),
            ("persistent_term", "get", 0),
            ("persistent_term", "get", 1),
            ("persistent_term", "get", 2),
            ("persistent_term", "info", 0),
            ("persistent_term", "put", 2),
            ("persistent_term", "put_new", 2),
        ],
        "selected provider linkage or ownership changed",
    );
}

#[test]
fn selected_facade_omits_deliberate_legacy_only_anchors() {
    let table = dreamvm::build_bif_table();

    for (module, function, arity) in [
        ("zstd", "init_compress_nif", 0),
        ("asn1rt_nif", "decode_ber_tlv", 1),
        ("dreamvm_fiber", "boot_trap", 1),
    ] {
        assert_eq!(
            table.lookup(module, function, arity),
            None,
            "{module}:{function}/{arity} must not enter selected stateless dispatch",
        );
        assert_eq!(
            table.resolve_bif(&atom(module), &atom(function), arity),
            None,
            "{module}:{function}/{arity} must not enter the selected lowering surface",
        );
    }
}
