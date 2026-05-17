//! Property: `diff_modules(m, m)` is empty for any constructible
//! `CompiledModule m`.
//!
//! Per scope-doc Test strategy "idempotence". The generator covers
//! synthetic shapes (real BEAM bytes are exercised in
//! `tests/realfixture.rs`); together they cover the property over
//! both real and constructed inputs.

use proptest::prelude::*;

use rizer_beam_diff::{CompiledModule, diff_modules};
use rizer_beam_format::{Export, Import};
use rizer_etf::Term;
use rizer_symbols::{Atom, ModuleRef};

fn small_atom_strategy() -> impl Strategy<Value = Atom> {
    prop_oneof![
        Just("a".parse().unwrap()),
        Just("b".parse().unwrap()),
        Just("c".parse().unwrap()),
        Just("foo".parse().unwrap()),
        Just("bar".parse().unwrap()),
        Just("vsn".parse().unwrap()),
        Just("behaviour".parse().unwrap()),
        Just("gen_server".parse().unwrap()),
    ]
}

fn module_strategy() -> impl Strategy<Value = ModuleRef> {
    small_atom_strategy().prop_map(ModuleRef::Erlang)
}

fn term_strategy() -> impl Strategy<Value = Term> {
    prop_oneof![
        any::<u8>().prop_map(Term::SmallInteger),
        small_atom_strategy().prop_map(Term::Atom),
        Just(Term::Nil),
        // F-0003: include List shapes so attribute/compile_info values can
        // carry list-typed terms through the idempotence property.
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

fn export_strategy() -> impl Strategy<Value = Export> {
    (small_atom_strategy(), 0u32..=10, 0u32..=255).prop_map(|(name, arity, label)| Export {
        name,
        arity,
        label,
    })
}

fn import_strategy() -> impl Strategy<Value = Import> {
    (small_atom_strategy(), small_atom_strategy(), 0u32..=10).prop_map(|(module, name, arity)| {
        Import {
            module,
            name,
            arity,
        }
    })
}

fn compiled_module_strategy() -> impl Strategy<Value = CompiledModule> {
    (
        module_strategy(),
        prop::collection::vec(export_strategy(), 0..6),
        prop::collection::vec(import_strategy(), 0..6),
        prop::collection::vec((small_atom_strategy(), term_strategy()), 0..6),
        prop::collection::vec((small_atom_strategy(), term_strategy()), 0..6),
        // F-0023: include Some(vec![]) so the absform diff path is exercised.
        // Full Form generation isn't needed for the idempotence property; an
        // empty form list confirms diff_modules(m, m) is empty even when the
        // abstract_form branch is taken.
        prop_oneof![Just(None), Just(Some(vec![]))],
    )
        .prop_map(
            |(module, exports, imports, attributes, compile_info, abstract_form)| CompiledModule {
                module,
                exports,
                imports,
                attributes,
                compile_info,
                // Pre-extracted typed fields are validated at build
                // time from real BEAMs; the idempotence property is
                // structural and does not need to exercise them.
                behaviours: std::collections::BTreeSet::new(),
                otp_release: None,
                source: None,
                abstract_form,
            },
        )
}

proptest! {
    // Bounded run count so the test stays well inside any default
    // budget; the property is structural and a small-N sweep is enough.
    #![proptest_config(ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    })]

    #[test]
    fn diff_self_is_empty(m in compiled_module_strategy()) {
        let d = diff_modules(&m, &m);
        prop_assert!(d.is_empty(), "diff_modules(m, m) must be empty");
    }
}
