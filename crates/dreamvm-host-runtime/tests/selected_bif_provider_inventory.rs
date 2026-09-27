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
        ("erlang-abs", "erlang", "abs", 1),
        ("erlang-and", "erlang", "and", 2),
        ("erlang-bitwise", "erlang", "band", 2),
        ("erlang-bnot", "erlang", "bnot", 1),
        ("erlang-bor", "erlang", "bor", 2),
        ("erlang-bsl", "erlang", "bsl", 2),
        ("erlang-bsr", "erlang", "bsr", 2),
        ("erlang-bxor", "erlang", "bxor", 2),
        ("erlang-bit-size", "erlang", "bit_size", 1),
        ("erlang-binary-part-2", "erlang", "binary_part", 2),
        ("erlang-binary-part-3", "erlang", "binary_part", 3),
        ("binary-part-2", "binary", "part", 2),
        ("binary-part-3", "binary", "part", 3),
        ("erlang-byte-size", "erlang", "byte_size", 1),
        ("erlang-div", "erlang", "div", 2),
        ("erlang-element", "erlang", "element", 2),
        ("erlang-float", "erlang", "float", 1),
        ("erlang-floor", "erlang", "floor", 1),
        ("erlang-hd", "erlang", "hd", 1),
        ("erlang-tl", "erlang", "tl", 1),
        ("erlang-is-atom", "erlang", "is_atom", 1),
        ("erlang-is-binary", "erlang", "is_binary", 1),
        ("erlang-is-boolean", "erlang", "is_boolean", 1),
        ("erlang-is-function-arity", "erlang", "is_function", 2),
        ("erlang-is-integer", "erlang", "is_integer", 1),
        ("erlang-is-integer-range", "erlang", "is_integer", 3),
        ("erlang-is-list", "erlang", "is_list", 1),
        ("erlang-is-number", "erlang", "is_number", 1),
        ("erlang-is-tuple", "erlang", "is_tuple", 1),
        ("erlang-is-map-key", "erlang", "is_map_key", 2),
        ("erlang-is-record-2", "erlang", "is_record", 2),
        ("erlang-is-record-3", "erlang", "is_record", 3),
        ("erlang-map-get", "erlang", "map_get", 2),
        ("erlang-map-size", "erlang", "map_size", 1),
        ("erlang-not", "erlang", "not", 1),
        ("erlang-or", "erlang", "or", 2),
        ("erlang-rem", "erlang", "rem", 2),
        ("erlang-round", "erlang", "round", 1),
        ("erlang-trunc", "erlang", "trunc", 1),
        ("erlang-tuple-size", "erlang", "tuple_size", 1),
        ("erlang-unary-minus", "erlang", "-", 1),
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

    assert_eq!(
        table.lookup("erlang", "node", 1),
        None,
        "process-qualified node/1 must not publish a stateless dispatch row",
    );
    let node_one = table
        .resolve_bif(&atom("erlang"), &atom("node"), 1)
        .expect("Bif1 lowering resolves the selected node/1 sentinel");
    assert!(
        table.process_bif_index(node_one).is_some(),
        "the node/1 Bif1 sentinel must name a real selected process-table slot",
    );

    assert_eq!(
        table.lookup("erlang", "list_to_atom", 1),
        None,
        "process-qualified list_to_atom/1 must not publish a stateless dispatch row",
    );
    let list_to_atom = table
        .resolve_bif(&atom("erlang"), &atom("list_to_atom"), 1)
        .expect("GcBif1 lowering resolves the selected list_to_atom/1 sentinel");
    assert!(
        table.process_bif_index(list_to_atom).is_some(),
        "the list_to_atom/1 sentinel must name a real selected process-table slot",
    );
}

#[test]
fn selected_abs_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let abs = table
        .lookup("erlang", "abs", 1)
        .expect("selected erlang:abs/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("abs"), 1),
        Some(abs),
    );
    let entry = table
        .entry_view(BifRef::new(abs.index()))
        .expect("inspect selected erlang:abs/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_float_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let float = table
        .lookup("erlang", "float", 1)
        .expect("selected erlang:float/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("float"), 1),
        Some(float),
    );
    let entry = table
        .entry_view(BifRef::new(float.index()))
        .expect("inspect selected erlang:float/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_floor_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let floor = table
        .lookup("erlang", "floor", 1)
        .expect("selected erlang:floor/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("floor"), 1),
        Some(floor),
    );
    let entry = table
        .entry_view(BifRef::new(floor.index()))
        .expect("inspect selected erlang:floor/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_trunc_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let trunc = table
        .lookup("erlang", "trunc", 1)
        .expect("selected erlang:trunc/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("trunc"), 1),
        Some(trunc),
    );
    let entry = table
        .entry_view(BifRef::new(trunc.index()))
        .expect("inspect selected erlang:trunc/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_round_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let round = table
        .lookup("erlang", "round", 1)
        .expect("selected erlang:round/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("round"), 1),
        Some(round),
    );
    let entry = table
        .entry_view(BifRef::new(round.index()))
        .expect("inspect selected erlang:round/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_hd_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let hd = table
        .lookup("erlang", "hd", 1)
        .expect("selected erlang:hd/1 provider");
    assert_eq!(table.resolve_bif(&atom("erlang"), &atom("hd"), 1), Some(hd),);
    let entry = table
        .entry_view(BifRef::new(hd.index()))
        .expect("inspect selected erlang:hd/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_tl_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let tl = table
        .lookup("erlang", "tl", 1)
        .expect("selected erlang:tl/1 provider");
    assert_eq!(table.resolve_bif(&atom("erlang"), &atom("tl"), 1), Some(tl),);
    let entry = table
        .entry_view(BifRef::new(tl.index()))
        .expect("inspect selected erlang:tl/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_tuple_size_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let tuple_size = table
        .lookup("erlang", "tuple_size", 1)
        .expect("selected erlang:tuple_size/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("tuple_size"), 1),
        Some(tuple_size),
    );
    let entry = table
        .entry_view(BifRef::new(tuple_size.index()))
        .expect("inspect selected erlang:tuple_size/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_not_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let not = table
        .lookup("erlang", "not", 1)
        .expect("selected erlang:not/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("not"), 1),
        Some(not),
    );
    let entry = table
        .entry_view(BifRef::new(not.index()))
        .expect("inspect selected erlang:not/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_and_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let and = table
        .lookup("erlang", "and", 2)
        .expect("selected erlang:and/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("and"), 2),
        Some(and),
    );
    let entry = table
        .entry_view(BifRef::new(and.index()))
        .expect("inspect selected erlang:and/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_or_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let or = table
        .lookup("erlang", "or", 2)
        .expect("selected erlang:or/2 provider");
    assert_eq!(table.resolve_bif(&atom("erlang"), &atom("or"), 2), Some(or),);
    let entry = table
        .entry_view(BifRef::new(or.index()))
        .expect("inspect selected erlang:or/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_integer_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_integer = table
        .lookup("erlang", "is_integer", 1)
        .expect("selected erlang:is_integer/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_integer"), 1),
        Some(is_integer),
    );
    let entry = table
        .entry_view(BifRef::new(is_integer.index()))
        .expect("inspect selected erlang:is_integer/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_number_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_number = table
        .lookup("erlang", "is_number", 1)
        .expect("selected erlang:is_number/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_number"), 1),
        Some(is_number),
    );
    let entry = table
        .entry_view(BifRef::new(is_number.index()))
        .expect("inspect selected erlang:is_number/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_tuple_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_tuple = table
        .lookup("erlang", "is_tuple", 1)
        .expect("selected erlang:is_tuple/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_tuple"), 1),
        Some(is_tuple),
    );
    let entry = table
        .entry_view(BifRef::new(is_tuple.index()))
        .expect("inspect selected erlang:is_tuple/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_list_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_list = table
        .lookup("erlang", "is_list", 1)
        .expect("selected erlang:is_list/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_list"), 1),
        Some(is_list),
    );
    let entry = table
        .entry_view(BifRef::new(is_list.index()))
        .expect("inspect selected erlang:is_list/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_record_two_and_three_are_public_stateless_cost_one_providers() {
    let table = dreamvm::build_bif_table();
    let mut providers = Vec::new();
    for arity in [2, 3] {
        let bif = table
            .lookup("erlang", "is_record", arity)
            .unwrap_or_else(|| panic!("selected erlang:is_record/{arity} provider"));
        assert_eq!(
            table.resolve_bif(&atom("erlang"), &atom("is_record"), arity),
            Some(bif),
        );
        let entry = table
            .entry_view(BifRef::new(bif.index()))
            .unwrap_or_else(|| panic!("inspect selected erlang:is_record/{arity} registration"));
        assert_eq!(entry.cost_model.constant(), Some(1));
        assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
        providers.push(bif);
    }
    providers.sort_unstable_by_key(|bif| bif.index());
    providers.dedup();
    assert_eq!(
        providers.len(),
        2,
        "the two public is_record MFAs must remain distinct",
    );
}

#[test]
fn selected_is_binary_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_binary = table
        .lookup("erlang", "is_binary", 1)
        .expect("selected erlang:is_binary/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_binary"), 1),
        Some(is_binary),
    );
    let entry = table
        .entry_view(BifRef::new(is_binary.index()))
        .expect("inspect selected erlang:is_binary/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_bit_size_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let bit_size = table
        .lookup("erlang", "bit_size", 1)
        .expect("selected erlang:bit_size/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("bit_size"), 1),
        Some(bit_size),
    );
    let entry = table
        .entry_view(BifRef::new(bit_size.index()))
        .expect("inspect selected erlang:bit_size/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_binary_part_four_mfas_are_public_stateless_cost_one_providers() {
    let table = dreamvm::build_bif_table();
    let mut providers = Vec::new();
    for (module, function, arity) in [
        ("erlang", "binary_part", 2),
        ("erlang", "binary_part", 3),
        ("binary", "part", 2),
        ("binary", "part", 3),
    ] {
        let bif = table
            .lookup(module, function, arity)
            .unwrap_or_else(|| panic!("selected {module}:{function}/{arity} provider"));
        assert_eq!(
            table.resolve_bif(&atom(module), &atom(function), arity),
            Some(bif),
        );
        let entry = table
            .entry_view(BifRef::new(bif.index()))
            .unwrap_or_else(|| panic!("inspect selected {module}:{function}/{arity} registration"));
        assert_eq!(entry.cost_model.constant(), Some(1));
        assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
        providers.push(bif);
    }
    providers.sort_unstable_by_key(|bif| bif.index());
    providers.dedup();
    assert_eq!(
        providers.len(),
        4,
        "the four public MFAs must remain distinct"
    );
}

#[test]
fn selected_is_function_arity_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_function = table
        .lookup("erlang", "is_function", 2)
        .expect("selected erlang:is_function/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_function"), 2),
        Some(is_function),
    );
    let entry = table
        .entry_view(BifRef::new(is_function.index()))
        .expect("inspect selected erlang:is_function/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_integer_range_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let is_integer = table
        .lookup("erlang", "is_integer", 3)
        .expect("selected erlang:is_integer/3 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_integer"), 3),
        Some(is_integer),
    );
    let entry = table
        .entry_view(BifRef::new(is_integer.index()))
        .expect("inspect selected erlang:is_integer/3 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_atom_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_atom = table
        .lookup("erlang", "is_atom", 1)
        .expect("selected erlang:is_atom/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_atom"), 1),
        Some(is_atom),
    );
    let entry = table
        .entry_view(BifRef::new(is_atom.index()))
        .expect("inspect selected erlang:is_atom/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_boolean_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_boolean = table
        .lookup("erlang", "is_boolean", 1)
        .expect("selected erlang:is_boolean/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_boolean"), 1),
        Some(is_boolean),
    );
    let entry = table
        .entry_view(BifRef::new(is_boolean.index()))
        .expect("inspect selected erlang:is_boolean/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_unary_minus_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let neg = table
        .lookup("erlang", "-", 1)
        .expect("selected erlang:'-'/1 provider");
    assert_eq!(table.resolve_bif(&atom("erlang"), &atom("-"), 1), Some(neg),);
    let entry = table
        .entry_view(BifRef::new(neg.index()))
        .expect("inspect selected erlang:'-'/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_bnot_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let bnot = table
        .lookup("erlang", "bnot", 1)
        .expect("selected erlang:bnot/1 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("bnot"), 1),
        Some(bnot),
    );
    let entry = table
        .entry_view(BifRef::new(bnot.index()))
        .expect("inspect selected erlang:bnot/1 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_band_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let band = table
        .lookup("erlang", "band", 2)
        .expect("selected erlang:band/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("band"), 2),
        Some(band),
    );
    let entry = table
        .entry_view(BifRef::new(band.index()))
        .expect("inspect selected erlang:band/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_bor_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let bor = table
        .lookup("erlang", "bor", 2)
        .expect("selected erlang:bor/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("bor"), 2),
        Some(bor),
    );
    let entry = table
        .entry_view(BifRef::new(bor.index()))
        .expect("inspect selected erlang:bor/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_bsl_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let bsl = table
        .lookup("erlang", "bsl", 2)
        .expect("selected erlang:bsl/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("bsl"), 2),
        Some(bsl),
    );
    let entry = table
        .entry_view(BifRef::new(bsl.index()))
        .expect("inspect selected erlang:bsl/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_bsr_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let bsr = table
        .lookup("erlang", "bsr", 2)
        .expect("selected erlang:bsr/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("bsr"), 2),
        Some(bsr),
    );
    let entry = table
        .entry_view(BifRef::new(bsr.index()))
        .expect("inspect selected erlang:bsr/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_bxor_is_public_stateless_base_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let bxor = table
        .lookup("erlang", "bxor", 2)
        .expect("selected erlang:bxor/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("bxor"), 2),
        Some(bxor),
    );
    let entry = table
        .entry_view(BifRef::new(bxor.index()))
        .expect("inspect selected erlang:bxor/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_div_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let div = table
        .lookup("erlang", "div", 2)
        .expect("selected erlang:div/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("div"), 2),
        Some(div),
    );
    let entry = table
        .entry_view(BifRef::new(div.index()))
        .expect("inspect selected erlang:div/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_rem_is_public_stateless_cost_two_provider() {
    let table = dreamvm::build_bif_table();
    let rem = table
        .lookup("erlang", "rem", 2)
        .expect("selected erlang:rem/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("rem"), 2),
        Some(rem),
    );
    let entry = table
        .entry_view(BifRef::new(rem.index()))
        .expect("inspect selected erlang:rem/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(2));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_is_map_key_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let is_map_key = table
        .lookup("erlang", "is_map_key", 2)
        .expect("selected erlang:is_map_key/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("is_map_key"), 2),
        Some(is_map_key),
    );
    let entry = table
        .entry_view(BifRef::new(is_map_key.index()))
        .expect("inspect selected erlang:is_map_key/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
}

#[test]
fn selected_map_get_is_public_stateless_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    let map_get = table
        .lookup("erlang", "map_get", 2)
        .expect("selected erlang:map_get/2 provider");
    assert_eq!(
        table.resolve_bif(&atom("erlang"), &atom("map_get"), 2),
        Some(map_get),
    );
    let entry = table
        .entry_view(BifRef::new(map_get.index()))
        .expect("inspect selected erlang:map_get/2 registration");
    assert_eq!(entry.cost_model.constant(), Some(1));
    assert_eq!(entry.visibility, dreamvm_error::BifVisibility::Public);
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

#[test]
fn selected_node_one_is_process_qualified_bif1_provider() {
    let table = dreamvm::build_bif_table();
    assert_eq!(table.lookup("erlang", "node", 1), None);

    let sentinel = table
        .resolve_bif(&atom("erlang"), &atom("node"), 1)
        .expect("Bif1 lowering resolves erlang:node/1");
    assert!(table.process_bif_index(sentinel).is_some());
    assert!(
        table
            .resolve_process_bif_index(&atom("erlang"), &atom("node"), 1)
            .is_some(),
        "the selected process registry owns erlang:node/1",
    );
}

#[test]
fn selected_list_to_atom_is_public_process_qualified_cost_one_provider() {
    let table = dreamvm::build_bif_table();
    assert_eq!(table.lookup("erlang", "list_to_atom", 1), None);

    let sentinel = table
        .resolve_bif(&atom("erlang"), &atom("list_to_atom"), 1)
        .expect("GcBif1 lowering resolves erlang:list_to_atom/1");
    let slot = table
        .process_bif_index(sentinel)
        .expect("selected list_to_atom/1 names a process slot");
    assert_eq!(
        table.resolve_process_bif_index(&atom("erlang"), &atom("list_to_atom"), 1),
        Some(u32::try_from(slot).expect("process slot fits the resolver index")),
    );

    let process_table = dreamvm_bif_erlang::ProcessBifTable::new();
    let entry = process_table
        .entry_view(slot)
        .expect("inspect selected list_to_atom/1 process registration");
    assert_eq!(
        (entry.module, entry.function, entry.arity),
        ("erlang", "list_to_atom", 1)
    );
    assert_eq!(entry.selected_cost_model.constant(), Some(1));
    assert_eq!(entry.pole, dreamvm_error::BifCostPole::Process);
}

#[test]
fn selected_crypto_streaming_nifs_are_private_intercepts() {
    let table = dreamvm::build_bif_table();
    let module = atom("crypto");

    for (public, private, arity) in [
        ("hash_init", "hash_init_nif", 1),
        ("hash_update", "hash_update_nif", 2),
        ("hash_final", "hash_final_nif", 1),
        ("hash_final_xof", "hash_final_xof_nif", 2),
    ] {
        assert_eq!(table.lookup("crypto", public, arity), None);
        assert_eq!(table.resolve_bif(&module, &atom(public), arity), None);
        assert_eq!(
            table.resolve_static_bif(&module, &atom(public), arity),
            None
        );

        assert_eq!(table.lookup("crypto", private, arity), None);
        assert_eq!(table.resolve_bif(&module, &atom(private), arity), None);
        assert_eq!(
            table.resolve_static_bif(&module, &atom(private), arity),
            None
        );
        let intercepted = table
            .resolve_nif_intercept(&module, &atom(private), arity)
            .unwrap_or_else(|| panic!("crypto:{private}/{arity} private NIF stub must bind"));
        assert_eq!(
            table
                .entry_view(BifRef::new(intercepted.index()))
                .expect("private crypto registration has an inspectable row")
                .visibility,
            dreamvm_error::BifVisibility::PrivateNif,
        );
    }
}
