//! Diff two [`CompiledModule`] values axis by axis and produce a
//! [`ModuleDiff`].
//!
//! Total over both inputs. No errors: because both inputs were
//! constructed successfully, the diff itself cannot fail. Each axis is
//! computed independently; the order below matches the field order in
//! [`ModuleDiff`].

use std::collections::{BTreeMap, BTreeSet};

use crate::erl_ast::{Form, SpecTarget};
use erly_etf::Term;
use erly_symbols::{Atom, FunctionRef, ModuleRef};

use crate::beam_diff::types::{
    AbsformDiff, AttributeValueDiff, AttributesDiff, BehavioursDiff, CallbacksPresenceDiff,
    CompileInfoDiff, CompiledModule, ExportsDiff, FunctionsPresenceDiff, ImportsDiff, ModuleDiff,
    ModuleNameDiff, RecordFieldsDiff, RecordsDiff,
};

/// See [`crate::beam_diff::diff_modules`] for the public-surface contract.
pub(crate) fn diff_modules(left: &CompiledModule, right: &CompiledModule) -> ModuleDiff {
    let module_name = if left.module == right.module {
        ModuleNameDiff::Same(left.module.clone())
    } else {
        ModuleNameDiff::Changed {
            left: left.module.clone(),
            right: right.module.clone(),
        }
    };

    let exports = diff_exports(&left.module, &left.exports, &right.module, &right.exports);
    let imports = diff_imports(&left.imports, &right.imports);
    let attributes = diff_attributes(&left.attributes, &right.attributes);
    let behaviours = diff_behaviours(&left.behaviours, &right.behaviours);
    let compile_info = diff_compile_info(left, right);

    let absform = match (&left.abstract_form, &right.abstract_form) {
        (Some(l), Some(r)) => Some(diff_absform(&left.module, l, &right.module, r)),
        _ => None,
    };

    ModuleDiff {
        module_name,
        exports,
        imports,
        attributes,
        behaviours,
        compile_info,
        absform,
    }
}

// ---------------------------------------------------------------------------
// Exports / imports
// ---------------------------------------------------------------------------

/// Convert a `Vec<Export>` into a `BTreeSet<FunctionRef>`.
///
/// Exports whose arity overflows `u8` (the [`FunctionRef`] arity
/// bound, matching OTP's documented 255 limit) are silently dropped.
/// In practice, BEAM exports do not exceed `u8::MAX`; the input
/// `arity: u32` is `u32` only because the wire format is. Including
/// such entries would force a synthetic `u8` truncation that hid the
/// overflow in the diff result.
fn exports_to_set(home: &ModuleRef, exports: &[erly_beam::Export]) -> BTreeSet<FunctionRef> {
    let mut out = BTreeSet::new();
    for e in exports {
        if let Ok(arity) = u8::try_from(e.arity) {
            out.insert(FunctionRef::new(home.clone(), e.name.clone(), arity));
        }
    }
    out
}

/// Convert a `Vec<Import>` into a `BTreeSet<FunctionRef>` keyed on
/// the *imported* module (not the home module).
///
/// Like [`exports_to_set`], rows whose arity overflows `u8` are
/// silently dropped: OTP-valid bytecode cannot carry them.
fn imports_to_set(imports: &[erly_beam::Import]) -> BTreeSet<FunctionRef> {
    let mut out = BTreeSet::new();
    for i in imports {
        if let Ok(arity) = u8::try_from(i.arity) {
            let module = ModuleRef::from_atom(&i.module);
            out.insert(FunctionRef::new(module, i.name.clone(), arity));
        }
    }
    out
}

fn diff_exports(
    left_module: &ModuleRef,
    left: &[erly_beam::Export],
    right_module: &ModuleRef,
    right: &[erly_beam::Export],
) -> ExportsDiff {
    let l = exports_to_set(left_module, left);
    let r = exports_to_set(right_module, right);
    ExportsDiff {
        added: r.difference(&l).cloned().collect(),
        removed: l.difference(&r).cloned().collect(),
    }
}

fn diff_imports(left: &[erly_beam::Import], right: &[erly_beam::Import]) -> ImportsDiff {
    let l = imports_to_set(left);
    let r = imports_to_set(right);
    ImportsDiff {
        added: r.difference(&l).cloned().collect(),
        removed: l.difference(&r).cloned().collect(),
    }
}

// ---------------------------------------------------------------------------
// Attributes
// ---------------------------------------------------------------------------

/// Group a proplist into a `BTreeMap<&Atom, Vec<&Term>>` so comparison
/// can run per key.
///
/// Multiplicity is retained, and the values under each key keep the
/// order the chunks were decoded in; the diff compares each key's
/// value vector as an ordered sequence, so a same-key permutation
/// counts as changed (cross-key interleaving is ignored).
fn group_proplist(entries: &[(Atom, Term)]) -> BTreeMap<&Atom, Vec<&Term>> {
    let mut out: BTreeMap<&Atom, Vec<&Term>> = BTreeMap::new();
    for (k, v) in entries {
        out.entry(k).or_default().push(v);
    }
    out
}

fn clone_terms(terms: &[&Term]) -> Vec<Term> {
    terms.iter().map(|term| (*term).clone()).collect()
}

fn diff_attributes(left: &[(Atom, Term)], right: &[(Atom, Term)]) -> AttributesDiff {
    let l = group_proplist(left);
    let r = group_proplist(right);
    let mut diff = AttributesDiff::default();

    for (k, lv) in &l {
        match r.get(k) {
            Some(rv) if rv == lv => {}
            Some(rv) => {
                diff.changed.insert(
                    (*k).clone(),
                    AttributeValueDiff {
                        left: clone_terms(lv),
                        right: clone_terms(rv),
                    },
                );
            }
            None => {
                diff.removed.insert((*k).clone(), clone_terms(lv));
            }
        }
    }
    for (k, rv) in &r {
        if !l.contains_key(k) {
            diff.added.insert((*k).clone(), clone_terms(rv));
        }
    }
    diff
}

// ---------------------------------------------------------------------------
// Behaviours
// ---------------------------------------------------------------------------

/// Diff two pre-extracted behaviour sets.
///
/// Validation of the underlying proplist shape (`Term::Atom` or proper
/// list of atoms) happens at construction time in `build.rs`; by the
/// time we reach the diff, the sets are guaranteed well-formed.
fn diff_behaviours(left: &BTreeSet<Atom>, right: &BTreeSet<Atom>) -> BehavioursDiff {
    let added = right.difference(left).cloned().collect();
    let removed = left.difference(right).cloned().collect();
    BehavioursDiff {
        old_members: left.clone(),
        new_members: right.clone(),
        added,
        removed,
    }
}

// ---------------------------------------------------------------------------
// Compile info
// ---------------------------------------------------------------------------

fn diff_compile_info(left: &CompiledModule, right: &CompiledModule) -> CompileInfoDiff {
    let l = group_proplist(&left.compile_info);
    let r = group_proplist(&right.compile_info);

    let mut diff = CompileInfoDiff::default();

    // Named string fields are pre-extracted at build time and validated
    // there; both-sides-present + values differ flips the typed
    // *_changed slot. A one-sided presence falls through the raw walk
    // below into `other`, preserving the "key disappeared / appeared"
    // signal callers already rely on.
    if let (Some(ls), Some(rs)) = (&left.compiler_version, &right.compiler_version)
        && ls != rs
    {
        diff.compiler_version_changed = Some((ls.clone(), rs.clone()));
    }
    if let (Some(ls), Some(rs)) = (&left.source, &right.source)
        && ls != rs
    {
        diff.source_changed = Some((ls.clone(), rs.clone()));
    }

    for (k, lv) in &l {
        let key_str = k.as_str();
        match r.get(k) {
            Some(rv) if rv == lv => {}
            Some(rv) => match key_str {
                // Both sides present + differ: the typed-field comparison
                // above populated `compiler_version_changed` /
                // `source_changed` for a first-occurrence string change.
                // The convenience fields carry only the first decoded
                // value, so a difference confined to later occurrences of
                // the key would otherwise be invisible and the whole
                // diff could report empty; route the named sequence
                // through `other` whenever the typed slot stayed silent,
                // or whenever the occurrences after the first also
                // differ alongside a reported first-string change.
                "version" | "source" => {
                    let typed_silent = if key_str == "version" {
                        diff.compiler_version_changed.is_none()
                    } else {
                        diff.source_changed.is_none()
                    };
                    let tails_differ = lv.get(1..) != rv.get(1..);
                    if typed_silent || tails_differ {
                        diff.other.insert(
                            (*k).clone(),
                            AttributeValueDiff {
                                left: clone_terms(lv),
                                right: clone_terms(rv),
                            },
                        );
                    }
                }
                "options" => {
                    diff.options_changed = Some((clone_terms(lv), clone_terms(rv)));
                }
                _ => {
                    diff.other.insert(
                        (*k).clone(),
                        AttributeValueDiff {
                            left: clone_terms(lv),
                            right: clone_terms(rv),
                        },
                    );
                }
            },
            None => {
                // One-sided: every key (including the named ones) flows
                // into `other` so the loss is visible.
                diff.other.insert(
                    (*k).clone(),
                    AttributeValueDiff {
                        left: clone_terms(lv),
                        right: Vec::new(),
                    },
                );
            }
        }
    }
    for (k, rv) in &r {
        if !l.contains_key(k) {
            diff.other.insert(
                (*k).clone(),
                AttributeValueDiff {
                    left: Vec::new(),
                    right: clone_terms(rv),
                },
            );
        }
    }
    diff
}

// ---------------------------------------------------------------------------
// Absform
// ---------------------------------------------------------------------------

fn diff_absform(
    left_module: &ModuleRef,
    left: &[Form],
    right_module: &ModuleRef,
    right: &[Form],
) -> AbsformDiff {
    let left = project_absform(left_module, left);
    let right = project_absform(right_module, right);
    AbsformDiff {
        records: diff_records(&left.records, &right.records),
        callbacks_present: diff_callbacks(&left.callbacks, &right.callbacks),
        functions_present: diff_functions(&left.functions, &right.functions),
    }
}

#[derive(Default)]
struct AbsformProjection {
    records: BTreeMap<Atom, Vec<Atom>>,
    callbacks: BTreeSet<FunctionRef>,
    functions: BTreeSet<FunctionRef>,
}

/// Extract records, callbacks, and functions in one form traversal.
///
/// Record field names retain source order. Callback and function arities
/// outside `FunctionRef`'s `u8` range are omitted as before.
fn project_absform(home: &ModuleRef, forms: &[Form]) -> AbsformProjection {
    let mut out = AbsformProjection::default();
    for form in forms {
        match form {
            Form::Record { name, fields, .. } | Form::NativeRecord { name, fields, .. } => {
                out.records.insert(
                    name.clone(),
                    fields.iter().map(|field| field.name.clone()).collect(),
                );
            }
            Form::Spec {
                target: SpecTarget::Callback,
                name,
                arity,
                ..
            } => {
                if let Ok(arity) = u8::try_from(*arity) {
                    out.callbacks
                        .insert(FunctionRef::new(home.clone(), name.clone(), arity));
                }
            }
            Form::Function { name, arity, .. } => {
                if let Ok(arity) = u8::try_from(*arity) {
                    out.functions
                        .insert(FunctionRef::new(home.clone(), name.clone(), arity));
                }
            }
            _ => {}
        }
    }
    out
}

fn diff_records(
    left: &BTreeMap<Atom, Vec<Atom>>,
    right: &BTreeMap<Atom, Vec<Atom>>,
) -> RecordsDiff {
    let mut diff = RecordsDiff::default();

    for (name, left_fields) in left {
        match right.get(name) {
            None => {
                diff.removed.insert(name.clone());
            }
            Some(right_fields) => {
                if let Some(field_diff) = compare_record_fields(left_fields, right_fields) {
                    diff.changed.insert(name.clone(), field_diff);
                }
            }
        }
    }
    for name in right.keys() {
        if !left.contains_key(name) {
            diff.added.insert(name.clone());
        }
    }
    diff
}

/// Compare two ordered field-name lists for the same record.
///
/// Returns `None` when the lists are equal (no diff). Otherwise the
/// `RecordFieldsDiff` carries the set difference plus the `reordered`
/// flag: `reordered = true` iff the fields surviving on both sides
/// appear in a different relative order (OTP records are positionally
/// indexed, so a reorder can break callers that use the affected
/// positions). The flag is computed
/// from the common-field subsequences independently of membership
/// changes, so a mixed edit that also reorders survivors is reported.
fn compare_record_fields(left: &[Atom], right: &[Atom]) -> Option<RecordFieldsDiff> {
    if left == right {
        return None;
    }
    let l_set: BTreeSet<&Atom> = left.iter().collect();
    let r_set: BTreeSet<&Atom> = right.iter().collect();
    let common: BTreeSet<&Atom> = l_set.intersection(&r_set).copied().collect();
    let l_survivors: Vec<&Atom> = left.iter().filter(|a| common.contains(a)).collect();
    let r_survivors: Vec<&Atom> = right.iter().filter(|a| common.contains(a)).collect();
    let reordered = l_survivors != r_survivors;
    let added: BTreeSet<Atom> = r_set.difference(&l_set).map(|a| (*a).clone()).collect();
    let removed: BTreeSet<Atom> = l_set.difference(&r_set).map(|a| (*a).clone()).collect();
    Some(RecordFieldsDiff {
        added,
        removed,
        reordered,
    })
}

fn diff_callbacks(
    left: &BTreeSet<FunctionRef>,
    right: &BTreeSet<FunctionRef>,
) -> CallbacksPresenceDiff {
    CallbacksPresenceDiff {
        added: right.difference(left).cloned().collect(),
        removed: left.difference(right).cloned().collect(),
    }
}

fn diff_functions(
    left: &BTreeSet<FunctionRef>,
    right: &BTreeSet<FunctionRef>,
) -> FunctionsPresenceDiff {
    FunctionsPresenceDiff {
        added: right.difference(left).cloned().collect(),
        removed: left.difference(right).cloned().collect(),
    }
}

// ---------------------------------------------------------------------------
// Inline tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erl_ast::{Anno, RecordFieldDecl};
    use erly_etf::Term;
    use erly_symbols::{Atom, ModuleRef};

    fn module() -> ModuleRef {
        ModuleRef::Erlang(Atom::known("m"))
    }

    fn empty_module() -> CompiledModule {
        CompiledModule {
            module: module(),
            exports: Vec::new(),
            imports: Vec::new(),
            attributes: Vec::new(),
            compile_info: Vec::new(),
            behaviours: BTreeSet::new(),
            compiler_version: None,
            source: None,
            abstract_form: None,
        }
    }

    fn export(name: &str, arity: u32) -> erly_beam::Export {
        erly_beam::Export {
            name: Atom::known(name),
            arity,
            label: 1,
        }
    }

    fn import(m: &str, name: &str, arity: u32) -> erly_beam::Import {
        erly_beam::Import {
            module: Atom::known(m),
            name: Atom::known(name),
            arity,
        }
    }

    fn fref(home: ModuleRef, name: &str, arity: u8) -> FunctionRef {
        FunctionRef::new(home, Atom::known(name), arity)
    }

    // -----------------------------------------------------------------
    // Empty inputs
    // -----------------------------------------------------------------

    #[test]
    fn empty_modules_diff_to_empty() {
        let d = diff_modules(&empty_module(), &empty_module());
        assert!(d.is_empty());
    }

    // -----------------------------------------------------------------
    // Module name
    // -----------------------------------------------------------------

    #[test]
    fn module_name_same_when_equal() {
        let d = diff_modules(&empty_module(), &empty_module());
        assert!(matches!(d.module_name, ModuleNameDiff::Same(_)));
    }

    #[test]
    fn module_name_changed_when_different() {
        let mut left = empty_module();
        let mut right = empty_module();
        left.module = ModuleRef::Erlang(Atom::known("m1"));
        right.module = ModuleRef::Erlang(Atom::known("m2"));
        let d = diff_modules(&left, &right);
        match d.module_name {
            ModuleNameDiff::Changed { left: l, right: r } => {
                assert_eq!(l, ModuleRef::Erlang(Atom::known("m1")));
                assert_eq!(r, ModuleRef::Erlang(Atom::known("m2")));
            }
            other => panic!("expected Changed, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------
    // Exports
    // -----------------------------------------------------------------

    #[test]
    fn exports_added_only() {
        let mut right = empty_module();
        right.exports = vec![export("f", 1)];
        let d = diff_modules(&empty_module(), &right);
        assert_eq!(d.exports.added.len(), 1);
        assert!(d.exports.added.contains(&fref(module(), "f", 1)));
        assert!(d.exports.removed.is_empty());
    }

    #[test]
    fn exports_removed_only() {
        let mut left = empty_module();
        left.exports = vec![export("f", 1)];
        let d = diff_modules(&left, &empty_module());
        assert_eq!(d.exports.removed.len(), 1);
        assert!(d.exports.removed.contains(&fref(module(), "f", 1)));
    }

    #[test]
    fn exports_arity_change_remove_plus_add() {
        let mut left = empty_module();
        left.exports = vec![export("f", 1)];
        let mut right = empty_module();
        right.exports = vec![export("f", 2)];
        let d = diff_modules(&left, &right);
        assert!(d.exports.added.contains(&fref(module(), "f", 2)));
        assert!(d.exports.removed.contains(&fref(module(), "f", 1)));
    }

    #[test]
    fn exports_arity_overflow_silently_dropped() {
        // Arity 256 cannot fit u8 -- entry is excluded, so the diff is empty.
        let mut left = empty_module();
        left.exports = vec![export("f", 256)];
        let d = diff_modules(&left, &empty_module());
        assert!(d.exports.removed.is_empty());
    }

    // -----------------------------------------------------------------
    // Imports
    // -----------------------------------------------------------------

    #[test]
    fn imports_added_and_removed() {
        let mut left = empty_module();
        left.imports = vec![import("lists", "reverse", 1)];
        let mut right = empty_module();
        right.imports = vec![import("lists", "append", 2)];
        let d = diff_modules(&left, &right);
        assert!(d.imports.added.contains(&fref(
            ModuleRef::Erlang(Atom::known("lists")),
            "append",
            2
        )));
        assert!(d.imports.removed.contains(&fref(
            ModuleRef::Erlang(Atom::known("lists")),
            "reverse",
            1
        )));
    }

    // -----------------------------------------------------------------
    // Attributes
    // -----------------------------------------------------------------

    #[test]
    fn attribute_added_only() {
        let mut right = empty_module();
        right.attributes = vec![(Atom::known("vsn"), Term::SmallInteger(1))];
        let d = diff_modules(&empty_module(), &right);
        assert!(d.attributes.added.contains_key(&Atom::known("vsn")));
        assert!(d.attributes.removed.is_empty());
        assert!(d.attributes.changed.is_empty());
    }

    #[test]
    fn attribute_removed_only() {
        let mut left = empty_module();
        left.attributes = vec![(Atom::known("vsn"), Term::SmallInteger(1))];
        let d = diff_modules(&left, &empty_module());
        assert!(d.attributes.removed.contains_key(&Atom::known("vsn")));
    }

    #[test]
    fn attribute_value_changed() {
        let mut left = empty_module();
        left.attributes = vec![(Atom::known("vsn"), Term::SmallInteger(1))];
        let mut right = empty_module();
        right.attributes = vec![(Atom::known("vsn"), Term::SmallInteger(2))];
        let d = diff_modules(&left, &right);
        assert!(d.attributes.changed.contains_key(&Atom::known("vsn")));
        let avd = &d.attributes.changed[&Atom::known("vsn")];
        assert_eq!(avd.left, vec![Term::SmallInteger(1)]);
        assert_eq!(avd.right, vec![Term::SmallInteger(2)]);
    }

    #[test]
    fn attribute_multiset_order_matters_in_v0_1() {
        // Open question 3: v0.1 compares value vectors as ordered
        // sequences. This test pins the current behaviour.
        let mut left = empty_module();
        left.attributes = vec![
            (Atom::known("k"), Term::SmallInteger(1)),
            (Atom::known("k"), Term::SmallInteger(2)),
        ];
        let mut right = empty_module();
        right.attributes = vec![
            (Atom::known("k"), Term::SmallInteger(2)),
            (Atom::known("k"), Term::SmallInteger(1)),
        ];
        let d = diff_modules(&left, &right);
        assert!(d.attributes.changed.contains_key(&Atom::known("k")));
    }

    // -----------------------------------------------------------------
    // Behaviours
    // -----------------------------------------------------------------

    fn behaviour_set(names: &[&str]) -> BTreeSet<Atom> {
        names.iter().map(|n| Atom::known(n)).collect()
    }

    #[test]
    fn behaviours_added_from_collapsed_set() {
        // Spelling collapse (`behaviour` / `behavior`) happens at build
        // time (`extract_behaviours_collapses_alternative_spelling` in
        // build.rs); the diff sees the already-collapsed set, so one
        // spelling here is enough to witness the added report.
        let mut right = empty_module();
        right.attributes = vec![(
            Atom::known("behaviour"),
            Term::Atom(Atom::known("gen_server")),
        )];
        right.behaviours = behaviour_set(&["gen_server"]);
        let d = diff_modules(&empty_module(), &right);
        assert!(d.behaviours.added.contains(&Atom::known("gen_server")));
    }

    #[test]
    fn behaviours_equal_sets_report_no_change() {
        // Spelling collapse (`behaviour` / `behavior`) happens at build
        // time (`extract_behaviours_collapses_alternative_spelling` in
        // build.rs); the diff sees the already-collapsed sets. Two sides
        // that spell the attribute differently but project equal sets
        // must still compare empty.
        let mut left = empty_module();
        left.attributes = vec![(
            Atom::known("behaviour"),
            Term::Atom(Atom::known("gen_server")),
        )];
        left.behaviours = behaviour_set(&["gen_server"]);
        let mut right = empty_module();
        right.attributes = vec![(
            Atom::known("behavior"),
            Term::Atom(Atom::known("gen_server")),
        )];
        right.behaviours = behaviour_set(&["gen_server"]);
        let d = diff_modules(&left, &right);
        assert!(d.behaviours.is_empty());
    }

    #[test]
    fn behaviours_per_side_membership_tracks_both_sides() {
        let mut left = empty_module();
        left.attributes = vec![(
            Atom::known("behaviour"),
            Term::Atom(Atom::known("gen_server")),
        )];
        left.behaviours = behaviour_set(&["gen_server"]);
        let mut right = empty_module();
        right.attributes = vec![
            (
                Atom::known("behaviour"),
                Term::Atom(Atom::known("gen_server")),
            ),
            (
                Atom::known("behaviour"),
                Term::Atom(Atom::known("supervisor")),
            ),
        ];
        right.behaviours = behaviour_set(&["gen_server", "supervisor"]);
        let d = diff_modules(&left, &right);
        assert!(
            d.behaviours
                .old_members
                .contains(&Atom::known("gen_server"))
        );
        assert!(
            !d.behaviours
                .old_members
                .contains(&Atom::known("supervisor"))
        );
        assert!(
            d.behaviours
                .new_members
                .contains(&Atom::known("gen_server"))
        );
        assert!(
            d.behaviours
                .new_members
                .contains(&Atom::known("supervisor"))
        );
        assert!(d.behaviours.added.contains(&Atom::known("supervisor")));
        assert!(d.behaviours.removed.is_empty());
    }

    #[test]
    fn behaviours_also_appear_in_attributes_diff() {
        // The scope doc routes -behaviour both ways: into the named
        // BehavioursDiff and as a regular AttributesDiff entry.
        let mut right = empty_module();
        right.attributes = vec![(
            Atom::known("behaviour"),
            Term::Atom(Atom::known("gen_server")),
        )];
        right.behaviours = behaviour_set(&["gen_server"]);
        let d = diff_modules(&empty_module(), &right);
        assert!(d.behaviours.added.contains(&Atom::known("gen_server")));
        assert!(d.attributes.added.contains_key(&Atom::known("behaviour")));
    }

    // -----------------------------------------------------------------
    // Compile info
    // -----------------------------------------------------------------

    fn charlist(s: &str) -> Term {
        // OTP charlists are lists of full Unicode scalars: code points
        // above 255 are plain integers, never truncated.
        let elements: Vec<Term> = s
            .chars()
            .map(|c| match u8::try_from(u32::from(c)) {
                Ok(byte) => Term::SmallInteger(byte),
                Err(_) => Term::Integer(i32::try_from(u32::from(c)).expect("scalar fits i32")),
            })
            .collect();
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }

    #[test]
    fn compile_info_compiler_version_changed() {
        let mut left = empty_module();
        left.compile_info = vec![(Atom::known("version"), charlist("8.4"))];
        left.compiler_version = Some("8.4".to_string());
        let mut right = empty_module();
        right.compile_info = vec![(Atom::known("version"), charlist("8.5"))];
        right.compiler_version = Some("8.5".to_string());
        let d = diff_modules(&left, &right);
        assert_eq!(
            d.compile_info.compiler_version_changed,
            Some(("8.4".to_string(), "8.5".to_string()))
        );
        assert!(d.compile_info.source_changed.is_none());
        assert!(d.compile_info.options_changed.is_none());
        assert!(d.compile_info.other.is_empty());
    }

    #[test]
    fn compile_info_other_collects_unknown_keys() {
        let mut left = empty_module();
        left.compile_info = vec![(Atom::known("debug_info"), Term::SmallInteger(1))];
        let mut right = empty_module();
        right.compile_info = vec![(Atom::known("debug_info"), Term::SmallInteger(2))];
        let d = diff_modules(&left, &right);
        assert!(
            d.compile_info
                .other
                .contains_key(&Atom::known("debug_info"))
        );
    }

    #[test]
    fn compile_info_options_changed() {
        let mut left = empty_module();
        left.compile_info = vec![(Atom::known("options"), Term::Nil)];
        let mut right = empty_module();
        right.compile_info = vec![(Atom::known("options"), Term::SmallInteger(99))];
        let d = diff_modules(&left, &right);
        assert_eq!(
            d.compile_info.options_changed,
            Some((vec![Term::Nil], vec![Term::SmallInteger(99)])),
            "the typed slot must carry both sides' option values"
        );
    }

    #[test]
    fn compile_info_source_changed() {
        // Pin source_changed independently of fixture bytes: dedicated unit
        // test paralleling compiler_version_changed.
        let mut left = empty_module();
        left.compile_info = vec![(Atom::known("source"), charlist("/old/path.erl"))];
        left.source = Some("/old/path.erl".to_string());
        let mut right = empty_module();
        right.compile_info = vec![(Atom::known("source"), charlist("/new/path.erl"))];
        right.source = Some("/new/path.erl".to_string());
        let d = diff_modules(&left, &right);
        assert_eq!(
            d.compile_info.source_changed,
            Some(("/old/path.erl".to_string(), "/new/path.erl".to_string()))
        );
        assert!(d.compile_info.compiler_version_changed.is_none());
        assert!(d.compile_info.options_changed.is_none());
    }

    #[test]
    fn compile_info_named_key_one_sided_lands_in_other() {
        // When a named key (`version`) is present on the left but not on
        // the right, it must land in `other` with `right: Vec::new()` so the
        // disappearance is visible. The typed `*_changed` slot stays None
        // because only one side carries the named value.
        let mut left = empty_module();
        left.compile_info = vec![(Atom::known("version"), charlist("8.4"))];
        left.compiler_version = Some("8.4".to_string());
        let right = empty_module();
        let d = diff_modules(&left, &right);
        assert!(d.compile_info.compiler_version_changed.is_none());
        let other = d
            .compile_info
            .other
            .get(&Atom::known("version"))
            .expect("version should appear in other when one-sided");
        assert!(
            !other.left.is_empty(),
            "left side must carry the disappearing value"
        );
        assert!(
            other.right.is_empty(),
            "right side must be empty for one-sided-missing"
        );
    }

    #[test]
    fn compile_info_later_occurrence_change_is_visible() {
        // Both sides share the same first `version` string, so the typed
        // first-string slot stays None; a change confined to a later
        // occurrence of the key must still surface through `other`
        // (otherwise the whole diff could report empty). The occurrence
        // values are charlists, the shape the factory validates.
        let mut left = empty_module();
        left.compile_info = vec![
            (Atom::known("version"), charlist("8.5")),
            (Atom::known("version"), charlist("8.5.\u{03bb}")),
        ];
        left.compiler_version = Some("8.5".to_string());
        let mut right = empty_module();
        right.compile_info = vec![
            (Atom::known("version"), charlist("8.5")),
            (Atom::known("version"), charlist("8.5.\u{03bc}")),
        ];
        right.compiler_version = Some("8.5".to_string());
        let d = diff_modules(&left, &right);
        assert!(d.compile_info.compiler_version_changed.is_none());
        let entry = d
            .compile_info
            .other
            .get(&Atom::known("version"))
            .expect("later-occurrence difference must surface in other");
        // The grouped value vectors carry both occurrences per side.
        assert_eq!(entry.left, vec![charlist("8.5"), charlist("8.5.\u{03bb}")]);
        assert_eq!(entry.right, vec![charlist("8.5"), charlist("8.5.\u{03bc}")]);
        assert!(!d.compile_info.is_empty());
    }

    #[test]
    fn compile_info_simultaneous_first_and_later_changes_are_both_visible() {
        // The first `version` string differs AND a later occurrence
        // differs: the typed slot reports the first-string change while
        // the raw sequence difference stays visible through `other`.
        let mut left = empty_module();
        left.compile_info = vec![
            (Atom::known("source"), charlist("/old.erl")),
            (Atom::known("source"), charlist("/old-extra.erl")),
        ];
        left.source = Some("/old.erl".to_string());
        let mut right = empty_module();
        right.compile_info = vec![
            (Atom::known("source"), charlist("/new.erl")),
            (Atom::known("source"), charlist("/new-extra.erl")),
        ];
        right.source = Some("/new.erl".to_string());
        let d = diff_modules(&left, &right);
        assert_eq!(
            d.compile_info.source_changed,
            Some(("/old.erl".to_string(), "/new.erl".to_string()))
        );
        let entry = d
            .compile_info
            .other
            .get(&Atom::known("source"))
            .expect("the differing tails must stay visible alongside the typed change");
        assert_eq!(
            entry.left,
            vec![charlist("/old.erl"), charlist("/old-extra.erl")]
        );
        assert_eq!(
            entry.right,
            vec![charlist("/new.erl"), charlist("/new-extra.erl")]
        );
    }

    #[test]
    fn compile_info_multi_value_per_key_groups() {
        // compile_info is a proplist; the same key can appear multiple times.
        // `group_proplist` must collect all values per key so the diff sees the
        // multiset, not just the first entry.
        let mut left = empty_module();
        left.compile_info = vec![
            (Atom::known("debug_info"), Term::SmallInteger(1)),
            (Atom::known("debug_info"), Term::SmallInteger(2)),
        ];
        let mut right = empty_module();
        right.compile_info = vec![
            (Atom::known("debug_info"), Term::SmallInteger(1)),
            (Atom::known("debug_info"), Term::SmallInteger(3)),
        ];
        let d = diff_modules(&left, &right);
        let entry = d
            .compile_info
            .other
            .get(&Atom::known("debug_info"))
            .expect("multi-value key should appear in other");
        assert_eq!(
            entry.left,
            vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            "all left values preserved in order"
        );
        assert_eq!(
            entry.right,
            vec![Term::SmallInteger(1), Term::SmallInteger(3)],
            "all right values preserved in order"
        );
    }

    // -----------------------------------------------------------------
    // Records
    // -----------------------------------------------------------------

    fn rec_form(name: &str, fields: &[&str]) -> Form {
        Form::Record {
            name: Atom::known(name),
            fields: fields
                .iter()
                .map(|f| RecordFieldDecl {
                    name: Atom::known(f),
                    default: None,
                    field_type: None,
                    anno: Anno::default(),
                })
                .collect(),
            anno: Anno::default(),
        }
    }

    #[test]
    fn records_added_removed_changed() {
        let mut left = empty_module();
        left.abstract_form = Some(vec![rec_form("a", &["x", "y"]), rec_form("c", &["k"])]);
        let mut right = empty_module();
        right.abstract_form = Some(vec![rec_form("a", &["x", "y", "z"]), rec_form("b", &["q"])]);
        let d = diff_modules(&left, &right);
        let abs = d.absform.as_ref().expect("absform diff");
        assert!(abs.records.added.contains(&Atom::known("b")));
        assert!(abs.records.removed.contains(&Atom::known("c")));
        let a_diff = &abs.records.changed[&Atom::known("a")];
        assert_eq!(a_diff.added, BTreeSet::from([Atom::known("z")]));
        assert!(a_diff.removed.is_empty());
        assert!(!a_diff.reordered);
    }

    #[test]
    fn records_reorder_only_sets_reordered_flag() {
        let mut left = empty_module();
        left.abstract_form = Some(vec![rec_form("p", &["x", "y"])]);
        let mut right = empty_module();
        right.abstract_form = Some(vec![rec_form("p", &["y", "x"])]);
        let d = diff_modules(&left, &right);
        let p_diff = &d.absform.as_ref().unwrap().records.changed[&Atom::known("p")];
        assert!(p_diff.reordered);
        assert!(p_diff.added.is_empty());
        assert!(p_diff.removed.is_empty());
    }

    #[test]
    fn records_mixed_edit_reports_reordered_survivors() {
        // A membership edit that ALSO reorders the surviving fields must
        // still flag `reordered`: z is added while the survivors x, y
        // swap relative order ([x, y] -> [y, x]).
        let mut left = empty_module();
        left.abstract_form = Some(vec![rec_form("r", &["x", "y"])]);
        let mut right = empty_module();
        right.abstract_form = Some(vec![rec_form("r", &["z", "y", "x"])]);
        let d = diff_modules(&left, &right);
        let r_diff = &d.absform.as_ref().unwrap().records.changed[&Atom::known("r")];
        assert_eq!(r_diff.added, BTreeSet::from([Atom::known("z")]));
        assert!(r_diff.removed.is_empty());
        assert!(
            r_diff.reordered,
            "a mixed edit reordering the survivors must set the reorder flag"
        );
    }

    fn native_rec_form(name: &str, fields: &[&str]) -> Form {
        Form::NativeRecord {
            name: Atom::known(name),
            fields: fields
                .iter()
                .map(|f| RecordFieldDecl {
                    name: Atom::known(f),
                    default: None,
                    field_type: None,
                    anno: Anno::default(),
                })
                .collect(),
            anno: Anno::default(),
        }
    }

    #[test]
    fn native_records_detected_by_absform_projection() {
        // Form::NativeRecord (EEP-79) must be diffed alongside Form::Record.
        // This test exercises the NativeRecord arm of `project_absform`:
        // a module
        // with only NativeRecord forms on the right side must show the record
        // as added, not silently dropped.
        let mut left = empty_module();
        left.abstract_form = Some(Vec::new());
        let mut right = empty_module();
        right.abstract_form = Some(vec![native_rec_form("coords", &["x", "y"])]);
        let d = diff_modules(&left, &right);
        let abs = d.absform.as_ref().expect("absform diff present");
        assert!(
            abs.records.added.contains(&Atom::known("coords")),
            "NativeRecord must appear in records.added"
        );
        assert!(abs.records.removed.is_empty());
        assert!(abs.records.changed.is_empty());
    }

    #[test]
    fn native_record_field_change_detected() {
        // A NativeRecord whose field list changes between sides must land
        // in records.changed, not be silently ignored.
        let mut left = empty_module();
        left.abstract_form = Some(vec![native_rec_form("coords", &["x", "y"])]);
        let mut right = empty_module();
        right.abstract_form = Some(vec![native_rec_form("coords", &["x", "y", "z"])]);
        let d = diff_modules(&left, &right);
        let abs = d.absform.as_ref().expect("absform diff present");
        assert!(abs.records.added.is_empty());
        assert!(abs.records.removed.is_empty());
        let diff = abs
            .records
            .changed
            .get(&Atom::known("coords"))
            .expect("coords must be in changed");
        assert!(diff.added.contains(&Atom::known("z")));
        assert!(diff.removed.is_empty());
    }

    // -----------------------------------------------------------------
    // Callbacks / functions presence
    // -----------------------------------------------------------------

    fn callback_form(name: &str, arity: u32) -> Form {
        Form::Spec {
            target: SpecTarget::Callback,
            name: Atom::known(name),
            arity,
            clauses: Vec::new(),
            anno: Anno::default(),
        }
    }

    fn function_form(name: &str, arity: u32) -> Form {
        Form::Function {
            name: Atom::known(name),
            arity,
            clauses: Vec::new(),
            anno: Anno::default(),
        }
    }

    #[test]
    fn callbacks_added_only() {
        let mut left = empty_module();
        left.abstract_form = Some(Vec::new());
        let mut right = empty_module();
        right.abstract_form = Some(vec![callback_form("init", 1)]);
        let d = diff_modules(&left, &right);
        assert!(
            d.absform
                .as_ref()
                .unwrap()
                .callbacks_present
                .added
                .contains(&fref(module(), "init", 1))
        );
    }

    #[test]
    fn functions_removed_only() {
        let mut left = empty_module();
        left.abstract_form = Some(vec![function_form("g", 0)]);
        let mut right = empty_module();
        right.abstract_form = Some(Vec::new());
        let d = diff_modules(&left, &right);
        assert!(
            d.absform
                .as_ref()
                .unwrap()
                .functions_present
                .removed
                .contains(&fref(module(), "g", 0))
        );
    }

    #[test]
    fn absform_skipped_when_one_side_missing() {
        let left = empty_module();
        let mut right = empty_module();
        right.abstract_form = Some(Vec::new());
        let d = diff_modules(&left, &right);
        assert!(d.absform.is_none());
    }
}
