use erly_dist::{Connection, DFlags};
use erly_etf::Term;
use erly_inspect::code::{
    AtomicLoadItem, DocSource, encode_atomic_load_call, encode_clash_call, encode_get_chunk_call,
    encode_get_debug_info_call, encode_get_doc_call, encode_get_doc_with_sources_call,
    encode_get_object_code_call, encode_modified_modules_call, encode_module_md5_call,
    encode_where_is_file_call,
};
use erly_symbols::Atom;

use dreamvm_test_support::otp_harness::mock::mock_rpc;

fn args(term: &Term) -> &[Term] {
    match term {
        Term::Nil => &[],
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        other => panic!("expected proper argument list, got {other:?}"),
    }
}

fn charlist(term: &Term) -> String {
    args(term)
        .iter()
        .map(|term| match term {
            Term::SmallInteger(value) => char::from_u32(*value as u32).unwrap(),
            Term::Integer(value) => char::from_u32(*value as u32).unwrap(),
            other => panic!("expected charlist integer, got {other:?}"),
        })
        .collect()
}

#[test]
fn object_code_and_debug_info_encode_module_atoms() {
    for (envelope, function) in [
        (
            encode_get_object_code_call(&Atom::known("lists")),
            "get_object_code",
        ),
        (
            encode_get_debug_info_call(&Atom::known("lists")),
            "get_debug_info",
        ),
    ] {
        assert_eq!(envelope.module.as_str(), "code");
        assert_eq!(envelope.function.as_str(), function);
        let envelope_args = args(&envelope.args);
        assert_eq!(envelope_args.len(), 1);
        assert!(matches!(&envelope_args[0], Term::Atom(atom) if atom.as_str() == "lists"));
    }
}

#[test]
fn atomic_load_encodes_module_and_binary_items_in_order() {
    let envelope = encode_atomic_load_call(&[
        AtomicLoadItem::Module(Atom::known("lists")),
        AtomicLoadItem::Binary {
            module: Atom::known("sample"),
            filename: "sample.beam".to_owned(),
            binary: vec![1, 2, 3],
        },
    ]);
    assert_eq!(envelope.function.as_str(), "atomic_load");
    assert_eq!(envelope.module.as_str(), "code");
    let outer = args(&envelope.args);
    assert_eq!(outer.len(), 1, "atomic_load/1 takes 1 arg");
    let items = args(&outer[0]);
    assert_eq!(items.len(), 2, "two requested items");
    assert!(matches!(&items[0], Term::Atom(atom) if atom.as_str() == "lists"));
    let Term::Tuple(fields) = &items[1] else {
        panic!("expected binary load tuple");
    };
    assert_eq!(fields.len(), 3, "{{module, filename, binary}} tuple");
    assert!(matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "sample"));
    assert_eq!(charlist(&fields[1]), "sample.beam");
    assert_eq!(fields[2], Term::Binary(vec![1, 2, 3]));
}

#[test]
fn atomic_load_empty_input_encodes_an_empty_inner_list() {
    let envelope = encode_atomic_load_call(&[]);
    assert_eq!(args(&envelope.args), &[Term::Nil]);
}

#[test]
fn get_doc_default_uses_arity_one() {
    let envelope = encode_get_doc_call(&Atom::known("code"));
    assert_eq!(envelope.module.as_str(), "code");
    assert_eq!(envelope.function.as_str(), "get_doc");
    assert_eq!(envelope.label, "code:get_doc/1");
    assert_eq!(args(&envelope.args), &[Term::Atom(Atom::known("code"))]);
}

#[test]
fn get_doc_sources_map_preserves_requested_order() {
    let envelope = encode_get_doc_with_sources_call(
        &Atom::known("code"),
        &[DocSource::DebugInfo, DocSource::Eep48],
    );
    let outer = args(&envelope.args);
    assert_eq!(outer.len(), 2, "get_doc/2 takes module and options map");
    assert!(matches!(&outer[0], Term::Atom(atom) if atom.as_str() == "code"));
    let Term::Map(pairs) = &outer[1] else {
        panic!("expected options map");
    };
    assert_eq!(pairs.len(), 1);
    assert!(matches!(&pairs[0].0, Term::Atom(atom) if atom.as_str() == "sources"));
    let sources = args(&pairs[0].1);
    assert_eq!(sources.len(), 2, "both requested sources");
    assert!(matches!(&sources[0], Term::Atom(atom) if atom.as_str() == "debug_info"));
    assert!(matches!(&sources[1], Term::Atom(atom) if atom.as_str() == "eep48"));
}

#[test]
fn get_doc_empty_sources_encodes_empty_list_in_map() {
    let envelope = encode_get_doc_with_sources_call(&Atom::known("code"), &[]);
    let outer = args(&envelope.args);
    assert_eq!(outer.len(), 2);
    let Term::Map(pairs) = &outer[1] else {
        panic!("expected options map");
    };
    assert_eq!(
        pairs,
        &[(Term::Atom(Atom::known("sources")), Term::Nil)],
        "single {{sources, []}} entry"
    );
}

#[test]
fn zero_arity_inspection_calls_have_nil_args() {
    for (envelope, function, label) in [
        (encode_clash_call(), "clash", "code:clash"),
        (
            encode_modified_modules_call(),
            "modified_modules",
            "code:modified_modules",
        ),
    ] {
        assert_eq!(envelope.module.as_str(), "code");
        assert_eq!(envelope.function.as_str(), function);
        assert_eq!(envelope.label, label);
        assert_eq!(envelope.args, Term::Nil);
    }
}

#[test]
fn module_md5_encodes_beam_binary() {
    let envelope = encode_module_md5_call(&[70, 79, 82, 49]);
    assert_eq!(envelope.module.as_str(), "code");
    assert_eq!(envelope.function.as_str(), "module_md5");
    assert_eq!(
        args(&envelope.args),
        &[Term::Binary(vec![70, 79, 82, 49])],
        "module_md5/1 takes exactly one argument"
    );
}

#[test]
fn get_chunk_encodes_binary_and_chunk_charlist() {
    let envelope = encode_get_chunk_call(&[70, 79, 82, 49], "Atom");
    assert_eq!(envelope.module.as_str(), "code");
    assert_eq!(envelope.function.as_str(), "get_chunk");
    let encoded = args(&envelope.args);
    assert_eq!(encoded.len(), 2, "get_chunk/2 takes exactly 2 args");
    assert_eq!(encoded[0], Term::Binary(vec![70, 79, 82, 49]));
    assert_eq!(charlist(&encoded[1]), "Atom");
}

/// Byte-valued path charlists ride in OTP's compact `STRING_EXT` ETF
/// encoding (what the pinned OTP emits for byte lists); a scalar beyond
/// one byte keeps a full integer element. Pinned against independent
/// expected bytes, and through the atom-cache distribution-header writer
/// via `Connection::send`, so a wrong boundary or scalar cannot pass.
#[test]
fn path_charlists_use_compact_string_ext_for_byte_values() {
    // U+00FF is the last scalar that fits a byte: STRING_EXT carrying
    // the raw byte 0xFF.
    let envelope = encode_where_is_file_call("/tmp/\u{00ff}");
    let Term::List { elements, .. } = &envelope.args else {
        panic!("expected argument list");
    };
    let string_ext = [131, 107, 0, 6, 47, 116, 109, 112, 47, 255];
    assert_eq!(
        erly_etf::encode_with_prefix(&elements[0]),
        string_ext,
        "byte charlist must be STRING_EXT with the pinned byte values"
    );
    assert_eq!(
        erly_etf::decode_with_prefix(&string_ext).unwrap(),
        elements[0]
    );

    // U+0100 is the first wide scalar: LIST_EXT with one full INTEGER_EXT
    // element (tag 98) instead of a STRING_EXT byte.
    let envelope = encode_where_is_file_call("/tmp/\u{0100}");
    let Term::List { elements, .. } = &envelope.args else {
        panic!("expected argument list");
    };
    let list_ext = [
        131, 108, 0, 0, 0, 6, 97, 47, 97, 116, 97, 109, 97, 112, 97, 47, 98, 0, 0, 1, 0, 106,
    ];
    assert_eq!(
        erly_etf::encode_with_prefix(&elements[0]),
        list_ext,
        "wide-scalar charlist must be LIST_EXT with a full integer element"
    );
    assert_eq!(
        erly_etf::decode_with_prefix(&list_ext).unwrap(),
        elements[0]
    );

    // The same request through `Connection::send` with atom caching
    // enabled keeps both compact forms on the wire: the cached list
    // writer substitutes atoms with `ATOM_CACHE_REF` but leaves integer
    // lists alone, so each frame contains the charlist's ETF bytes
    // verbatim (the RPC envelope's group-leader pid follows the args).
    let mut rpc = mock_rpc();
    let mut conn = Connection::establish(DFlags::default(), 1, 2);
    assert!(
        conn.atom_cache_stats().is_some(),
        "atom cache must be active under default flags"
    );
    for (path, payload_bytes) in [
        (
            "/tmp/\u{00ff}",
            &[107u8, 0, 6, 47, 116, 109, 112, 47, 255][..],
        ),
        (
            "/tmp/\u{0100}",
            &[
                108, 0, 0, 0, 6, 97, 47, 97, 116, 97, 109, 97, 112, 97, 47, 98, 0, 0, 1, 0, 106,
            ][..],
        ),
    ] {
        let envelope = encode_where_is_file_call(path);
        let (_pending, message) = rpc.call(
            envelope.module.clone(),
            envelope.function.clone(),
            envelope.args.clone(),
        );
        let frame = conn.send(message).expect("encode succeeds");
        assert!(
            frame
                .windows(payload_bytes.len())
                .any(|window| window == payload_bytes),
            "atom-cache frame must keep the compact charlist encoding: frame {frame:?}, expected bytes {payload_bytes:?}"
        );
    }
}
