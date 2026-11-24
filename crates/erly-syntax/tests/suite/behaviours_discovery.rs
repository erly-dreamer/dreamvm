// Unit tests for discover_behaviours.
//
// Uses hand-constructed Module values (no BEAM bytes, no OTP).

use erly_symbols::Atom;
use erly_syntax::behaviours::discover_behaviours;
use erly_syntax::erl_ast::{Anno, Form, Module};

fn a(s: &str) -> Atom {
    s.parse().expect("valid atom")
}

fn anno() -> Anno {
    Anno::new(1)
}

fn module_with_forms(name: &str, forms: Vec<Form>) -> Module {
    Module {
        name: a(name),
        forms,
    }
}

// ----------------------------------------------------------------
// Zero declarations
// ----------------------------------------------------------------

#[test]
fn no_behaviour_returns_empty() {
    let m = module_with_forms("my_module", vec![]);
    let result = discover_behaviours(&m);
    assert!(
        result.is_empty(),
        "no -behaviour attribute should yield empty Vec"
    );
}

// ----------------------------------------------------------------
// Single declaration
// ----------------------------------------------------------------

#[test]
fn single_behaviour_returned() {
    let m = module_with_forms(
        "my_server",
        vec![Form::Behaviour {
            name: a("gen_server"),
            attribute_atom: a("behaviour"),
            anno: anno(),
        }],
    );
    let result = discover_behaviours(&m);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].name.as_str(), "gen_server");
    assert_eq!(result[0].attribute_atom.as_str(), "behaviour");
}

// ----------------------------------------------------------------
// Multiple declarations -- order preserved
// ----------------------------------------------------------------

#[test]
fn multiple_behaviours_in_declaration_order() {
    let m = module_with_forms(
        "multi_behaviour_module",
        vec![
            Form::Behaviour {
                name: a("gen_server"),
                attribute_atom: a("behaviour"),
                anno: anno(),
            },
            Form::Behaviour {
                name: a("custom_behaviour"),
                attribute_atom: a("behaviour"),
                anno: anno(),
            },
        ],
    );
    let result = discover_behaviours(&m);
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].name.as_str(), "gen_server");
    assert_eq!(result[1].name.as_str(), "custom_behaviour");
}

// ----------------------------------------------------------------
// Spelling preservation: both -behaviour and -behavior
// ----------------------------------------------------------------

#[test]
fn british_spelling_preserved() {
    let m = module_with_forms(
        "british_server",
        vec![Form::Behaviour {
            name: a("gen_server"),
            attribute_atom: a("behaviour"),
            anno: anno(),
        }],
    );
    let result = discover_behaviours(&m);
    assert_eq!(result[0].attribute_atom.as_str(), "behaviour");
}

#[test]
fn american_spelling_preserved() {
    let m = module_with_forms(
        "american_server",
        vec![Form::Behaviour {
            name: a("gen_server"),
            attribute_atom: a("behavior"),
            anno: anno(),
        }],
    );
    let result = discover_behaviours(&m);
    assert_eq!(result[0].attribute_atom.as_str(), "behavior");
}

#[test]
fn mixed_spellings_both_preserved() {
    let m = module_with_forms(
        "mixed_module",
        vec![
            Form::Behaviour {
                name: a("gen_server"),
                attribute_atom: a("behaviour"),
                anno: anno(),
            },
            Form::Behaviour {
                name: a("gen_event"),
                attribute_atom: a("behavior"),
                anno: anno(),
            },
        ],
    );
    let result = discover_behaviours(&m);
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].attribute_atom.as_str(), "behaviour");
    assert_eq!(result[1].attribute_atom.as_str(), "behavior");
}

// ----------------------------------------------------------------
// Non-behaviour forms are ignored
// ----------------------------------------------------------------

#[test]
fn non_behaviour_forms_are_ignored() {
    let m = module_with_forms(
        "my_module",
        vec![
            Form::Module {
                name: a("my_module"),
                anno: anno(),
            },
            Form::Export {
                entries: vec![],
                anno: anno(),
            },
        ],
    );
    let result = discover_behaviours(&m);
    assert!(result.is_empty());
}
