//! Decoding real `.cache` files produced by the pinned Gleam compiler.
//!
//! `tests/differential.rs` is the stronger check -- it compares against
//! `gleam-core` itself -- but it needs the `gleam-core` dev-dependency to
//! build. This suite asserts against committed bytes and committed
//! expectations, so the corpus keeps its value if that dependency is ever
//! unavailable, and so a change in what erly *means* by a field is visible
//! as a diff rather than as two implementations moving together.
//!
//! The committed corpus is a retained capture: no regeneration command
//! exists today. Verify it against `gleam-core` with
//! `cargo xtask check-gleam-cache-oracle`.

use erly_syntax::gleam_cache::types::{
    BinOp, Constant, Deprecation, Layer, Opaque, Origin, Publicity, Purity, SrcSpan, TodoKind,
    Type, TypeVar, UnreachablePatternReason, ValueConstructorVariant, VariableDeclaration,
    VariableSyntax, Warning,
};
use erly_syntax::gleam_cache::{encode, parse};

use super::gleam_cache_common as common;

#[test]
fn every_fixture_decodes_and_consumes_all_bytes() {
    // `parse` errors on trailing bytes, so a successful decode is itself
    // the assertion that the whole file was consumed.
    for (name, bytes) in common::fixtures() {
        let module = parse(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!module.name.is_empty(), "{name}: decoded an empty name");
    }
}

#[test]
fn round_trips_through_encode() {
    for (name, bytes) in common::fixtures() {
        let module = parse(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        let reencoded = encode(&module).unwrap_or_else(|e| panic!("{name}: {e}"));
        let redecoded = parse(&reencoded).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(module, redecoded, "{name}: decode(encode(x)) != x");

        // Re-encoding `redecoded` a second time is deterministic because
        // `BTreeMap` and `BTreeSet` iterate in sorted order.
        let reencoded_again = encode(&redecoded).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            reencoded, reencoded_again,
            "{name}: erly's own encoding is not deterministic"
        );
    }
}

#[test]
fn decodes_a_two_variant_type() {
    let module = parse(&common::fixture("gleam_stdlib_option")).expect("decode");

    assert_eq!(module.name, "erly_fixture_option");
    assert_eq!(module.origin, Origin::Src);
    assert!(!module.is_internal);
    assert!(!module.contains_echo);

    let option = module.types.get("Option").expect("Option type");
    assert_eq!(option.publicity, Publicity::Public);
    assert_eq!(option.parameters.len(), 1, "Option(a) has one parameter");

    let variants = module
        .types_value_constructors
        .get("Option")
        .expect("Option constructors");
    assert_eq!(variants.opaque, Opaque::NotOpaque);
    let names: Vec<&str> = variants
        .variants
        .iter()
        .map(|variant| variant.name.as_str())
        .collect();
    assert_eq!(names, ["Some", "None"]);
    assert_eq!(variants.variants[0].parameters.len(), 1);
    assert_eq!(variants.variants[0].deprecation, Deprecation::NotDeprecated);
    assert_eq!(variants.variants[1].parameters.len(), 0);
}

#[test]
fn decodes_externals_and_purity() {
    let module = parse(&common::fixture("gleam_external")).expect("decode");

    let getenv = module.values.get("getenv").expect("getenv");
    let ValueConstructorVariant::ModuleFn {
        arity,
        external_erlang,
        external_javascript,
        purity,
        ..
    } = &getenv.variant
    else {
        panic!("getenv should be a ModuleFn, got {:?}", getenv.variant);
    };
    assert_eq!(*arity, 1);
    assert_eq!(
        external_erlang
            .as_ref()
            .map(|(m, f)| (m.as_str(), f.as_str())),
        Some(("os", "getenv"))
    );
    assert_eq!(*external_javascript, None);
    // An external with no purity annotation is assumed to have effects.
    assert_eq!(*purity, Purity::Impure);

    let exit = module.values.get("exit").expect("exit");
    let ValueConstructorVariant::ModuleFn {
        external_erlang,
        external_javascript,
        ..
    } = &exit.variant
    else {
        panic!("exit should be a ModuleFn");
    };
    assert_eq!(
        external_erlang
            .as_ref()
            .map(|(m, f)| (m.as_str(), f.as_str())),
        Some(("erlang", "halt"))
    );
    assert_eq!(
        external_javascript
            .as_ref()
            .map(|(m, f)| (m.as_str(), f.as_str())),
        Some(("process", "exit"))
    );
}

#[test]
fn decodes_internal_publicity() {
    let module = parse(&common::fixture("gleam_internal")).expect("decode");

    let secret = module.types.get("Secret").expect("Secret type");
    assert!(
        matches!(secret.publicity, Publicity::Internal { .. }),
        "@internal type should decode as Internal, got {:?}",
        secret.publicity
    );

    let status = module.types.get("Status").expect("Status type");
    assert_eq!(status.publicity, Publicity::Public);

    let reveal = module.values.get("reveal").expect("reveal");
    assert!(matches!(reveal.publicity, Publicity::Internal { .. }));
}

#[test]
fn decodes_record_accessors_and_documentation() {
    let module = parse(&common::fixture("gleam_records")).expect("decode");

    let point = module.accessors.get("Point").expect("Point accessors");
    let mut labels: Vec<&str> = point
        .shared_accessors
        .values()
        .map(|accessor| accessor.label.as_str())
        .collect();
    labels.sort_unstable();
    assert_eq!(labels, ["x", "y"]);

    let shape = module.accessors.get("Shape").expect("Shape accessors");
    assert_eq!(
        shape.variant_specific_accessors.len(),
        2,
        "Shape has two variants"
    );

    let point_x = module.values.get("point_x").expect("point_x");
    let ValueConstructorVariant::ModuleFn { documentation, .. } = &point_x.variant else {
        panic!("point_x should be a ModuleFn");
    };
    assert_eq!(
        documentation.as_deref(),
        Some(" A function returning the x coordinate of a point.\n")
    );
}

#[test]
fn decodes_selected_constant_variants() {
    // Covers every `Constant` variant family the fixture declares
    // (gleam_constants.gleam): Int, Float, String, Tuple, List, BitArray,
    // Record, Var, and BinaryOperator.
    let module = parse(&common::fixture("gleam_constants")).expect("decode");

    let literal = |name: &str| -> Constant {
        let value = module
            .values
            .get(name)
            .unwrap_or_else(|| panic!("no constant named {name}"));
        let ValueConstructorVariant::ModuleConstant { literal, .. } = &value.variant else {
            panic!("{name} should be a ModuleConstant, got {:?}", value.variant);
        };
        literal.clone()
    };

    match literal("small_int") {
        Constant::Int { int_value, .. } => assert_eq!(int_value.to_string(), "42"),
        other => panic!("small_int: {other:?}"),
    }
    match literal("negative_int") {
        Constant::Int { int_value, .. } => assert_eq!(int_value.to_string(), "-7"),
        other => panic!("negative_int: {other:?}"),
    }
    // Wide enough to need more than one base-2^32 limb, which is what makes
    // it worth having: it exercises the multi-limb decimal rendering.
    match literal("huge_int") {
        Constant::Int {
            value, int_value, ..
        } => {
            assert_eq!(value, "123_456_789_012_345_678_901_234_567_890");
            assert_eq!(int_value.to_string(), "123456789012345678901234567890");
            assert!(int_value.magnitude().len() > 1, "expected multiple limbs");
            assert_eq!(int_value.to_i64(), None, "does not fit an i64");
        }
        other => panic!("huge_int: {other:?}"),
    }
    match literal("a_float") {
        Constant::Float { float_value, .. } => {
            assert!((float_value.value() - std::f64::consts::PI).abs() < 1e-12);
        }
        other => panic!("a_float: {other:?}"),
    }
    match literal("a_string") {
        Constant::String { value, .. } => assert_eq!(value, "hello, cache"),
        other => panic!("a_string: {other:?}"),
    }
    assert!(matches!(
        literal("concatenated"),
        Constant::BinaryOperator {
            operator: BinOp::Concatenate,
            ..
        }
    ));
    match literal("a_tuple") {
        Constant::Tuple { elements, .. } => assert_eq!(elements.len(), 3),
        other => panic!("a_tuple: {other:?}"),
    }
    match literal("a_list") {
        Constant::List { elements, tail, .. } => {
            assert_eq!(elements.len(), 3);
            assert!(tail.is_none());
        }
        other => panic!("a_list: {other:?}"),
    }
    match literal("a_bit_array") {
        Constant::BitArray { segments, .. } => {
            assert_eq!(segments.len(), 4);
            assert!(
                segments.iter().any(|segment| !segment.options.is_empty()),
                "expected at least one segment to carry options"
            );
        }
        other => panic!("a_bit_array: {other:?}"),
    }
    match literal("a_record") {
        Constant::Record {
            name, arguments, ..
        } => {
            assert_eq!(name, "Circle");
            let arguments = arguments.expect("record has arguments");
            assert_eq!(arguments.len(), 1);
            assert_eq!(arguments[0].label.as_deref(), Some("radius"));
        }
        other => panic!("a_record: {other:?}"),
    }
    match literal("aliased") {
        Constant::Var { name, .. } => assert_eq!(name, "small_int"),
        other => panic!("aliased: {other:?}"),
    }
}

#[test]
fn decodes_replayed_warnings() {
    // The fixture is written to make the compiler emit five warnings; the
    // cache must replay all of them with their payloads intact.
    let module = parse(&common::fixture("gleam_warnings")).expect("decode");
    assert_eq!(
        module.warnings.len(),
        5,
        "the fixture should carry exactly five warnings, got {module:?}"
    );

    // `todo` in unfinished/0: the Keyword spelling standing in for Int.
    match &module.warnings[0] {
        Warning::Todo {
            kind,
            location,
            type_,
            ..
        } => {
            assert_eq!(*kind, TodoKind::Keyword);
            assert_eq!(
                *location,
                SrcSpan {
                    start: 257,
                    end: 261
                }
            );
            // The todo stands in for the function's declared `Int` return
            // type: a variable linked to the prelude Int.
            let Type::Var { type_ } = type_ else {
                panic!("the todo type is a variable, got {type_:?}")
            };
            let TypeVar::Link { type_: linked } = type_.as_ref() else {
                panic!("the todo variable is linked, got {type_:?}")
            };
            let linked = linked.as_ref();
            assert!(
                matches!(
                    linked,
                    Type::Named {
                        module,
                        name,
                        ..
                    } if module == "gleam" && name == "Int"
                ),
                "the todo stands in for the prelude Int, got {linked:?}"
            );
        }
        other => panic!("warning 0 should be Todo, got {other:?}"),
    }
    match &module.warnings[1] {
        Warning::UnnecessaryDoubleIntNegation { location } => {
            assert_eq!(
                *location,
                SrcSpan {
                    start: 307,
                    end: 310
                }
            );
        }
        other => panic!("warning 1 should be UnnecessaryDoubleIntNegation, got {other:?}"),
    }
    match &module.warnings[2] {
        Warning::UnusedVariable { location, origin } => {
            assert_eq!(
                *location,
                SrcSpan {
                    start: 382,
                    end: 388
                }
            );
            // `let unused = 1`: bound by a plain name in a `let` pattern.
            assert_eq!(
                origin.syntax,
                VariableSyntax::Variable("unused".to_string()),
                "the unused variable is bound by its plain name"
            );
            assert_eq!(
                origin.declaration,
                VariableDeclaration::LetPattern,
                "the binding belongs to a let"
            );
        }
        other => panic!("warning 2 should be UnusedVariable, got {other:?}"),
    }
    // The duplicate `Ok(_) -> Red` branch is unreachable because the first
    // arm already covers it.
    match &module.warnings[3] {
        Warning::UnreachableCasePattern { location, reason } => {
            assert_eq!(
                *location,
                SrcSpan {
                    start: 459,
                    end: 464
                }
            );
            assert_eq!(*reason, UnreachablePatternReason::DuplicatePattern);
        }
        other => panic!("warning 3 should be UnreachableCasePattern, got {other:?}"),
    }
    // The use of the deprecated `red` constant replays the deprecation
    // message declared in the fixture source.
    match &module.warnings[4] {
        Warning::DeprecatedItem {
            location,
            message,
            layer,
        } => {
            assert_eq!(
                *location,
                SrcSpan {
                    start: 518,
                    end: 521
                }
            );
            assert_eq!(message, "Use `green` instead");
            assert_eq!(*layer, Layer::Value);
        }
        other => panic!("warning 4 should be DeprecatedItem, got {other:?}"),
    }
}

#[test]
fn decodes_type_variables_and_function_types() {
    let module = parse(&common::fixture("gleam_stdlib_result")).expect("decode");

    let map = module.values.get("map").expect("result.map");
    let Type::Fn { arguments, return_ } = &map.type_ else {
        panic!(
            "result.map should have a function type, got {:?}",
            map.type_
        );
    };
    assert_eq!(arguments.len(), 2);
    assert!(
        matches!(**return_, Type::Named { .. }),
        "result.map returns Result(b, e)"
    );
    // The second parameter is itself a function, `fn(a) -> b`.
    assert!(matches!(arguments[1], Type::Fn { .. }));
}
