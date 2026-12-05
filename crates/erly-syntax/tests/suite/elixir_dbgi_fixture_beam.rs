//! Real-fixture test: parse the Elixir Dbgi chunk from a compiled .beam file.
//!
//! The fixture (`tests/fixtures/Elixir.ErlyElixirDbgiSample.beam`) is a
//! committed capture compiled from `tests/fixtures/sample.ex`; the linked
//! structural oracle lives in `tests/fixtures/elixir_dbgi_oracle.toml`.
//! No regeneration command exists for these captures today.
//!
//! This test verifies that `parse_module` successfully decodes the real Dbgi
//! payload and that the decoded shape matches expectations from the source.

use erly_beam::{DebugInfo, ParsedBeam};

use erly_etf::Term;
use erly_symbols::Atom;

use erly_syntax::elixir_dbgi::{Callback, DefinitionKind, TypeVisibility, parse_module, probe};

const BEAM_BYTES: &[u8] = include_bytes!("../fixtures/Elixir.ErlyElixirDbgiSample.beam");

fn get_dbgi() -> erly_syntax::elixir_dbgi::ElixirDbgi {
    let beam = ParsedBeam::parse(BEAM_BYTES).expect("beam fixture must parse");

    let debug_info = beam
        .dbgi()
        .expect("beam fixture must have Dbgi chunk")
        .expect("Dbgi chunk must parse");

    match debug_info {
        DebugInfo::Elixir {
            version,
            metadata,
            specs,
        } => {
            // Verify probe() first.
            assert!(
                probe(&metadata),
                "probe() should return true for Elixir Dbgi map"
            );
            parse_module(metadata, specs, version)
                .expect("parse_module must succeed on elixir_v1 fixture")
        }
        other => panic!("expected DebugInfo::Elixir, got {other:?}"),
    }
}

#[test]
fn fixture_module_name_is_correct() {
    let dbgi = get_dbgi();
    assert_eq!(dbgi.module.as_str(), "Elixir.ErlyElixirDbgiSample");
}

#[test]
fn fixture_version_is_elixir_v1() {
    let dbgi = get_dbgi();
    assert_eq!(dbgi.version.as_str(), "elixir_v1");
}

#[test]
fn fixture_has_expected_definition_kinds() {
    let dbgi = get_dbgi();
    // The sample module has def, defp, defmacro, defmacrop.
    let has_kind = |k: DefinitionKind| dbgi.definitions.iter().any(|d| d.kind == k);
    assert!(has_kind(DefinitionKind::Def), "should have def");
    assert!(has_kind(DefinitionKind::Defp), "should have defp");
    assert!(has_kind(DefinitionKind::Defmacro), "should have defmacro");
    assert!(has_kind(DefinitionKind::Defmacrop), "should have defmacrop");
}

#[test]
fn fixture_greet_definition_present() {
    let dbgi = get_dbgi();
    let greet = dbgi
        .definitions
        .iter()
        .find(|d| d.name.as_str() == "greet" && d.arity == 1);
    assert!(greet.is_some(), "greet/1 should be in definitions");
    let greet = greet.unwrap();
    assert_eq!(greet.kind, DefinitionKind::Def);
    assert!(
        !greet.clauses.is_empty(),
        "greet/1 should have at least one clause"
    );
}

#[test]
fn fixture_classify_has_multiple_clauses() {
    let dbgi = get_dbgi();
    let classify = dbgi
        .definitions
        .iter()
        .find(|d| d.name.as_str() == "classify" && d.arity == 1);
    assert!(classify.is_some(), "classify/1 should be in definitions");
    let classify = classify.unwrap();
    // The source declares exactly three clauses
    // (`classify(0)`, `classify(n) when n > 0`, `classify(_n)`).
    assert_eq!(classify.clauses.len(), 3, "classify/1 has 3 clauses");
    // Guard ownership: only the middle clause carries a guard, and it is a
    // single guard expression. The guard term's internal shape is Elixir's
    // pre-translation call tuple; this check pins which clause owns a
    // guard and how many, not the term itself.
    assert_eq!(
        classify.clauses[0].guards,
        Term::Nil,
        "the first clause is unguarded"
    );
    match &classify.clauses[1].guards {
        Term::List { elements, tail } => {
            assert!(matches!(**tail, Term::Nil), "guards are a proper list");
            assert_eq!(elements.len(), 1, "exactly one guard expression");
        }
        other => panic!("the middle clause should carry a guards list, got {other:?}"),
    }
    assert_eq!(
        classify.clauses[2].guards,
        Term::Nil,
        "the last clause is unguarded"
    );
}

#[test]
fn fixture_struct_decoded() {
    let dbgi = get_dbgi();
    let s = dbgi
        .struct_def
        .as_ref()
        .expect("sample module defines a struct");
    // Fields in declaration order with their declared defaults
    // (`defstruct name: nil, value: 0, optional: nil`).
    let defaults: Vec<(&str, &Term)> = s
        .fields
        .iter()
        .map(|f| (f.name.as_str(), &f.default))
        .collect();
    assert_eq!(
        defaults,
        vec![
            ("name", &Term::Atom(Atom::known("nil"))),
            ("value", &Term::SmallInteger(0)),
            ("optional", &Term::Atom(Atom::known("nil"))),
        ],
        "field names and defaults must match the defstruct declaration"
    );
    // enforce_keys should include :name (declared with @enforce_keys [:name])
    assert!(
        s.enforce_keys.iter().any(|k| k.as_str() == "name"),
        "enforce_keys should contain :name"
    );
}

#[test]
fn fixture_types_decoded() {
    let dbgi = get_dbgi();
    // @type name_type, @typep internal_type (used by @spec internal_count),
    // and @opaque token.
    let type_names: Vec<_> = dbgi.types.iter().map(|t| t.name.as_str()).collect();
    assert!(
        type_names.contains(&"name_type"),
        "should have @type name_type; got {type_names:?}"
    );
    assert!(
        type_names.contains(&"internal_type"),
        "should have @typep internal_type; got {type_names:?}"
    );
    assert!(
        type_names.contains(&"token"),
        "should have @opaque token; got {type_names:?}"
    );

    let name_type = dbgi
        .types
        .iter()
        .find(|t| t.name.as_str() == "name_type")
        .unwrap();
    assert_eq!(name_type.visibility, TypeVisibility::Type);

    let internal = dbgi
        .types
        .iter()
        .find(|t| t.name.as_str() == "internal_type")
        .unwrap();
    assert_eq!(internal.visibility, TypeVisibility::Typep);

    let token = dbgi
        .types
        .iter()
        .find(|t| t.name.as_str() == "token")
        .unwrap();
    assert_eq!(token.visibility, TypeVisibility::Opaque);
}

#[test]
fn fixture_specs_decoded() {
    let dbgi = get_dbgi();
    let spec_names: Vec<_> = dbgi.specs.iter().map(|s| s.name.as_str()).collect();
    assert!(
        spec_names.contains(&"greet"),
        "@spec greet should be decoded"
    );
    assert!(spec_names.contains(&"add"), "@spec add should be decoded");
}

#[test]
fn fixture_callback_decoded() {
    let dbgi = get_dbgi();
    let cb = dbgi.callbacks.iter().find(|c| c.name.as_str() == "process");
    assert!(cb.is_some(), "@callback process should be decoded");
    let cb = cb.unwrap();
    assert_eq!(cb.arity, 1);
    assert!(
        !cb.is_macro,
        "@callback process should have is_macro = false"
    );
}

#[test]
fn fixture_macrocallback_decoded() {
    // Elixir compiles @macrocallback as a :callback absform with the "MACRO-"
    // prefix on the name and arity +1 for the implicit __CALLER__ argument.
    // Our decoder surfaces name/arity verbatim (name = "MACRO-transform",
    // arity = 2) and sets is_macro from the MACRO- prefix.
    let dbgi = get_dbgi();
    let cb: Option<&Callback> = dbgi
        .callbacks
        .iter()
        .find(|c| c.name.as_str() == "MACRO-transform");
    assert!(
        cb.is_some(),
        "@macrocallback transform should be decoded as MACRO-transform; \
         callbacks: {:?}",
        dbgi.callbacks
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
    );
    let cb = cb.unwrap();
    // Elixir adds __CALLER__ as an extra first argument to macrocallback absforms.
    assert_eq!(
        cb.arity, 2,
        "MACRO-transform should have arity 2 (includes __CALLER__)"
    );
    // is_macro is derived from the MACRO- prefix: true for a macrocallback.
    assert!(
        cb.is_macro,
        "MACRO- prefixed callback should have is_macro = true"
    );
}

#[test]
fn fixture_attributes_contain_vsn() {
    let dbgi = get_dbgi();
    let vsn = dbgi.attributes.iter().find(|a| a.name.as_str() == "vsn");
    assert!(vsn.is_some(), "@vsn attribute should be in attributes");
}
