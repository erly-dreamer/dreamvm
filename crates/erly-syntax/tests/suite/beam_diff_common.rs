//! Shared proptest generators for the `erly_syntax::beam_diff` property
//! tests.
//!
//! Included by `beam_diff_proptest_diff_symmetry.rs` (and usable by any
//! other suite binary that wants the same generators), so no test file
//! carries a duplicate copy.

use proptest::prelude::*;

use erly_beam::{Export, Import};
use erly_etf::Term;
use erly_symbols::{Atom, ModuleRef};
use erly_syntax::beam_diff::CompiledModule;
use erly_syntax::erl_ast::{Anno, Form, RecordFieldDecl, SpecTarget};

pub fn small_atom_strategy() -> impl Strategy<Value = Atom> {
    prop_oneof![
        Just("a".parse().unwrap()),
        Just("b".parse().unwrap()),
        Just("c".parse().unwrap()),
        Just("foo".parse().unwrap()),
        Just("bar".parse().unwrap()),
        Just("vsn".parse().unwrap()),
        Just("behaviour".parse().unwrap()),
        Just("gen_server".parse().unwrap()),
        // `options` so compile-info maps can carry the first-class
        // options axis the diff exposes.
        Just("options".parse().unwrap()),
    ]
}

pub fn module_strategy() -> impl Strategy<Value = ModuleRef> {
    small_atom_strategy().prop_map(ModuleRef::Erlang)
}

pub fn term_strategy() -> impl Strategy<Value = Term> {
    prop_oneof![
        any::<u8>().prop_map(Term::SmallInteger),
        small_atom_strategy().prop_map(Term::Atom),
        Just(Term::Nil),
        prop::collection::vec(small_atom_strategy().prop_map(Term::Atom), 0..=3).prop_map(
            |elems| {
                if elems.is_empty() {
                    Term::Nil
                } else {
                    Term::List {
                        elements: elems,
                        tail: Box::new(Term::Nil),
                    }
                }
            }
        ),
    ]
}

pub fn export_strategy() -> impl Strategy<Value = Export> {
    // Arity spans the whole u8 domain FunctionRef admits, including the
    // 255 boundary; the wire field is u32 but OTP-valid arities fit u8.
    (small_atom_strategy(), 0u32..=255, 0u32..=255).prop_map(|(name, arity, label)| Export {
        name,
        arity,
        label,
    })
}

pub fn import_strategy() -> impl Strategy<Value = Import> {
    (small_atom_strategy(), small_atom_strategy(), 0u32..=255).prop_map(|(module, name, arity)| {
        Import {
            module,
            name,
            arity,
        }
    })
}

/// Generate a short string value suitable for `compiler_version` /
/// `source` slots. Uses a small alphabet so equality collisions are
/// common and the diff is exercised on both "same" and "different"
/// cases.
pub fn short_string_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("".to_string()),
        Just("8.4".to_string()),
        Just("8.5".to_string()),
        Just("/src/foo.erl".to_string()),
        Just("/src/bar.erl".to_string()),
    ]
}

/// Generate a `Form::Record` or `Form::NativeRecord` with a small
/// name and field set so the records/callbacks/functions diff axes
/// get non-empty exercise in the property tests.
pub fn form_strategy() -> impl Strategy<Value = Form> {
    prop_oneof![
        // Record form
        (
            small_atom_strategy(),
            prop::collection::vec(small_atom_strategy(), 0..=3)
        )
            .prop_map(|(name, field_names)| {
                Form::Record {
                    name,
                    fields: field_names
                        .into_iter()
                        .map(|n| RecordFieldDecl {
                            name: n,
                            default: None,
                            field_type: None,
                            anno: Anno::default(),
                        })
                        .collect(),
                    anno: Anno::default(),
                }
            }),
        // NativeRecord form (EEP-79)
        (
            small_atom_strategy(),
            prop::collection::vec(small_atom_strategy(), 0..=3)
        )
            .prop_map(|(name, field_names)| {
                Form::NativeRecord {
                    name,
                    fields: field_names
                        .into_iter()
                        .map(|n| RecordFieldDecl {
                            name: n,
                            default: None,
                            field_type: None,
                            anno: Anno::default(),
                        })
                        .collect(),
                    anno: Anno::default(),
                }
            }),
        // Callback presence (-callback name/arity)
        (small_atom_strategy(), 0u32..=4).prop_map(|(name, arity)| Form::Spec {
            target: SpecTarget::Callback,
            name,
            arity,
            clauses: Vec::new(),
            anno: Anno::default(),
        }),
        // Function definition (presence only)
        (small_atom_strategy(), 0u32..=4).prop_map(|(name, arity)| Form::Function {
            name,
            arity,
            clauses: Vec::new(),
            anno: Anno::default(),
        }),
    ]
}

/// Behaviour-set generator: a small `BTreeSet<Atom>` drawn from the
/// `small_atom_strategy` alphabet, so equality collisions are common
/// and the diff is exercised on both "same" and "different" cases.
pub fn behaviour_set_strategy() -> impl Strategy<Value = std::collections::BTreeSet<Atom>> {
    prop::collection::btree_set(small_atom_strategy(), 0..4)
}

pub fn compiled_module_strategy() -> impl Strategy<Value = CompiledModule> {
    (
        module_strategy(),
        prop::collection::vec(export_strategy(), 0..6),
        prop::collection::vec(import_strategy(), 0..6),
        prop::collection::vec((small_atom_strategy(), term_strategy()), 0..6),
        prop::collection::vec((small_atom_strategy(), term_strategy()), 0..6),
        behaviour_set_strategy(),
        prop_oneof![Just(None), short_string_strategy().prop_map(Some)],
        prop_oneof![Just(None), short_string_strategy().prop_map(Some)],
        // abstract_form: None, empty list, or a small list of forms so
        // the records / callbacks / functions axes get non-trivial exercise.
        prop_oneof![
            Just(None),
            Just(Some(vec![])),
            prop::collection::vec(form_strategy(), 1..=4).prop_map(Some),
        ],
    )
        .prop_map(
            |(
                module,
                exports,
                imports,
                attributes,
                compile_info,
                behaviours,
                compiler_version,
                source,
                abstract_form,
            )| {
                CompiledModule {
                    module,
                    exports,
                    imports,
                    attributes,
                    compile_info,
                    behaviours,
                    compiler_version,
                    source,
                    abstract_form,
                }
            },
        )
}
