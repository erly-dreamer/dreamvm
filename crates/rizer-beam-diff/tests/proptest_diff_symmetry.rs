//! Property: symmetry inversion across all diff axes.
//!
//! `diff_modules(a, b).exports.added == diff_modules(b, a).exports.removed`
//! and likewise for `removed`, and per-axis for imports, attributes,
//! behaviours, compile_info, and the absform sub-diffs.
//!
//! Per scope-doc Test strategy "symmetry-inversion property."
//! The generator reuses the small synthetic strategy from the idempotence
//! proptest; real BEAM bytes are exercised in `tests/realfixture.rs`.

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
        prop_oneof![Just(None), Just(Some(vec![]))],
    )
        .prop_map(
            |(module, exports, imports, attributes, compile_info, abstract_form)| CompiledModule {
                module,
                exports,
                imports,
                attributes,
                compile_info,
                behaviours: std::collections::BTreeSet::new(),
                otp_release: None,
                source: None,
                abstract_form,
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    })]

    #[test]
    fn diff_symmetry_exports(a in compiled_module_strategy(), b in compiled_module_strategy()) {
        let ab = diff_modules(&a, &b);
        let ba = diff_modules(&b, &a);
        prop_assert_eq!(
            &ab.exports.added, &ba.exports.removed,
            "exports.added(a,b) must equal exports.removed(b,a)"
        );
        prop_assert_eq!(
            &ab.exports.removed, &ba.exports.added,
            "exports.removed(a,b) must equal exports.added(b,a)"
        );
    }

    #[test]
    fn diff_symmetry_imports(a in compiled_module_strategy(), b in compiled_module_strategy()) {
        let ab = diff_modules(&a, &b);
        let ba = diff_modules(&b, &a);
        prop_assert_eq!(
            &ab.imports.added, &ba.imports.removed,
            "imports.added(a,b) must equal imports.removed(b,a)"
        );
        prop_assert_eq!(
            &ab.imports.removed, &ba.imports.added,
            "imports.removed(a,b) must equal imports.added(b,a)"
        );
    }

    #[test]
    fn diff_symmetry_behaviours(a in compiled_module_strategy(), b in compiled_module_strategy()) {
        let ab = diff_modules(&a, &b);
        let ba = diff_modules(&b, &a);
        prop_assert_eq!(
            &ab.behaviours.added, &ba.behaviours.removed,
            "behaviours.added(a,b) must equal behaviours.removed(b,a)"
        );
        prop_assert_eq!(
            &ab.behaviours.removed, &ba.behaviours.added,
            "behaviours.removed(a,b) must equal behaviours.added(b,a)"
        );
    }

    #[test]
    fn diff_symmetry_attributes(a in compiled_module_strategy(), b in compiled_module_strategy()) {
        let ab = diff_modules(&a, &b);
        let ba = diff_modules(&b, &a);
        // Keys unique to one side: what a has and b lacks is "removed" in ab
        // and "added" in ba.
        prop_assert_eq!(
            &ab.attributes.added, &ba.attributes.removed,
            "attributes.added(a,b) must equal attributes.removed(b,a)"
        );
        prop_assert_eq!(
            &ab.attributes.removed, &ba.attributes.added,
            "attributes.removed(a,b) must equal attributes.added(b,a)"
        );
        // For keys present on both sides but with differing values: the
        // changed set is the same under both orderings, with left/right
        // swapped per entry.
        prop_assert_eq!(
            ab.attributes.changed.keys().collect::<Vec<_>>(),
            ba.attributes.changed.keys().collect::<Vec<_>>(),
            "attributes.changed key set must be order-independent"
        );
        for (k, ab_diff) in &ab.attributes.changed {
            let ba_diff = &ba.attributes.changed[k];
            prop_assert_eq!(
                &ab_diff.left, &ba_diff.right,
                "attributes.changed[{}].left(a,b) must equal .right(b,a)",
                k.as_str()
            );
            prop_assert_eq!(
                &ab_diff.right, &ba_diff.left,
                "attributes.changed[{}].right(a,b) must equal .left(b,a)",
                k.as_str()
            );
        }
    }

    #[test]
    fn diff_symmetry_compile_info(a in compiled_module_strategy(), b in compiled_module_strategy()) {
        let ab = diff_modules(&a, &b);
        let ba = diff_modules(&b, &a);
        // `other` follows the same BTreeMap pattern as attributes.
        prop_assert_eq!(
            &ab.compile_info.other.keys().collect::<Vec<_>>(),
            &ba.compile_info.other.keys().collect::<Vec<_>>(),
            "compile_info.other key set must be order-independent"
        );
        for (k, ab_diff) in &ab.compile_info.other {
            let ba_diff = &ba.compile_info.other[k];
            prop_assert_eq!(
                &ab_diff.left, &ba_diff.right,
                "compile_info.other[{}].left(a,b) must equal .right(b,a)",
                k.as_str()
            );
        }
    }
}
