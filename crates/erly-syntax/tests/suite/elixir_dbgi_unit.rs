//! Unit tests for `erly_syntax::elixir_dbgi`.
//!
//! Covers the documented behavioural guarantees, per-shape decode,
//! per-error-variant negative tests, and forward-compatibility behaviour.

use std::str::FromStr;

use erly_etf::Term;
use erly_symbols::Atom;

use erly_syntax::elixir_dbgi::{DbgiError, parse_module, probe};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_str(s).unwrap())
}

fn u32_term(n: u32) -> Term {
    // The SmallInteger carrier is u8; a value outside it must fail the
    // fixture build loudly instead of silently wrapping.
    Term::SmallInteger(
        u8::try_from(n).expect("u32_term fixture value exceeds the SmallInteger carrier"),
    )
}

fn bigint_term(value: u8) -> Term {
    Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: vec![value],
    })
}

fn nil_term() -> Term {
    Term::Nil
}

fn list(items: Vec<Term>) -> Term {
    if items.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: items,
            tail: Box::new(Term::Nil),
        }
    }
}

fn tuple(items: Vec<Term>) -> Term {
    Term::Tuple(items)
}

fn map(pairs: Vec<(Term, Term)>) -> Term {
    Term::Map(pairs)
}

fn kv_pair(k: &str, v: Term) -> (Term, Term) {
    (atom(k), v)
}

// Build a minimal valid metadata map.
fn minimal_metadata(
    module_name: &str,
    definitions: Vec<Term>,
    attributes: Vec<Term>,
    struct_val: Term,
) -> Term {
    map(vec![
        kv_pair("module", atom(module_name)),
        kv_pair("definitions", list(definitions)),
        kv_pair("attributes", list(attributes)),
        kv_pair("struct", struct_val),
        kv_pair("compile_opts", nil_term()),
    ])
}

// Build a minimal valid clause term: {Meta, Args, Guards, Body}
fn simple_clause(line: u32) -> Term {
    tuple(vec![
        // Meta: [{line, N}]
        list(vec![tuple(vec![atom("line"), u32_term(line)])]),
        // Args: []
        nil_term(),
        // Guards: []
        nil_term(),
        // Body: :ok
        atom("ok"),
    ])
}

// Build a minimal definition entry: {{Name, Arity}, Kind, Meta, Clauses}
fn simple_def(name: &str, arity: u32, kind: &str, line: u32) -> Term {
    tuple(vec![
        tuple(vec![atom(name), u32_term(arity)]),
        atom(kind),
        list(vec![tuple(vec![atom("line"), u32_term(line)])]),
        list(vec![simple_clause(line)]),
    ])
}

// ---------------------------------------------------------------------------
// Behavioural guarantee 1: Closed DefinitionKind set
// ---------------------------------------------------------------------------

#[test]
fn unknown_definition_kind_returns_error() {
    let meta = minimal_metadata(
        "Elixir.Test",
        vec![tuple(vec![
            tuple(vec![atom("foo"), u32_term(0)]),
            atom("badkind"), // not a valid kind
            list(vec![tuple(vec![atom("line"), u32_term(1)])]),
            list(vec![simple_clause(1)]),
        ])],
        vec![],
        atom("nil"),
    );
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { reason, .. }) if reason.contains("kind")),
        "expected UnexpectedShape for unknown kind, got {result:?}"
    );
}

#[test]
fn duplicate_metadata_map_key_is_a_decode_error() {
    // A caller-owned Term reaches parse_module without the ETF decoder's
    // duplicate-key guard, so the admission boundary re-checks it: a
    // repeated key is a typed error rather than a silently-winning first
    // entry.
    let meta = Term::Map(vec![
        (atom("module"), atom("Elixir.Test")),
        (atom("definitions"), nil_term()),
        (atom("definitions"), nil_term()),
        (atom("attributes"), nil_term()),
        (atom("compile_opts"), nil_term()),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { reason, .. }) if reason == "duplicate map key"),
        "expected duplicate-key UnexpectedShape, got {result:?}"
    );
}

#[test]
fn duplicate_metadata_key_across_integer_carriers_is_a_decode_error() {
    // The ETF exact key order reads SmallInteger(1) and Integer(1) as the
    // same key even though derived Term equality distinguishes the wire
    // carriers, so this spelling is a duplicate too.
    let meta = Term::Map(vec![
        (atom("module"), atom("Elixir.Test")),
        (atom("definitions"), nil_term()),
        (Term::SmallInteger(1), nil_term()),
        (Term::Integer(1), nil_term()),
        (atom("attributes"), nil_term()),
        (atom("compile_opts"), nil_term()),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { reason, .. }) if reason == "duplicate map key"),
        "carrier-spelled duplicate key must be rejected, got {result:?}"
    );
}

#[test]
fn distinct_metadata_keys_across_carriers_are_not_flagged() {
    // The exact key order must not over-collapse: keys 1 and 2 (spelled
    // across carriers) are distinct, and the module parses.
    let meta = Term::Map(vec![
        (atom("module"), atom("Elixir.Test")),
        (atom("definitions"), nil_term()),
        (Term::SmallInteger(1), nil_term()),
        (Term::Integer(2), nil_term()),
        (atom("attributes"), nil_term()),
        (atom("compile_opts"), nil_term()),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        result.is_ok(),
        "distinct keys spelled across carriers must parse: {result:?}"
    );
}

#[test]
fn all_four_definition_kinds_decode_correctly() {
    for kind in ["def", "defp", "defmacro", "defmacrop"] {
        let meta = minimal_metadata(
            "Elixir.Test",
            vec![simple_def("foo", 0, kind, 1)],
            vec![],
            atom("nil"),
        );
        let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
        assert!(
            result.is_ok(),
            "parse_module failed for kind={kind}: {result:?}"
        );
        let dbgi = result.unwrap();
        assert_eq!(dbgi.definitions.len(), 1);
        assert_eq!(dbgi.definitions[0].kind as u8, {
            use erly_syntax::elixir_dbgi::DefinitionKind::*;
            match kind {
                "def" => Def as u8,
                "defp" => Defp as u8,
                "defmacro" => Defmacro as u8,
                "defmacrop" => Defmacrop as u8,
                _ => unreachable!(),
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Behavioural guarantee 2: Unknown version forward-compatibility
// ---------------------------------------------------------------------------

#[test]
fn unknown_version_returns_unknown_version_error() {
    let raw_meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(raw_meta.clone(), nil_term(), Atom::known("elixir_v2"));
    match result {
        Err(DbgiError::UnknownVersion { version, .. }) => {
            assert_eq!(version.as_str(), "elixir_v2");
        }
        other => panic!("expected UnknownVersion, got {other:?}"),
    }
}

#[test]
fn elixir_v1_succeeds() {
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(result.is_ok(), "elixir_v1 should succeed: {result:?}");
}

#[test]
fn completely_unknown_version_preserves_raw_payload() {
    let raw_meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    match parse_module(raw_meta, nil_term(), Atom::known("some_future_version")) {
        Err(DbgiError::UnknownVersion { version, raw }) => {
            assert_eq!(version.as_str(), "some_future_version");
            // raw is the metadata map; it should be a map term (boxed for size).
            assert!(matches!(*raw, Term::Map(_)), "raw payload should be a map");
        }
        other => panic!("expected UnknownVersion, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Behavioural guarantee 3: Module-mangled names verbatim
// ---------------------------------------------------------------------------

#[test]
fn module_name_is_verbatim_beam_atom() {
    let meta = minimal_metadata("Elixir.MyApp.Server", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.module.as_str(), "Elixir.MyApp.Server");
}

// ---------------------------------------------------------------------------
// Behavioural guarantee 4: Bodies as raw Term
// ---------------------------------------------------------------------------

#[test]
fn clause_body_is_raw_term() {
    let body_term = tuple(vec![atom("hello"), atom("world")]);
    let clause = tuple(vec![
        list(vec![tuple(vec![atom("line"), u32_term(5)])]),
        nil_term(),
        nil_term(),
        body_term.clone(),
    ]);
    let def_entry = tuple(vec![
        tuple(vec![atom("greet"), u32_term(1)]),
        atom("def"),
        list(vec![tuple(vec![atom("line"), u32_term(5)])]),
        list(vec![clause]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![def_entry], vec![], atom("nil"));
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.definitions.len(), 1);
    let def = &dbgi.definitions[0];
    assert_eq!(def.clauses.len(), 1);
    // Body is kept as-is.
    assert!(
        matches!(&def.clauses[0].body, Term::Tuple(elems) if elems.len() == 2),
        "body should be a 2-tuple"
    );
}

// ---------------------------------------------------------------------------
// probe() tests (ADR 0018)
// ---------------------------------------------------------------------------

#[test]
fn probe_true_for_map_with_definitions_key() {
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    assert!(probe(&meta), "probe should return true for Elixir Dbgi map");
}

#[test]
fn probe_false_for_non_map() {
    assert!(!probe(&nil_term()));
    assert!(!probe(&atom("elixir_v1")));
    assert!(!probe(&list(vec![atom("foo")])));
}

#[test]
fn probe_false_for_map_without_definitions_key() {
    let other_map = map(vec![
        kv_pair("module", atom("Elixir.Foo")),
        kv_pair("something_else", nil_term()),
    ]);
    assert!(!probe(&other_map));
}

// ---------------------------------------------------------------------------
// Error variant: MissingKey
// ---------------------------------------------------------------------------

#[test]
fn missing_module_key_returns_missing_key_error() {
    // Map without `:module` key.
    let meta = map(vec![
        kv_pair("definitions", nil_term()),
        kv_pair("attributes", nil_term()),
        kv_pair("struct", atom("nil")),
        kv_pair("compile_opts", nil_term()),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::MissingKey { key: "module" })),
        "expected MissingKey(module), got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Attribute decoding
// ---------------------------------------------------------------------------

#[test]
fn attributes_decoded_as_keyword_pairs() {
    let mut attrs = list(vec![
        // {vsn, "1.0"}
        tuple(vec![atom("vsn"), Term::Binary(b"1.0".to_vec())]),
        // {behaviour, some_behaviour}
        tuple(vec![atom("behaviour"), atom("gen_server")]),
    ]);
    let meta = minimal_metadata(
        "Elixir.Test",
        vec![],
        {
            // extract Vec<Term> from the list term
            if let Term::List { elements, .. } = &mut attrs {
                std::mem::take(elements)
            } else {
                vec![]
            }
        },
        atom("nil"),
    );
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.attributes.len(), 2);
    assert_eq!(dbgi.attributes[0].name.as_str(), "vsn");
    assert_eq!(dbgi.attributes[1].name.as_str(), "behaviour");
}

// ---------------------------------------------------------------------------
// Specs decoding from absform attribute forms
// ---------------------------------------------------------------------------

#[test]
fn spec_form_decoded_correctly() {
    // {attribute, 5, spec, {{foo, 1}, [exprs]}}
    let spec_form = tuple(vec![
        atom("attribute"),
        u32_term(5),
        atom("spec"),
        tuple(vec![
            tuple(vec![atom("foo"), u32_term(1)]),
            list(vec![atom("any")]),
        ]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![spec_form]), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.specs.len(), 1);
    assert_eq!(dbgi.specs[0].name.as_str(), "foo");
    assert_eq!(dbgi.specs[0].arity, 1);
    assert_eq!(dbgi.specs[0].line, 5);
}

#[test]
fn type_form_decoded_correctly() {
    // Public @type: {attribute, 3, type, {my_type, type_expr, []}}
    // paired with an export_type form to mark it as public.
    let type_form = tuple(vec![
        atom("attribute"),
        u32_term(3),
        atom("type"),
        tuple(vec![atom("my_type"), atom("integer"), nil_term()]),
    ]);
    // export_type list: [{my_type, 0}]
    let export_type_form = tuple(vec![
        atom("attribute"),
        u32_term(3),
        atom("export_type"),
        list(vec![tuple(vec![atom("my_type"), u32_term(0)])]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(
        meta,
        list(vec![type_form, export_type_form]),
        Atom::known("elixir_v1"),
    )
    .unwrap();
    assert_eq!(dbgi.types.len(), 1);
    assert_eq!(dbgi.types[0].name.as_str(), "my_type");
    assert_eq!(dbgi.types[0].arity, 0);
    assert_eq!(dbgi.types[0].line, 3);
    assert!(matches!(
        dbgi.types[0].visibility,
        erly_syntax::elixir_dbgi::TypeVisibility::Type
    ));
}

#[test]
fn type_form_preserves_declaration_order_vars() {
    // Public @type m(a, b) :: {b, a}: the absform payload is
    // {m, Body, [{var, _, a}, {var, _, b}]}. The decoder must preserve the
    // declaration-order var list verbatim -- including order and any phantom
    // names that never appear in the body.
    let var = |name: &str| tuple(vec![atom("var"), u32_term(0), atom(name)]);
    let type_form = tuple(vec![
        atom("attribute"),
        u32_term(7),
        atom("type"),
        tuple(vec![
            atom("m"),
            // body {b, a} -- usage order reversed from declaration order
            tuple(vec![
                atom("type"),
                u32_term(7),
                atom("tuple"),
                list(vec![var("b"), var("a")]),
            ]),
            list(vec![var("a"), var("b")]),
        ]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![type_form]), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.types.len(), 1);
    assert_eq!(dbgi.types[0].arity, 2);
    let vars: Vec<&str> = dbgi.types[0].vars.iter().map(|v| v.as_str()).collect();
    assert_eq!(
        vars,
        vec!["a", "b"],
        "declaration order, not body-usage order"
    );
}

#[test]
fn type_form_preserves_phantom_var() {
    // @type foo(_ignored) :: integer(): the phantom param never appears in
    // the body, but the absform's 3rd element still carries {var, _, _ignored}.
    let var = |name: &str| tuple(vec![atom("var"), u32_term(0), atom(name)]);
    let type_form = tuple(vec![
        atom("attribute"),
        u32_term(2),
        atom("type"),
        tuple(vec![
            atom("foo"),
            atom("integer"),
            list(vec![var("_ignored")]),
        ]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![type_form]), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.types.len(), 1);
    assert_eq!(dbgi.types[0].arity, 1);
    let vars: Vec<&str> = dbgi.types[0].vars.iter().map(|v| v.as_str()).collect();
    assert_eq!(vars, vec!["_ignored"]);
}

#[test]
fn opaque_form_preserves_declaration_order_vars() {
    let var = |name: &str| tuple(vec![atom("var"), u32_term(0), atom(name)]);
    let opaque_form = tuple(vec![
        atom("attribute"),
        u32_term(4),
        atom("opaque"),
        tuple(vec![
            atom("o"),
            atom("integer"),
            list(vec![var("k"), var("v")]),
        ]),
    ]);
    let export_type_form = tuple(vec![
        atom("attribute"),
        u32_term(4),
        atom("export_type"),
        list(vec![tuple(vec![atom("o"), u32_term(2)])]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(
        meta,
        list(vec![opaque_form, export_type_form]),
        Atom::known("elixir_v1"),
    )
    .unwrap();
    assert_eq!(dbgi.types.len(), 1);
    let vars: Vec<&str> = dbgi.types[0].vars.iter().map(|v| v.as_str()).collect();
    assert_eq!(vars, vec!["k", "v"]);
}

#[test]
fn typep_form_without_export_decoded_as_typep() {
    // Private @typep: {attribute, 5, type, {priv_type, ...}} with no export_type.
    let type_form = tuple(vec![
        atom("attribute"),
        u32_term(5),
        atom("type"),
        tuple(vec![atom("priv_type"), atom("integer"), nil_term()]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![type_form]), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.types.len(), 1);
    assert_eq!(dbgi.types[0].name.as_str(), "priv_type");
    assert!(matches!(
        dbgi.types[0].visibility,
        erly_syntax::elixir_dbgi::TypeVisibility::Typep
    ));
}

#[test]
fn callback_form_decoded_correctly() {
    // {attribute, 10, callback, {{do_something, 2}, [exprs]}}
    let cb_form = tuple(vec![
        atom("attribute"),
        u32_term(10),
        atom("callback"),
        tuple(vec![
            tuple(vec![atom("do_something"), u32_term(2)]),
            list(vec![atom("any")]),
        ]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![cb_form]), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.callbacks.len(), 1);
    assert_eq!(dbgi.callbacks[0].name.as_str(), "do_something");
    assert_eq!(dbgi.callbacks[0].arity, 2);
    assert_eq!(dbgi.callbacks[0].line, 10);
    assert!(!dbgi.callbacks[0].is_macro);
}

// ---------------------------------------------------------------------------
// Definition line and source_file extraction
// ---------------------------------------------------------------------------

#[test]
fn definition_line_extracted_from_meta() {
    let def = simple_def("run", 0, "def", 42);
    let meta = minimal_metadata("Elixir.Test", vec![def], vec![], atom("nil"));
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.definitions[0].line, Some(42));
}

#[test]
fn definition_with_no_definitions_list() {
    let meta = minimal_metadata("Elixir.Empty", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    assert!(dbgi.definitions.is_empty());
    assert_eq!(dbgi.module.as_str(), "Elixir.Empty");
}

// ---------------------------------------------------------------------------
// BLOCKER 2: fail-loud on known-kind malformed payloads
// ---------------------------------------------------------------------------

#[test]
fn malformed_spec_payload_returns_unexpected_shape() {
    // A :spec form whose payload is not the expected {{name,arity},exprs} tuple.
    let bad_spec = tuple(vec![
        atom("attribute"),
        u32_term(1),
        atom("spec"),
        atom("not_a_tuple"), // malformed
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad_spec]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "malformed spec payload should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn malformed_type_payload_returns_unexpected_shape() {
    // A :type form whose payload is not the expected {name,expr,vars} 3-tuple.
    let bad_type = tuple(vec![
        atom("attribute"),
        u32_term(2),
        atom("type"),
        atom("not_a_tuple"), // malformed
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad_type]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "malformed type payload should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn malformed_callback_payload_returns_unexpected_shape() {
    // A :callback form whose payload is not the expected {{name,arity},exprs} tuple.
    let bad_cb = tuple(vec![
        atom("attribute"),
        u32_term(3),
        atom("callback"),
        atom("not_a_tuple"), // malformed
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad_cb]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "malformed callback payload should return UnexpectedShape, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// BLOCKER 3: fail-loud on malformed required Line field
// ---------------------------------------------------------------------------

#[test]
fn malformed_absform_line_returns_unexpected_shape() {
    // A well-formed :spec kind but with a non-integer Line field.
    let bad_line_form = tuple(vec![
        atom("attribute"),
        atom("not_a_line"), // malformed required Line
        atom("spec"),
        tuple(vec![tuple(vec![atom("foo"), u32_term(0)]), nil_term()]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad_line_form]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { reason, .. }) if reason.contains("line")),
        "malformed absform line should return UnexpectedShape with 'line' in reason, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Fail-loud on malformed export_type / optional_callbacks payloads.
//
// These forms feed the public/private @type split and the optional-callback
// marking; silently dropping a malformed entry would mis-classify a public
// type as `typep` or leave an optional callback marked required. They must
// fail loud like the sibling spec/type/callback/line forms.
// ---------------------------------------------------------------------------

#[test]
fn export_type_non_list_payload_returns_unexpected_shape() {
    // Payload is an atom, not the expected [{name, arity}, ...] list.
    let bad = tuple(vec![
        atom("attribute"),
        u32_term(1),
        atom("export_type"),
        atom("not_a_list"),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "non-list export_type payload should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn export_type_bad_arity_returns_unexpected_shape() {
    // Entry has a non-integer arity.
    let bad = tuple(vec![
        atom("attribute"),
        u32_term(1),
        atom("export_type"),
        list(vec![tuple(vec![atom("my_type"), atom("not_an_arity")])]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "export_type entry with bad arity should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn export_type_improper_list_tail_returns_unexpected_shape() {
    // A list whose tail is not Nil (improper list).
    let improper = Term::List {
        elements: vec![tuple(vec![atom("my_type"), u32_term(0)])],
        tail: Box::new(atom("junk_tail")),
    };
    let bad = tuple(vec![
        atom("attribute"),
        u32_term(1),
        atom("export_type"),
        improper,
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "improper-tail export_type list should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn optional_callbacks_non_list_payload_returns_unexpected_shape() {
    let bad = tuple(vec![
        atom("attribute"),
        u32_term(1),
        atom("optional_callbacks"),
        atom("not_a_list"),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "non-list optional_callbacks payload should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn optional_callbacks_malformed_entry_returns_unexpected_shape() {
    // Entry is a 2-tuple but the name is not an atom.
    let bad = tuple(vec![
        atom("attribute"),
        u32_term(1),
        atom("optional_callbacks"),
        list(vec![tuple(vec![u32_term(7), u32_term(0)])]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let result = parse_module(meta, list(vec![bad]), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "malformed optional_callbacks entry should return UnexpectedShape, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// NIT 3: struct field missing :default key -> MissingKey
// ---------------------------------------------------------------------------

#[test]
fn struct_field_missing_default_returns_missing_key() {
    // A struct field descriptor map that is missing the :default key.
    let field_no_default = Term::Map(vec![
        (atom("field"), atom("myfield")),
        (atom("required"), atom("false")),
        // :default key is intentionally absent
    ]);
    let struct_val = list(vec![field_no_default]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], struct_val);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::MissingKey { key: "default" })),
        "missing :default key should return MissingKey(default), got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// NIT 4: is_macro derived from the MACRO- name prefix
// ---------------------------------------------------------------------------

#[test]
fn callback_with_macro_prefix_has_is_macro_true() {
    // @macrocallback is emitted by Elixir as a :callback absform with the
    // MACRO- macro-mangling prefix and arity+1; we surface name/arity verbatim
    // and set is_macro from the prefix.
    // {attribute, 15, callback, {{MACRO-transform, 2}, [exprs]}}
    let maccb_form = tuple(vec![
        atom("attribute"),
        u32_term(15),
        atom("callback"),
        tuple(vec![
            tuple(vec![atom("MACRO-transform"), u32_term(2)]),
            list(vec![atom("any")]),
        ]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![maccb_form]), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.callbacks.len(), 1);
    let cb = &dbgi.callbacks[0];
    // Name and arity surfaced verbatim -- no demangling at this tier.
    assert_eq!(cb.name.as_str(), "MACRO-transform");
    assert_eq!(cb.arity, 2);
    assert_eq!(cb.line, 15);
    assert!(
        cb.is_macro,
        "MACRO- prefixed callback should have is_macro = true"
    );
}

#[test]
fn callback_without_macro_prefix_has_is_macro_false() {
    // Regular @callback: name has no MACRO- prefix, is_macro must be false.
    let cb_form = tuple(vec![
        atom("attribute"),
        u32_term(7),
        atom("callback"),
        tuple(vec![tuple(vec![atom("handle"), u32_term(2)]), nil_term()]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![cb_form]), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.callbacks.len(), 1);
    assert!(
        !dbgi.callbacks[0].is_macro,
        "@callback should have is_macro = false"
    );
}

// ---------------------------------------------------------------------------
// Fix 2: extract_atom_from_pairs uses the actual key parameter in MissingKey
// ---------------------------------------------------------------------------

#[test]
fn struct_missing_field_key_reports_correct_key_name() {
    // A struct field descriptor map missing a required key must report
    // the key actually absent, via the key parameter. Exercising two
    // distinct omissions proves the reported key is not hard-coded.
    let field_no_field_key = Term::Map(vec![
        (atom("default"), atom("nil")),
        (atom("required"), atom("false")),
        // :field key is intentionally absent
    ]);
    let struct_val = list(vec![field_no_field_key]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], struct_val);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::MissingKey { key: "field" })),
        "missing :field key should report key='field', got {result:?}"
    );

    // Same descriptor shape, but omitting :default instead: the error
    // must name "default", which only the key parameter can produce.
    let field_no_default_key = Term::Map(vec![
        (atom("field"), atom("size")),
        (atom("required"), atom("false")),
        // :default key is intentionally absent
    ]);
    let struct_val = list(vec![field_no_default_key]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], struct_val);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::MissingKey { key: "default" })),
        "missing :default key should report key='default', got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Fix 3: meta_line returns None for generated code with no :line key
// ---------------------------------------------------------------------------

#[test]
fn definition_with_no_line_in_meta_has_none_line() {
    // A definition whose meta list carries no :line key.
    // Before Fix 3 this would produce line = 0 (sentinel). After Fix 3 it
    // produces line = None.
    let def_no_line = tuple(vec![
        tuple(vec![atom("generated"), u32_term(0)]),
        atom("def"),
        nil_term(), // empty meta -- no :line key
        list(vec![tuple(vec![
            nil_term(), // clause meta: also empty
            nil_term(),
            nil_term(),
            atom("ok"),
        ])]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![def_no_line], vec![], atom("nil"));
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.definitions.len(), 1);
    assert_eq!(
        dbgi.definitions[0].line, None,
        "definition with no :line key should have line = None"
    );
    assert_eq!(
        dbgi.definitions[0].clauses[0].line, None,
        "clause with no :line key should have line = None"
    );
}

// ---------------------------------------------------------------------------
// Fix 4: optional_callbacks cross-reference sets is_optional
// ---------------------------------------------------------------------------

#[test]
fn optional_callbacks_form_marks_callback_as_optional() {
    // Per elixir_erl.erl:484-487 Elixir emits:
    //   {attribute, Line, optional_callbacks, [{Name, Arity}, ...]}
    // alongside the :callback absforms. The cross-reference pass should set
    // Callback.is_optional = true for any callback whose {name, arity} appears
    // in an optional_callbacks form.
    let cb_form = tuple(vec![
        atom("attribute"),
        u32_term(5),
        atom("callback"),
        tuple(vec![tuple(vec![atom("handle"), u32_term(2)]), nil_term()]),
    ]);
    let optional_form = tuple(vec![
        atom("attribute"),
        u32_term(6),
        atom("optional_callbacks"),
        list(vec![tuple(vec![atom("handle"), u32_term(2)])]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(
        meta,
        list(vec![cb_form, optional_form]),
        Atom::known("elixir_v1"),
    )
    .unwrap();
    assert_eq!(dbgi.callbacks.len(), 1);
    let cb = &dbgi.callbacks[0];
    assert_eq!(cb.name.as_str(), "handle");
    assert!(
        cb.is_optional,
        "callback listed in optional_callbacks should have is_optional = true"
    );
}

#[test]
fn callback_not_in_optional_callbacks_has_is_optional_false() {
    // A callback whose {name, arity} does NOT appear in any optional_callbacks
    // form should have is_optional = false.
    let cb_form = tuple(vec![
        atom("attribute"),
        u32_term(5),
        atom("callback"),
        tuple(vec![
            tuple(vec![atom("required_cb"), u32_term(1)]),
            nil_term(),
        ]),
    ]);
    // optional_callbacks names a different callback: no overlap.
    let optional_form = tuple(vec![
        atom("attribute"),
        u32_term(6),
        atom("optional_callbacks"),
        list(vec![tuple(vec![atom("other_cb"), u32_term(1)])]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(
        meta,
        list(vec![cb_form, optional_form]),
        Atom::known("elixir_v1"),
    )
    .unwrap();
    assert_eq!(dbgi.callbacks.len(), 1);
    let cb = &dbgi.callbacks[0];
    assert!(
        !cb.is_optional,
        "callback not in optional_callbacks should have is_optional = false"
    );
}

#[test]
fn no_optional_callbacks_form_leaves_all_callbacks_non_optional() {
    // When there are no optional_callbacks forms at all, every callback has
    // is_optional = false.
    let cb_form = tuple(vec![
        atom("attribute"),
        u32_term(3),
        atom("callback"),
        tuple(vec![tuple(vec![atom("do_thing"), u32_term(0)]), nil_term()]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![cb_form]), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.callbacks.len(), 1);
    assert!(
        !dbgi.callbacks[0].is_optional,
        "callback should have is_optional = false when no optional_callbacks form present"
    );
}

// ---------------------------------------------------------------------------
// Fix 5: extract_bool_from_pairs fails loud on non-boolean values
// ---------------------------------------------------------------------------

#[test]
fn struct_field_with_non_boolean_required_returns_unexpected_shape() {
    // A struct field descriptor map where :required is set to a non-boolean
    // atom. Before Fix 5 this silently treated any non-"true" as false.
    // After Fix 5 it surfaces UnexpectedShape.
    let field_bad_required = Term::Map(vec![
        (atom("field"), atom("myfield")),
        (atom("default"), atom("nil")),
        (atom("required"), atom("maybe")), // not true or false
    ]);
    let struct_val = list(vec![field_bad_required]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], struct_val);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "non-boolean :required value should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn struct_field_with_required_true_is_enforce_key() {
    // Sanity-check: :required = true atom still works after Fix 5 change to Result.
    let field_required_true = Term::Map(vec![
        (atom("field"), atom("important")),
        (atom("default"), atom("nil")),
        (atom("required"), atom("true")),
    ]);
    let struct_val = list(vec![field_required_true]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], struct_val);
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    let s = dbgi.struct_def.as_ref().expect("struct should be present");
    assert!(
        s.enforce_keys.iter().any(|k| k.as_str() == "important"),
        "field with required=true should be in enforce_keys"
    );
}

// ---------------------------------------------------------------------------
// Fail-loud sweep: malformed input must not be silently coerced
// ---------------------------------------------------------------------------

#[test]
fn deprecated_reason_with_invalid_utf8_returns_invalid_utf8() {
    // A :deprecated entry whose reason binary is not valid UTF-8 must surface
    // as a typed InvalidUtf8 error, not a silently-fabricated empty string.
    // Before the fix this used `.unwrap_or_default()` which fabricated "".
    let bad_reason = Term::Binary(vec![0xFF, 0xFE, 0xFD]); // not valid UTF-8
    let entry = tuple(vec![
        tuple(vec![atom("legacy_fn"), u32_term(1)]),
        bad_reason,
    ]);
    let meta = map(vec![
        kv_pair("module", atom("Elixir.Test")),
        kv_pair("definitions", nil_term()),
        kv_pair("attributes", nil_term()),
        kv_pair("struct", atom("nil")),
        kv_pair("compile_opts", nil_term()),
        kv_pair("deprecated", list(vec![entry])),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(
            result,
            Err(DbgiError::InvalidUtf8 { context, source })
                if context == "deprecated entry: reason" && source.valid_up_to() == 0
        ),
        "invalid-UTF-8 deprecated reason should preserve its error offset, got {result:?}"
    );
}

#[test]
fn file_path_with_invalid_utf8_returns_invalid_utf8() {
    // :file key with an invalid-UTF-8 binary must surface InvalidUtf8, not
    // silently become None. Before the fix this used `.ok()`.
    let meta = map(vec![
        kv_pair("module", atom("Elixir.Test")),
        kv_pair("definitions", nil_term()),
        kv_pair("attributes", nil_term()),
        kv_pair("struct", atom("nil")),
        kv_pair("compile_opts", nil_term()),
        kv_pair("file", Term::Binary(vec![0xFF, 0xFE])),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(
            result,
            Err(DbgiError::InvalidUtf8 { context, source })
                if context == "metadata:file" && source.valid_up_to() == 0
        ),
        "invalid-UTF-8 :file binary should preserve its error offset, got {result:?}"
    );
}

#[test]
fn meta_line_with_non_integer_value_returns_unexpected_shape() {
    // Definition clause meta whose :line value is not a non-negative integer
    // (e.g. an atom from malformed metadata) must surface UnexpectedShape.
    // Before the fix the `_ => {}` arm in `meta_line` silently treated a
    // malformed :line value as "no :line key", masking the malformation.
    let def_bad_line = tuple(vec![
        tuple(vec![atom("foo"), u32_term(0)]),
        atom("def"),
        list(vec![tuple(vec![atom("line"), atom("not_an_integer")])]),
        list(vec![simple_clause(1)]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![def_bad_line], vec![], atom("nil"));
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(
            result,
            Err(DbgiError::UnexpectedShape { reason, .. })
                if reason.contains("line")
        ),
        "non-integer :line value should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn bigint_carrier_values_fit_u32_fields() {
    // All three integer wire carriers must be accepted for u32 metadata
    // fields, matching `erly_etf::term_to_u64`'s carrier model: a value
    // that arrives in a `BigInt` carrier (outside the 32-bit wire forms)
    // but fits `u32` is representable and must decode, not surface
    // UnexpectedShape.
    let big_five = bigint_term(5);
    let def = tuple(vec![
        tuple(vec![atom("foo"), big_five.clone()]),
        atom("def"),
        list(vec![tuple(vec![atom("line"), big_five])]),
        list(vec![simple_clause(1)]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![def], vec![], atom("nil"));
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1"))
        .expect("a fitting BigInt carrier must decode");
    assert_eq!(dbgi.definitions[0].arity, 5);
    assert_eq!(dbgi.definitions[0].line, Some(5));

    // The charlist path shares the carrier rule: a BigInt codepoint that
    // fits u32 decodes like the same SmallInteger would.
    let meta = map(vec![
        kv_pair("module", atom("Elixir.Test")),
        kv_pair("definitions", nil_term()),
        kv_pair("attributes", nil_term()),
        kv_pair("struct", atom("nil")),
        kv_pair("compile_opts", nil_term()),
        kv_pair("file", list(vec![bigint_term(97)])),
    ]);
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1"))
        .expect("a fitting BigInt charlist codepoint must decode");
    assert_eq!(dbgi.file.as_deref(), Some("a"));
}

#[test]
fn bigint_carrier_above_u32_returns_unexpected_shape() {
    // A BigInt carrier whose magnitude exceeds u32::MAX is outside the
    // declared u32 domain and must surface UnexpectedShape.
    let big_huge = Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0x01],
    });
    let def = tuple(vec![
        tuple(vec![atom("foo"), big_huge.clone()]),
        atom("def"),
        list(vec![tuple(vec![atom("line"), u32_term(1)])]),
        list(vec![simple_clause(1)]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![def], vec![], atom("nil"));
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "a BigInt above u32::MAX must return UnexpectedShape, got {result:?}"
    );

    // The charlist path shares the carrier rule: a BigInt codepoint above
    // u32::MAX is rejected there too.
    let meta = map(vec![
        kv_pair("module", atom("Elixir.Test")),
        kv_pair("definitions", nil_term()),
        kv_pair("attributes", nil_term()),
        kv_pair("struct", atom("nil")),
        kv_pair("compile_opts", nil_term()),
        kv_pair("file", list(vec![big_huge])),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "a BigInt charlist codepoint above u32::MAX must be rejected, got {result:?}"
    );
}

#[test]
fn negative_bigint_carrier_line_returns_unexpected_shape() {
    // A negative BigInt carrier is outside the non-negative u32 domain and
    // must surface UnexpectedShape rather than wrapping.
    let big_negative = Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Negative,
        digits: vec![3],
    });
    let def = tuple(vec![
        tuple(vec![atom("foo"), u32_term(1)]),
        atom("def"),
        list(vec![tuple(vec![atom("line"), big_negative])]),
        list(vec![simple_clause(1)]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![def], vec![], atom("nil"));
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(
            result,
            Err(DbgiError::UnexpectedShape { reason, .. }) if reason.contains("line")
        ),
        "a negative BigInt :line must return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn specs_bigint_line_and_arity_decode() {
    // The specs pass must accept fitting BigInt carriers for absform
    // attribute lines and {name, arity} pairs, like the rest of the u32
    // metadata fields (`fun m:f/2147483648` encodes its arity as a
    // big-integer wire form while still fitting u32).
    let spec_form = tuple(vec![
        atom("attribute"),
        bigint_term(7),
        atom("spec"),
        tuple(vec![
            tuple(vec![atom("foo"), bigint_term(3)]),
            list(vec![atom("any")]),
        ]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(meta, list(vec![spec_form]), Atom::known("elixir_v1"))
        .expect("a spec form with fitting BigInt carriers must decode");
    assert_eq!(dbgi.specs.len(), 1);
    assert_eq!(dbgi.specs[0].line, 7);
    assert_eq!(dbgi.specs[0].arity, 3);
}

#[test]
fn defines_behaviour_with_non_boolean_returns_unexpected_shape() {
    // :defines_behaviour value that is not the atom :true or :false must
    // surface UnexpectedShape. Before the fix the `_ => false` arm silently
    // treated anything non-:true as false.
    let meta = map(vec![
        kv_pair("module", atom("Elixir.Test")),
        kv_pair("definitions", nil_term()),
        kv_pair("attributes", nil_term()),
        kv_pair("struct", atom("nil")),
        kv_pair("compile_opts", nil_term()),
        kv_pair("defines_behaviour", atom("maybe")),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(result, Err(DbgiError::UnexpectedShape { .. })),
        "non-boolean :defines_behaviour should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn charlist_path_with_invalid_codepoint_returns_unexpected_shape() {
    // A charlist :file whose elements include an invalid Unicode codepoint
    // (e.g. a surrogate) must surface UnexpectedShape, not become None.
    // 0xD800 is a high-surrogate, not a valid scalar value.
    let charlist = Term::List {
        elements: vec![Term::Integer(0xD800)],
        tail: Box::new(Term::Nil),
    };
    let meta = map(vec![
        kv_pair("module", atom("Elixir.Test")),
        kv_pair("definitions", nil_term()),
        kv_pair("attributes", nil_term()),
        kv_pair("struct", atom("nil")),
        kv_pair("compile_opts", nil_term()),
        kv_pair("file", charlist),
    ]);
    let result = parse_module(meta, nil_term(), Atom::known("elixir_v1"));
    assert!(
        matches!(
            result,
            Err(DbgiError::UnexpectedShape { reason, .. })
                if reason.contains("charlist") || reason.contains("codepoint")
        ),
        "charlist with invalid codepoint should return UnexpectedShape, got {result:?}"
    );
}

#[test]
fn struct_field_with_required_false_is_not_enforce_key() {
    // :required = false atom: should NOT be in enforce_keys.
    let field_required_false = Term::Map(vec![
        (atom("field"), atom("optional_field")),
        (atom("default"), atom("nil")),
        (atom("required"), atom("false")),
    ]);
    let struct_val = list(vec![field_required_false]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], struct_val);
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    let s = dbgi.struct_def.as_ref().expect("struct should be present");
    assert!(
        !s.enforce_keys
            .iter()
            .any(|k| k.as_str() == "optional_field"),
        "field with required=false should NOT be in enforce_keys"
    );
}

// ---------------------------------------------------------------------------
// Unknown attribute kinds skip before annotation interpretation
// ---------------------------------------------------------------------------

#[test]
fn unknown_specs_attribute_kind_with_non_integer_anno_is_skipped() {
    // The declared unknown-kind policy is a forward-compat skip. OTP's
    // general annotation model admits non-integer annotations
    // (erl_anno.erl:181-208), so an unrecognised attribute form whose
    // location is, say, a {line, column} tuple must be skipped rather
    // than failing the whole specs decode. A valid spec in the same
    // list must still decode.
    let spec_form = tuple(vec![
        atom("attribute"),
        u32_term(5),
        atom("spec"),
        tuple(vec![
            tuple(vec![atom("foo"), u32_term(1)]),
            list(vec![atom("any")]),
        ]),
    ]);
    let unknown_kind_bad_anno = tuple(vec![
        atom("attribute"),
        // A non-integer annotation (a {line, col} tuple shape).
        tuple(vec![u32_term(7), u32_term(3)]),
        atom("some_future_kind"),
        atom("payload"),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(
        meta,
        list(vec![unknown_kind_bad_anno, spec_form]),
        Atom::known("elixir_v1"),
    )
    .expect("unknown kind with non-integer anno must be skipped");
    assert_eq!(dbgi.specs.len(), 1, "the known spec form must still decode");
    assert_eq!(dbgi.specs[0].name.as_str(), "foo");
}

#[test]
fn consumed_in_pass_one_kinds_skip_line_validation_in_pass_two() {
    // export_type and optional_callbacks payloads are consumed (and
    // validated) in pass one; pass two must skip their records without
    // interpreting the annotation, so a non-integer line on such a
    // form does not fail the decode.
    let export_type_form = tuple(vec![
        atom("attribute"),
        tuple(vec![u32_term(2), u32_term(0)]),
        atom("export_type"),
        list(vec![tuple(vec![atom("pub_t"), u32_term(0)])]),
    ]);
    let type_form = tuple(vec![
        atom("attribute"),
        u32_term(4),
        atom("type"),
        tuple(vec![atom("pub_t"), atom("any"), nil_term()]),
    ]);
    let meta = minimal_metadata("Elixir.Test", vec![], vec![], atom("nil"));
    let dbgi = parse_module(
        meta,
        list(vec![export_type_form, type_form]),
        Atom::known("elixir_v1"),
    )
    .expect("export_type with non-integer anno must be skipped in pass two");
    assert_eq!(dbgi.types.len(), 1);
    assert!(
        matches!(
            dbgi.types[0].visibility,
            erly_syntax::elixir_dbgi::TypeVisibility::Type
        ),
        "the export_type payload must still classify pub_t as public, got {:?}",
        dbgi.types[0].visibility
    );
}

#[test]
fn empty_charlist_path_normalizes_to_no_path() {
    // An empty charlist spells the same empty path as `Nil`; both must
    // produce `None`, not `Some("")`.
    let meta = map(vec![
        kv_pair("module", atom("Elixir.Test")),
        kv_pair("definitions", nil_term()),
        kv_pair("attributes", nil_term()),
        kv_pair("struct", atom("nil")),
        kv_pair("compile_opts", nil_term()),
        kv_pair(
            "file",
            Term::List {
                elements: vec![],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let dbgi = parse_module(meta, nil_term(), Atom::known("elixir_v1")).unwrap();
    assert_eq!(dbgi.file, None);
}
