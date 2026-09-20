//! Final selected BIF composition retains every supported provider family.

#![cfg(feature = "term-heap-kernel-migration")]

use dreamvm_term::{BifRef, BifResolver};

fn atom(name: &str) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(name.as_bytes()).expect("fixture atom")
}

#[test]
fn final_selected_table_resolves_every_explicitly_anchored_provider_family() {
    let table = dreamvm::build_bif_table();

    assert_eq!(
        table.total_len(),
        table.inventory_len(),
        "the selected facade must not append legacy callback extensions",
    );

    for (family, module, function, arity) in [
        ("asn1-ber", "asn1rt_nif", "decode_ber_tlv", 1),
        ("asn1-per", "asn1rt_nif", "encode_per_complete", 1),
        ("erlang-arithmetic", "erlang", "+", 2),
        ("erlang-type-tests", "erlang", "is_pid", 1),
        ("file-ops", "file", "native_name_encoding", 0),
        ("file-positioned-io", "prim_file", "pread", 3),
        ("jiffy-encode", "jiffy", "encode", 1),
        ("jiffy-decode", "jiffy", "decode", 1),
        ("lists-construction", "lists", "reverse", 1),
        ("lists-search", "lists", "member", 2),
        ("lists-sequence", "lists", "seq", 2),
        ("persistent-term", "persistent_term", "get", 0),
        ("zstd-context", "zstd", "init_compress_nif", 0),
        ("zstd-frame", "zstd", "get_frame_header_nif", 1),
    ] {
        let bif = table
            .lookup(module, function, arity)
            .unwrap_or_else(|| panic!("{family} provider lost {module}:{function}/{arity}"));
        assert_eq!(
            table.resolve_bif(&atom(module), &atom(function), arity),
            Some(bif),
            "{family} lowering and dispatch discovery diverged",
        );
        assert!(
            table.entry_view(BifRef::new(bif.index())).is_some(),
            "{family} registration lacks an inspectable canonical row",
        );
    }

    let process_bif = table
        .resolve_bif(&atom("erlang"), &atom("self"), 0)
        .expect("the anchored selected process registry resolves erlang:self/0");
    assert!(
        table.process_bif_index(process_bif).is_some(),
        "the process resolver must name a real selected process-table slot",
    );
}

#[test]
fn selected_table_omits_the_retired_fiber_callback_surface() {
    let table = dreamvm::build_bif_table();
    assert_eq!(table.lookup("dreamvm_fiber", "boot_trap", 1), None);
    assert_eq!(
        table.resolve_bif(&atom("dreamvm_fiber"), &atom("boot_trap"), 1),
        None,
    );
}
