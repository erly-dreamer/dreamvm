//! Property-test invariants on `diff_specs` and the lattice subtype predicate.
//!
//! Per scope doc Test strategy: reflexivity (diff against self is
//! `Unchanged` / empty deltas), inversion (a narrower verdict on
//! `(a, b)` flips to wider on `(b, a)`), and subtyping reflexivity.
//!
//! The constructed-input strategies stay synthetic (atoms, integers,
//! small unions, small tuples). Exhaustive coverage of every
//! `TypeExpr` variant lives upstream in rizer-erl-ast's parse-side
//! oracle; here we exercise the diff predicate on shapes the
//! classification matrix actually decides.

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use rizer_erl_ast::{Anno, FunctionType, ListKind, TypeExpr};
use rizer_spec::{Spec, SpecDb};
use rizer_spec_diff::{FunctionSpecDiff, diff_specs};
use rizer_spec_lower::{TypeCtx, TypeParamScope, lower_type_expr};
use rizer_symbols::{Atom, FunctionRef, ModuleRef};
use rizer_types::is_subtype as lattice_is_subtype;

fn small_atom_strategy() -> impl Strategy<Value = Atom> {
    prop_oneof![
        Just("a".parse().unwrap()),
        Just("b".parse().unwrap()),
        Just("ok".parse().unwrap()),
        Just("error".parse().unwrap()),
        Just("undefined".parse().unwrap()),
    ]
}

fn module_strategy() -> impl Strategy<Value = ModuleRef> {
    small_atom_strategy().prop_map(ModuleRef::Erlang)
}

/// A small synthetic type-expression. Stays shallow on purpose --
/// the predicate is recursive but proptest already exercises enough
/// shapes at small depth for the invariants below.
fn type_expr_strategy() -> impl Strategy<Value = TypeExpr> {
    let leaf = prop_oneof![
        // Atom literal
        small_atom_strategy().prop_map(|name| TypeExpr::Atom {
            value: name,
            anno: Anno::default(),
        }),
        // Integer literal
        any::<i32>().prop_map(|v| TypeExpr::Integer {
            value: i64::from(v),
            anno: Anno::default(),
        }),
        // Small built-in calls
        prop::sample::select(vec![
            "any",
            "none",
            "integer",
            "non_neg_integer",
            "pos_integer",
            "atom",
            "binary",
            "bitstring",
            "list",
            "nil",
        ])
        .prop_map(|name| TypeExpr::Call {
            module: None,
            name: name.parse().unwrap(),
            args: vec![],
            anno: Anno::default(),
        }),
    ];

    leaf.prop_recursive(2, 6, 3, |inner| {
        prop_oneof![
            // List
            inner.clone().prop_map(|t| TypeExpr::List {
                element: Box::new(t),
                list_kind: ListKind::Proper,
                anno: Anno::default(),
            }),
            // Small tuple
            prop::collection::vec(inner.clone(), 0..3).prop_map(|elements| TypeExpr::Tuple {
                elements,
                anno: Anno::default(),
            }),
            // Small union
            prop::collection::vec(inner, 1..3).prop_map(|variants| TypeExpr::Union {
                variants,
                anno: Anno::default(),
            }),
        ]
    })
}

fn function_type_strategy() -> impl Strategy<Value = FunctionType> {
    (
        prop::collection::vec(type_expr_strategy(), 0..3),
        type_expr_strategy(),
    )
        .prop_map(|(args, result)| FunctionType {
            args,
            result,
            constraints: vec![],
            anno: Anno::default(),
        })
}

fn spec_strategy(home: ModuleRef) -> impl Strategy<Value = Spec> {
    (
        small_atom_strategy(),
        0u8..=3,
        prop::collection::vec(function_type_strategy(), 1..2),
    )
        .prop_map(move |(name, arity, clauses)| Spec {
            function: FunctionRef::new(home.clone(), name, arity),
            clauses,
            anno: Anno::default(),
        })
}

fn spec_db_strategy() -> impl Strategy<Value = SpecDb> {
    module_strategy()
        .prop_flat_map(|home| {
            (
                Just(home.clone()),
                prop::collection::vec(spec_strategy(home), 0..4),
            )
        })
        .prop_map(|(home, specs)| {
            let mut map = BTreeMap::new();
            for s in specs {
                map.insert(s.function.clone(), s);
            }
            SpecDb {
                module: home,
                specs: map,
                types: BTreeMap::new(),
                callbacks: BTreeMap::new(),
                optional_callbacks: BTreeSet::new(),
                exported_types: BTreeSet::new(),
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    })]

    /// Reflexivity on the full diff: diffing a SpecDb against itself
    /// produces `Unchanged` for every per-function entry, and empty
    /// added / removed sets on the membership-shaped axes.
    #[test]
    fn diff_self_unchanged(db in spec_db_strategy()) {
        let d = diff_specs(&db, &db);
        for (key, verdict) in &d.functions {
            prop_assert!(
                matches!(verdict, FunctionSpecDiff::Unchanged),
                "function {key:?}: expected Unchanged, got {verdict:?}",
            );
        }
        prop_assert!(d.optional_callbacks.added.is_empty());
        prop_assert!(d.optional_callbacks.removed.is_empty());
        prop_assert!(d.exported_types.added.is_empty());
        prop_assert!(d.exported_types.removed.is_empty());
    }

    /// Subtyping reflexivity: any constructible TypeExpr is a subtype
    /// of itself under the lattice predicate.
    #[test]
    fn subtype_reflexivity(t in type_expr_strategy()) {
        let ctx = TypeCtx::new();
        let scope = TypeParamScope::new();
        let lt = lower_type_expr(&ctx, &t, &scope);
        prop_assert!(lattice_is_subtype(&ctx, lt, lt));
    }

    /// Inversion on the narrow / widen axis. If `diff_specs(a, b)`
    /// classifies a function as ReturnNarrowed (or any other
    /// narrowing variant), `diff_specs(b, a)` must classify the same
    /// function as the corresponding widening variant. Symmetric for
    /// the widening direction.
    #[test]
    fn narrow_widen_inversion(
        a in spec_db_strategy(),
        b in spec_db_strategy(),
    ) {
        let ab = diff_specs(&a, &b);
        let ba = diff_specs(&b, &a);
        for (key, ab_verdict) in &ab.functions {
            let ba_verdict = ba.functions.get(key).expect("function present in flipped diff");
            let expected_flipped = match ab_verdict {
                FunctionSpecDiff::ReturnNarrowed => Some(FunctionSpecDiff::ReturnWidened),
                FunctionSpecDiff::ReturnWidened => Some(FunctionSpecDiff::ReturnNarrowed),
                FunctionSpecDiff::ParameterNarrowed => Some(FunctionSpecDiff::ParameterWidened),
                FunctionSpecDiff::ParameterWidened => Some(FunctionSpecDiff::ParameterNarrowed),
                FunctionSpecDiff::BothNarrowed => Some(FunctionSpecDiff::BothWidened),
                FunctionSpecDiff::BothWidened => Some(FunctionSpecDiff::BothNarrowed),
                _ => None,
            };
            if let Some(want) = expected_flipped {
                let label = format!("inversion failed on {key:?}");
                prop_assert_eq!(ba_verdict.clone(), want, "{}", label);
            }
        }
    }
}
