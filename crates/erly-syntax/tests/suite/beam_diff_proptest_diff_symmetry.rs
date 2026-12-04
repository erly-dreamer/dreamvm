//! Property: symmetry inversion across the diff axes this file asserts.
//!
//! `diff_modules(a, b).exports.added == diff_modules(b, a).exports.removed`
//! and likewise for `removed`, and per-axis for imports, behaviours,
//! attributes (including changed-value payloads), compile info (including
//! one-sided presence and the options axis), and the absform sub-diffs
//! (added/removed plus changed-record projections). Module identity is
//! intentionally excluded: `ModuleDiff::module_name` is derived from the
//! inputs' own `ModuleRef`s and is exercised by the unit suite.
//!
//! Per scope-doc Test strategy "symmetry-inversion property."
//! The generator reuses the shared `compiled_module_strategy` from
//! `super::beam_diff_common`, which produces non-trivial values for
//! behaviours, compiler_version, source, and abstract_form so the
//! symmetry properties are exercised across the axes below.

use super::beam_diff_common as common;

use proptest::prelude::*;

use erly_syntax::beam_diff::diff_modules;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    })]

    #[test]
    fn diff_symmetry_exports(a in common::compiled_module_strategy(), b in common::compiled_module_strategy()) {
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
    fn diff_symmetry_imports(a in common::compiled_module_strategy(), b in common::compiled_module_strategy()) {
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
    fn diff_symmetry_behaviours(a in common::compiled_module_strategy(), b in common::compiled_module_strategy()) {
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
    fn diff_symmetry_attributes(a in common::compiled_module_strategy(), b in common::compiled_module_strategy()) {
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
    fn diff_symmetry_compile_info(a in common::compiled_module_strategy(), b in common::compiled_module_strategy()) {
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
            prop_assert_eq!(
                &ab_diff.right, &ba_diff.left,
                "compile_info.other[{}].right(a,b) must equal .left(b,a)",
                k.as_str()
            );
        }
        // The typed compile-info axes must agree on presence under both
        // orderings: a difference visible in one direction must be visible
        // in the other.
        prop_assert_eq!(
            ab.compile_info.compiler_version_changed.is_some(),
            ba.compile_info.compiler_version_changed.is_some(),
            "compiler_version_changed presence must be order-independent"
        );
        prop_assert_eq!(
            ab.compile_info.source_changed.is_some(),
            ba.compile_info.source_changed.is_some(),
            "source_changed presence must be order-independent"
        );
        prop_assert_eq!(
            ab.compile_info.options_changed.is_some(),
            ba.compile_info.options_changed.is_some(),
            "options_changed presence must be order-independent"
        );
        // compiler_version_changed: when both sides differ the pair is
        // symmetric (left, right) vs (right, left).
        if let (Some((l_cv, r_cv)), Some((bl_cv, br_cv))) = (
            &ab.compile_info.compiler_version_changed,
            &ba.compile_info.compiler_version_changed,
        ) {
            prop_assert_eq!(l_cv, br_cv, "compiler_version_changed left(a,b) == right(b,a)");
            prop_assert_eq!(r_cv, bl_cv, "compiler_version_changed right(a,b) == left(b,a)");
        }
        // source_changed follows the same symmetry.
        if let (Some((l_s, r_s)), Some((bl_s, br_s))) = (
            &ab.compile_info.source_changed,
            &ba.compile_info.source_changed,
        ) {
            prop_assert_eq!(l_s, br_s, "source_changed left(a,b) == right(b,a)");
            prop_assert_eq!(r_s, bl_s, "source_changed right(a,b) == left(b,a)");
        }
        // options_changed too, over the term-list payloads.
        if let (Some((l_o, r_o)), Some((bl_o, br_o))) = (
            &ab.compile_info.options_changed,
            &ba.compile_info.options_changed,
        ) {
            prop_assert_eq!(l_o, br_o, "options_changed left(a,b) == right(b,a)");
            prop_assert_eq!(r_o, bl_o, "options_changed right(a,b) == left(b,a)");
        }
    }

    #[test]
    fn diff_symmetry_absform_records(
        a in common::compiled_module_strategy(),
        b in common::compiled_module_strategy()
    ) {
        let ab = diff_modules(&a, &b);
        let ba = diff_modules(&b, &a);
        // The absform axis is populated only when BOTH inputs carry an
        // abstract form, so its presence must be order-independent.
        prop_assert_eq!(
            ab.absform.is_some(),
            ba.absform.is_some(),
            "absform presence must be order-independent"
        );
        if let (Some(ab_abs), Some(ba_abs)) = (&ab.absform, &ba.absform) {
            prop_assert_eq!(
                &ab_abs.records.added, &ba_abs.records.removed,
                "records.added(a,b) must equal records.removed(b,a)"
            );
            prop_assert_eq!(
                &ab_abs.records.removed, &ba_abs.records.added,
                "records.removed(a,b) must equal records.added(b,a)"
            );
            prop_assert_eq!(
                ab_abs.records.changed.keys().collect::<Vec<_>>(),
                ba_abs.records.changed.keys().collect::<Vec<_>>(),
                "records.changed key set must be order-independent"
            );
            for (name, ab_diff) in &ab_abs.records.changed {
                let ba_diff = &ba_abs.records.changed[name];
                prop_assert_eq!(
                    &ab_diff.added, &ba_diff.removed,
                    "records.changed[{}].added(a,b) must equal .removed(b,a)",
                    name.as_str()
                );
                prop_assert_eq!(
                    &ab_diff.removed, &ba_diff.added,
                    "records.changed[{}].removed(a,b) must equal .added(b,a)",
                    name.as_str()
                );
                prop_assert_eq!(
                    ab_diff.reordered, ba_diff.reordered,
                    "records.changed[{}].reordered must be order-independent",
                    name.as_str()
                );
            }
        }
    }

    #[test]
    fn diff_symmetry_absform_callbacks(
        a in common::compiled_module_strategy(),
        b in common::compiled_module_strategy()
    ) {
        let ab = diff_modules(&a, &b);
        let ba = diff_modules(&b, &a);
        prop_assert_eq!(
            ab.absform.is_some(),
            ba.absform.is_some(),
            "absform presence must be order-independent"
        );
        if let (Some(ab_abs), Some(ba_abs)) = (&ab.absform, &ba.absform) {
            prop_assert_eq!(
                &ab_abs.callbacks_present.added, &ba_abs.callbacks_present.removed,
                "callbacks_present.added(a,b) must equal callbacks_present.removed(b,a)"
            );
            prop_assert_eq!(
                &ab_abs.callbacks_present.removed, &ba_abs.callbacks_present.added,
                "callbacks_present.removed(a,b) must equal callbacks_present.added(b,a)"
            );
        }
    }

    #[test]
    fn diff_symmetry_absform_functions(
        a in common::compiled_module_strategy(),
        b in common::compiled_module_strategy()
    ) {
        let ab = diff_modules(&a, &b);
        let ba = diff_modules(&b, &a);
        prop_assert_eq!(
            ab.absform.is_some(),
            ba.absform.is_some(),
            "absform presence must be order-independent"
        );
        if let (Some(ab_abs), Some(ba_abs)) = (&ab.absform, &ba.absform) {
            prop_assert_eq!(
                &ab_abs.functions_present.added, &ba_abs.functions_present.removed,
                "functions_present.added(a,b) must equal functions_present.removed(b,a)"
            );
            prop_assert_eq!(
                &ab_abs.functions_present.removed, &ba_abs.functions_present.added,
                "functions_present.removed(a,b) must equal functions_present.added(b,a)"
            );
        }
    }
}
