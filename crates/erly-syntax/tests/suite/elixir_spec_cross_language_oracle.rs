//! ADR 0008 cross-language differential oracle: assert that
//! `erly_syntax::elixir_spec::parse` and `erly_syntax::spec::from_forms`
//! produce structurally identical `FunctionType` / `TypeExpr` for the
//! shared declarations in the companion fixture modules.
//!
//! Two fixture modules carry the same spec / type / callback content:
//!   - `Elixir.ErlyElixirSpecSample.beam`  (compiled from `elixir_spec_sample.ex`)
//!   - `erly_elixir_spec_sample.beam`       (compiled from `erly_elixir_spec_sample.erl`)
//!
//! The "shared" declarations are those present in both: `@type`/`-type`,
//! `@opaque`/`-opaque`, `@spec`/`-spec`, and `@callback`/`-callback`.
//! Elixir-only spellings are excluded: `@typep` marks privacy in the
//! declaration itself, while Erlang expresses type privacy through
//! `-export_type` membership (a `-type` omitted from `-export_type` is
//! private), and `@macrocallback` has no Erlang form. Neither is part of
//! the differential; they are covered by the unit tests.
//!
//! Comparison is structural:
//!   - Annos are erased before comparison (line numbers differ between
//!     Elixir and Erlang sources; they carry no semantic content).
//!   - Type-variable names are normalised to canonical positional names
//!     (`T0`, `T1`, ...) before comparison (Elixir uses lowercase `:a`,
//!     Erlang uses uppercase `:A`; the grammar is the same).
//!
//! The fixtures are committed bytes; this suite runs offline as plain
//! `#[test]`s whenever the `elixir` feature is enabled.
//!
//! Both producers agree or disagree as a pair: a failure here means the
//! two producers (the Elixir Dbgi adapter and the Erlang absform decoder)
//! produce different structure for the same declaration. The shared type
//! grammar itself, the committed fixture bytes, and the annos/variables
//! normalisation below are all part of what a mismatch can implicate, so
//! agreement alone cannot isolate which one.

use std::collections::HashMap;

use erly_beam::{DebugInfo, ParsedBeam};
use erly_symbols::Atom;
use erly_syntax::erl_ast::{Anno, FunctionType, TypeConstraint, TypeExpr};
use erly_syntax::spec::TypeDeclKind;

// ---------------------------------------------------------------------------
// Fixture bytes
// ---------------------------------------------------------------------------

const EX_BEAM: &[u8] = include_bytes!("../fixtures/Elixir.ErlyElixirSpecSample.beam");
const ERL_BEAM: &[u8] = include_bytes!("../fixtures/erly_elixir_spec_sample.beam");

// ---------------------------------------------------------------------------
// Helpers: load the two SpecDb values
// ---------------------------------------------------------------------------

fn load_elixir_spec_db() -> erly_syntax::spec::SpecDb {
    let beam = ParsedBeam::parse(EX_BEAM).expect("Elixir .beam must parse");
    let debug_info = beam
        .dbgi()
        .expect("Elixir .beam must have Dbgi chunk")
        .expect("Dbgi chunk must parse");
    let dbgi = match debug_info {
        DebugInfo::Elixir {
            version,
            metadata,
            specs,
        } => erly_syntax::elixir_dbgi::parse_module(metadata, specs, version)
            .expect("parse_module must succeed on elixir fixture"),
        other => panic!("expected DebugInfo::Elixir, got {other:?}"),
    };
    erly_syntax::elixir_spec::parse(&dbgi).expect("elixir_spec::parse must succeed")
}

fn load_erlang_spec_db() -> erly_syntax::spec::SpecDb {
    let beam = ParsedBeam::parse(ERL_BEAM).expect("Erlang .beam must parse");
    let debug_info = beam
        .dbgi()
        .expect("Erlang .beam must have Dbgi chunk")
        .expect("Dbgi chunk must parse");
    // abstract_code is the raw forms list Term (DebugInfo::Erlang stores the
    // forms directly, not wrapped in raw_abstract_v1).
    let abstract_code = match debug_info {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!("expected DebugInfo::Erlang, got {other:?}"),
    };
    let module =
        erly_syntax::erl_ast::parse_forms(abstract_code).expect("parse_forms must succeed");
    let module_ref = erly_symbols::ModuleRef::Erlang(module.name.clone());
    erly_syntax::spec::from_forms(module_ref, module.forms).expect("spec::from_forms must succeed")
}

// ---------------------------------------------------------------------------
// Normalisation: erase annos and canonicalise variable names
// ---------------------------------------------------------------------------

fn canonical_var(name: &str, vars: &mut HashMap<String, String>) -> String {
    let idx = vars.len();
    vars.entry(name.to_owned())
        .or_insert_with(|| format!("T{idx}"))
        .clone()
}

fn normalise_expr_inner(expr: &TypeExpr, vars: &mut HashMap<String, String>) -> TypeExpr {
    match expr {
        TypeExpr::Var { name, .. } => {
            let canonical = canonical_var(name.as_str(), vars);
            TypeExpr::Var {
                name: canonical.parse().expect("canonical var name parses"),
                anno: Anno::default(),
            }
        }
        TypeExpr::Atom { value, .. } => TypeExpr::Atom {
            value: value.clone(),
            anno: Anno::default(),
        },
        TypeExpr::Integer { value, .. } => TypeExpr::Integer {
            value: *value,
            anno: Anno::default(),
        },
        TypeExpr::Char { value, .. } => TypeExpr::Char {
            value: *value,
            anno: Anno::default(),
        },
        TypeExpr::BigInteger { value, .. } => TypeExpr::BigInteger {
            value: value.clone(),
            anno: Anno::default(),
        },
        TypeExpr::Range { low, high, .. } => TypeExpr::Range {
            low: Box::new(normalise_expr_inner(low, vars)),
            high: Box::new(normalise_expr_inner(high, vars)),
            anno: Anno::default(),
        },
        TypeExpr::Binary {
            base_size, unit, ..
        } => TypeExpr::Binary {
            base_size: Box::new(normalise_expr_inner(base_size, vars)),
            unit: Box::new(normalise_expr_inner(unit, vars)),
            anno: Anno::default(),
        },
        TypeExpr::Union { variants, .. } => TypeExpr::Union {
            variants: variants
                .iter()
                .map(|v| normalise_expr_inner(v, vars))
                .collect(),
            anno: Anno::default(),
        },
        TypeExpr::Annotated { name, body, .. } => TypeExpr::Annotated {
            // Canonicalise the annotation name the same way Var names are:
            // Elixir lowercases (`x`) and Erlang uppercases (`X`) the bound
            // variable in `Name :: Type`, so the raw name legitimately differs
            // across source languages and must be normalised before comparison.
            name: canonical_var(name.as_str(), vars)
                .parse()
                .expect("canonical var name parses"),
            body: Box::new(normalise_expr_inner(body, vars)),
            anno: Anno::default(),
        },
        TypeExpr::Tuple { elements, .. } => TypeExpr::Tuple {
            elements: elements
                .iter()
                .map(|e| normalise_expr_inner(e, vars))
                .collect(),
            anno: Anno::default(),
        },
        TypeExpr::Map { entries, .. } => {
            use erly_syntax::erl_ast::MapTypeEntry;
            TypeExpr::Map {
                entries: entries
                    .iter()
                    .map(|e| MapTypeEntry {
                        kind: e.kind,
                        key: normalise_expr_inner(&e.key, vars),
                        value: normalise_expr_inner(&e.value, vars),
                        anno: Anno::default(),
                    })
                    .collect(),
                anno: Anno::default(),
            }
        }
        TypeExpr::Record {
            name,
            field_overrides,
            ..
        } => {
            use erly_syntax::erl_ast::MapTypeEntry;
            TypeExpr::Record {
                name: name.clone(),
                field_overrides: field_overrides
                    .iter()
                    .map(|e| MapTypeEntry {
                        kind: e.kind,
                        key: normalise_expr_inner(&e.key, vars),
                        value: normalise_expr_inner(&e.value, vars),
                        anno: Anno::default(),
                    })
                    .collect(),
                anno: Anno::default(),
            }
        }
        TypeExpr::List {
            element, list_kind, ..
        } => TypeExpr::List {
            element: Box::new(normalise_expr_inner(element, vars)),
            list_kind: *list_kind,
            anno: Anno::default(),
        },
        TypeExpr::Call {
            module, name, args, ..
        } => TypeExpr::Call {
            module: module.clone(),
            name: name.clone(),
            args: args.iter().map(|a| normalise_expr_inner(a, vars)).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Fun { spec, .. } => {
            use erly_syntax::erl_ast::FunctionTypeShape;
            let normalised_spec = match spec {
                FunctionTypeShape::Any => FunctionTypeShape::Any,
                FunctionTypeShape::AnyArity { result } => FunctionTypeShape::AnyArity {
                    result: Box::new(normalise_expr_inner(result, vars)),
                },
                FunctionTypeShape::Fixed { args, result } => FunctionTypeShape::Fixed {
                    args: args.iter().map(|a| normalise_expr_inner(a, vars)).collect(),
                    result: Box::new(normalise_expr_inner(result, vars)),
                },
            };
            TypeExpr::Fun {
                spec: normalised_spec,
                anno: Anno::default(),
            }
        }
    }
}

fn normalise_constraint(c: &TypeConstraint, vars: &mut HashMap<String, String>) -> TypeConstraint {
    TypeConstraint {
        name: c.name.clone(),
        args: c
            .args
            .iter()
            .map(|a| normalise_expr_inner(a, vars))
            .collect(),
        anno: Anno::default(),
    }
}

fn normalise_function_type(ft: &FunctionType) -> FunctionType {
    let mut vars: HashMap<String, String> = HashMap::new();
    FunctionType {
        args: ft
            .args
            .iter()
            .map(|a| normalise_expr_inner(a, &mut vars))
            .collect(),
        result: normalise_expr_inner(&ft.result, &mut vars),
        constraints: ft
            .constraints
            .iter()
            .map(|c| normalise_constraint(c, &mut vars))
            .collect(),
        anno: Anno::default(),
    }
}

// ---------------------------------------------------------------------------
// Oracle tests (offline: committed fixture bytes, plain #[test])
// ---------------------------------------------------------------------------

/// Assert that the Elixir and Erlang SpecDbs contain the same spec
/// clauses (anno-erased, var-normalised) for the shared specs.
#[test]
fn elixir_and_erlang_specs_are_structurally_identical() {
    let ex_db = load_elixir_spec_db();
    let erl_db = load_erlang_spec_db();

    // Shared specs: annotated_arg/1, simple_spec/1, bounded_spec/1, multi_arg_spec/3.
    // annotated_arg proves that Elixir lowercase `x` and Erlang uppercase `X`
    // in an annotated argument (`x :: integer()` / `X :: integer()`) both
    // normalise to the same `TypeExpr::Annotated` and compare equal.
    let shared = [
        ("annotated_arg", 1u8),
        ("simple_spec", 1),
        ("bounded_spec", 1),
        ("multi_arg_spec", 3),
    ];

    for (name, arity) in shared {
        let ex_spec = ex_db
            .specs
            .values()
            .find(|s| s.function.name().as_str() == name && s.function.arity() == arity)
            .unwrap_or_else(|| panic!("Elixir spec {name}/{arity} not found"));

        let erl_spec = erl_db
            .specs
            .values()
            .find(|s| s.function.name().as_str() == name && s.function.arity() == arity)
            .unwrap_or_else(|| panic!("Erlang spec {name}/{arity} not found"));

        let ex_clauses: Vec<FunctionType> = ex_spec
            .clauses
            .iter()
            .map(normalise_function_type)
            .collect();
        let erl_clauses: Vec<FunctionType> = erl_spec
            .clauses
            .iter()
            .map(normalise_function_type)
            .collect();

        assert_eq!(
            ex_clauses, erl_clauses,
            "spec {name}/{arity}: Elixir and Erlang produce different FunctionType after normalisation"
        );
    }
}

/// Assert that the Elixir and Erlang SpecDbs agree on each shared type's
/// declaration kind and anno-erased, var-normalised body.
#[test]
fn elixir_and_erlang_types_match_in_kind_and_body() {
    let ex_db = load_elixir_spec_db();
    let erl_db = load_erlang_spec_db();

    // Shared types: plain_type/0, parameterised/1, opaque_type/0.
    let shared: &[(&str, u32, TypeDeclKind)] = &[
        ("plain_type", 0, TypeDeclKind::Type),
        ("parameterised", 1, TypeDeclKind::Type),
        ("opaque_type", 0, TypeDeclKind::Opaque),
    ];

    for (name, arity, expected_kind) in shared {
        let ex_type = ex_db
            .types
            .values()
            .find(|t| t.type_ref.name().as_str() == *name && t.type_ref.arity() == *arity)
            .unwrap_or_else(|| panic!("Elixir type {name}/{arity} not found"));

        let erl_type = erl_db
            .types
            .values()
            .find(|t| t.type_ref.name().as_str() == *name && t.type_ref.arity() == *arity)
            .unwrap_or_else(|| panic!("Erlang type {name}/{arity} not found"));

        // Both should have the expected kind.
        assert_eq!(
            ex_type.kind, *expected_kind,
            "Elixir {name}/{arity} wrong kind"
        );
        assert_eq!(
            erl_type.kind, *expected_kind,
            "Erlang {name}/{arity} wrong kind"
        );

        let mut vars: HashMap<String, String> = HashMap::new();
        let ex_body = normalise_expr_inner(&ex_type.body, &mut vars);
        let mut vars2: HashMap<String, String> = HashMap::new();
        let erl_body = normalise_expr_inner(&erl_type.body, &mut vars2);

        assert_eq!(
            ex_body, erl_body,
            "type {name}/{arity}: Elixir and Erlang produce different TypeExpr body after normalisation"
        );
    }
}

/// Assert that the Elixir and Erlang SpecDbs contain the same callback
/// clauses (anno-erased, var-normalised) for the shared callbacks.
#[test]
fn elixir_and_erlang_callbacks_are_structurally_identical() {
    let ex_db = load_elixir_spec_db();
    let erl_db = load_erlang_spec_db();

    // Shared callbacks: callback_one/1, callback_two/2.
    let shared = [("callback_one", 1u8), ("callback_two", 2)];

    for (name, arity) in shared {
        let ex_cb = ex_db
            .callbacks
            .values()
            .find(|c| c.function.name().as_str() == name && c.function.arity() == arity)
            .unwrap_or_else(|| panic!("Elixir callback {name}/{arity} not found"));

        let erl_cb = erl_db
            .callbacks
            .values()
            .find(|c| c.function.name().as_str() == name && c.function.arity() == arity)
            .unwrap_or_else(|| panic!("Erlang callback {name}/{arity} not found"));

        let ex_clauses: Vec<FunctionType> =
            ex_cb.clauses.iter().map(normalise_function_type).collect();
        let erl_clauses: Vec<FunctionType> =
            erl_cb.clauses.iter().map(normalise_function_type).collect();

        assert_eq!(
            ex_clauses, erl_clauses,
            "callback {name}/{arity}: Elixir and Erlang produce different FunctionType after normalisation"
        );
    }
}

/// Assert Elixir-only declarations are present and well-formed
/// (no Erlang counterpart to compare, but parse must succeed).
#[test]
fn elixir_only_declarations_parse_correctly() {
    let ex_db = load_elixir_spec_db();

    // @typep private_type :: atom() -- typep, not exported
    let private = ex_db
        .types
        .values()
        .find(|t| t.type_ref.name().as_str() == "private_type" && t.type_ref.arity() == 0)
        .expect("Elixir @typep private_type/0 must be present");
    assert_eq!(
        private.kind,
        TypeDeclKind::Type,
        "typep uses TypeDeclKind::Type"
    );
    // Not in exported_types (it's private).
    let is_exported = ex_db
        .exported_types
        .iter()
        .any(|t| t.name().as_str() == "private_type");
    assert!(!is_exported, "@typep should NOT be in exported_types");

    // @macrocallback macro_callback(Macro.t()) :: Macro.t()
    // Stored with MACRO- prefix and arity+1.
    let macro_cb = ex_db
        .callbacks
        .values()
        .find(|c| c.function.name().as_str() == "MACRO-macro_callback")
        .expect("Elixir @macrocallback macro_callback must be present as MACRO-macro_callback");
    // arity = original_arity + 1 (for implicit __CALLER__)
    assert_eq!(
        macro_cb.function.arity(),
        2,
        "MACRO-macro_callback should have arity 2"
    );
    assert_eq!(
        macro_cb.clauses.len(),
        1,
        "macrocallback must have 1 clause"
    );
    // The clause body must carry the declared shape: Elixir types the
    // injected __CALLER__ slot as `term()` and keeps the declared
    // `Macro.t()` argument and result as remote `Elixir.Macro:t` types.
    // Anno values are ignored: the fixture carries source columns the
    // rebuilt shape cannot know.
    let is_call = |t: &TypeExpr, module: Option<&str>, name: &str| {
        matches!(t,
            TypeExpr::Call { module: m, name: n, args: a, .. }
                if a.is_empty() && m.as_ref().map(Atom::as_str) == module && n.as_str() == name)
    };
    let clause = &macro_cb.clauses[0];
    assert_eq!(
        clause.args.len(),
        2,
        "MACRO-macro_callback takes the declared argument plus __CALLER__"
    );
    assert!(
        is_call(&clause.args[0], None, "term"),
        "the injected __CALLER__ argument decodes as term(); got {:?}",
        clause.args[0]
    );
    assert!(
        is_call(&clause.args[1], Some("Elixir.Macro"), "t"),
        "the declared argument must be Macro.t(); got {:?}",
        clause.args[1]
    );
    assert!(
        is_call(&clause.result, Some("Elixir.Macro"), "t"),
        "result must be Macro.t(); got {:?}",
        clause.result
    );
}

/// Assert exported_types equals the expected set exactly.
#[test]
fn exported_types_are_correct() {
    let ex_db = load_elixir_spec_db();

    // @type and @opaque are exported; @typep is not. Compare the whole
    // set: selected membership would let extra exported types pass.
    let mut exported: Vec<(&str, u32)> = ex_db
        .exported_types
        .iter()
        .map(|t| (t.name().as_str(), t.arity()))
        .collect();
    exported.sort();

    let mut expected = vec![("plain_type", 0), ("parameterised", 1), ("opaque_type", 0)];
    expected.sort();

    assert_eq!(exported, expected, "exported_types must match exactly");
}
