//! Encoding coverage for module inspection and atomic loading calls.

use erly_code::{
    AtomicLoadItem, DocSource, encode_atomic_load_call, encode_clash_call, encode_get_chunk_call,
    encode_get_debug_info_call, encode_get_doc_call, encode_get_doc_with_sources_call,
    encode_get_object_code_call, encode_modified_modules_call, encode_module_md5_call,
};
use erly_etf::Term;
use erly_symbols::Atom;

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
            Term::Integer(value) => char::from_u32(*value as u32).unwrap(),
            other => panic!("expected charlist integer, got {other:?}"),
        })
        .collect()
}

#[test]
fn object_code_and_debug_info_encode_module_atoms() {
    for envelope in [
        encode_get_object_code_call(&Atom::known("lists")),
        encode_get_debug_info_call(&Atom::known("lists")),
    ] {
        assert_eq!(envelope.module.as_str(), "code");
        assert!(matches!(&args(&envelope.args)[0], Term::Atom(atom) if atom.as_str() == "lists"));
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
    let items = args(&args(&envelope.args)[0]);
    assert!(matches!(&items[0], Term::Atom(atom) if atom.as_str() == "lists"));
    let Term::Tuple(fields) = &items[1] else {
        panic!("expected binary load tuple");
    };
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
    assert_eq!(envelope.function.as_str(), "get_doc");
    assert_eq!(envelope.label, "code:get_doc/1");
    assert_eq!(args(&envelope.args).len(), 1);
}

#[test]
fn get_doc_sources_map_preserves_requested_order() {
    let envelope = encode_get_doc_with_sources_call(
        &Atom::known("code"),
        &[DocSource::DebugInfo, DocSource::Eep48],
    );
    let outer = args(&envelope.args);
    let Term::Map(pairs) = &outer[1] else {
        panic!("expected options map");
    };
    assert_eq!(pairs.len(), 1);
    assert!(matches!(&pairs[0].0, Term::Atom(atom) if atom.as_str() == "sources"));
    let sources = args(&pairs[0].1);
    assert!(matches!(&sources[0], Term::Atom(atom) if atom.as_str() == "debug_info"));
    assert!(matches!(&sources[1], Term::Atom(atom) if atom.as_str() == "eep48"));
}

#[test]
fn get_doc_empty_sources_encodes_empty_list_in_map() {
    let envelope = encode_get_doc_with_sources_call(&Atom::known("code"), &[]);
    let Term::Map(pairs) = &args(&envelope.args)[1] else {
        panic!("expected options map");
    };
    assert_eq!(pairs[0].1, Term::Nil);
}

#[test]
fn zero_arity_inspection_calls_have_nil_args() {
    for envelope in [encode_clash_call(), encode_modified_modules_call()] {
        assert_eq!(envelope.module.as_str(), "code");
        assert_eq!(envelope.args, Term::Nil);
    }
}

#[test]
fn module_md5_encodes_beam_binary() {
    let envelope = encode_module_md5_call(&[70, 79, 82, 49]);
    assert_eq!(envelope.function.as_str(), "module_md5");
    assert_eq!(args(&envelope.args)[0], Term::Binary(vec![70, 79, 82, 49]));
}

#[test]
fn get_chunk_encodes_binary_and_chunk_charlist() {
    let envelope = encode_get_chunk_call(&[70, 79, 82, 49], "Atom");
    assert_eq!(envelope.function.as_str(), "get_chunk");
    let encoded = args(&envelope.args);
    assert_eq!(encoded[0], Term::Binary(vec![70, 79, 82, 49]));
    assert_eq!(charlist(&encoded[1]), "Atom");
}
