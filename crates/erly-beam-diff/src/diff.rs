//! Walk two [`CompiledModule`] values once and produce a [`ModuleDiff`].
//!
//! Total over both inputs. No errors: because both inputs were
//! constructed successfully, the diff itself cannot fail. Each axis is
//! computed independently; the order below matches the field order in
//! [`ModuleDiff`].

use std::collections::{BTreeMap, BTreeSet};

use erly_erl_ast::{Form, RecordFieldDecl, SpecTarget};
use erly_etf::Term;
use erly_symbols::{Atom, FunctionRef, ModuleRef};

use crate::types::{
    AbsformDiff, AttributeValueDiff, AttributesDiff, BehavioursDiff, CallbacksPresenceDiff,
    CompileInfoDiff, CompiledModule, ExportsDiff, FunctionsPresenceDiff, ImportsDiff, ModuleDiff,
    ModuleNameDiff, RecordFieldsDiff, RecordsDiff,
};

/// See [`crate::diff_modules`] for the public-surface contract.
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
fn exports_to_set(home: &ModuleRef, exports: &[erly_beam_format::Export]) -> BTreeSet<FunctionRef> {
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
fn imports_to_set(imports: &[erly_beam_format::Import]) -> BTreeSet<FunctionRef> {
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
    left: &[erly_beam_format::Export],
    right_module: &ModuleRef,
    right: &[erly_beam_format::Export],
) -> ExportsDiff {
    let l = exports_to_set(left_module, left);
    let r = exports_to_set(right_module, right);
    ExportsDiff {
        added: r.difference(&l).cloned().collect(),
        removed: l.difference(&r).cloned().collect(),
    }
}

fn diff_imports(
    left: &[erly_beam_format::Import],
    right: &[erly_beam_format::Import],
) -> ImportsDiff {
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

/// Group a proplist into a `BTreeMap<&Atom, Vec<&Term>>` so multiset
/// comparison can run per-key.
///
/// Order under each key preserves source order; the diff compares
/// value vectors as ordered sequences.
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
                // Both sides present + differ: typed-field comparison
                // above already populated `compiler_version_changed` /
                // `source_changed` for the string keys.
                "version" | "source" => {}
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
    AbsformDiff {
        records: diff_records(left, right),
        callbacks_present: diff_callbacks(left_module, left, right_module, right),
        functions_present: diff_functions(left_module, left, right_module, right),
    }
}

/// Extract `(record_name -> field-name list)` in source order.
///
/// Handles both `Form::Record` (user `-record` declarations) and
/// `Form::NativeRecord` (EEP-79 native-implemented records, OTP 29+).
/// Both carry the same `name: Atom, fields: Vec<RecordFieldDecl>` shape;
/// the parser already emits both, so the diff must handle them too.
fn records_map(forms: &[Form]) -> BTreeMap<Atom, Vec<Atom>> {
    let mut out: BTreeMap<Atom, Vec<Atom>> = BTreeMap::new();
    for form in forms {
        let (name, fields) = match form {
            Form::Record { name, fields, .. } => (name, fields),
            Form::NativeRecord { name, fields, .. } => (name, fields),
            _ => continue,
        };
        out.insert(
            name.clone(),
            fields
                .iter()
                .map(|f: &RecordFieldDecl| f.name.clone())
                .collect(),
        );
    }
    out
}

fn diff_records(left: &[Form], right: &[Form]) -> RecordsDiff {
    let l = records_map(left);
    let r = records_map(right);
    let mut diff = RecordsDiff::default();

    for (name, lf) in &l {
        match r.get(name) {
            None => {
                diff.removed.insert(name.clone());
            }
            Some(rf) => {
                if let Some(field_diff) = compare_record_fields(lf, rf) {
                    diff.changed.insert(name.clone(), field_diff);
                }
            }
        }
    }
    for name in r.keys() {
        if !l.contains_key(name) {
            diff.added.insert(name.clone());
        }
    }
    diff
}

/// Compare two ordered field-name lists for the same record.
///
/// Returns `None` when the lists are equal (no diff). Otherwise the
/// `RecordFieldsDiff` carries the set difference plus the `reordered`
/// flag: `reordered = true` iff the sets of fields are equal but the
/// order differs (OTP records are positionally indexed, so a reorder
/// breaks every caller).
fn compare_record_fields(left: &[Atom], right: &[Atom]) -> Option<RecordFieldsDiff> {
    if left == right {
        return None;
    }
    let l_set: BTreeSet<&Atom> = left.iter().collect();
    let r_set: BTreeSet<&Atom> = right.iter().collect();
    let added: BTreeSet<Atom> = r_set.difference(&l_set).map(|a| (*a).clone()).collect();
    let removed: BTreeSet<Atom> = l_set.difference(&r_set).map(|a| (*a).clone()).collect();
    let reordered = added.is_empty() && removed.is_empty() && left != right;
    Some(RecordFieldsDiff {
        added,
        removed,
        reordered,
    })
}

fn callback_set(home: &ModuleRef, forms: &[Form]) -> BTreeSet<FunctionRef> {
    let mut out = BTreeSet::new();
    for form in forms {
        if let Form::Spec {
            target: SpecTarget::Callback,
            name,
            arity,
            ..
        } = form
            && let Ok(a) = u8::try_from(*arity)
        {
            out.insert(FunctionRef::new(home.clone(), name.clone(), a));
        }
    }
    out
}

fn diff_callbacks(
    left_module: &ModuleRef,
    left: &[Form],
    right_module: &ModuleRef,
    right: &[Form],
) -> CallbacksPresenceDiff {
    let l = callback_set(left_module, left);
    let r = callback_set(right_module, right);
    CallbacksPresenceDiff {
        added: r.difference(&l).cloned().collect(),
        removed: l.difference(&r).cloned().collect(),
    }
}

fn function_set(home: &ModuleRef, forms: &[Form]) -> BTreeSet<FunctionRef> {
    let mut out = BTreeSet::new();
    for form in forms {
        if let Form::Function { name, arity, .. } = form
            && let Ok(a) = u8::try_from(*arity)
        {
            out.insert(FunctionRef::new(home.clone(), name.clone(), a));
        }
    }
    out
}

fn diff_functions(
    left_module: &ModuleRef,
    left: &[Form],
    right_module: &ModuleRef,
    right: &[Form],
) -> FunctionsPresenceDiff {
    let l = function_set(left_module, left);
    let r = function_set(right_module, right);
    FunctionsPresenceDiff {
        added: r.difference(&l).cloned().collect(),
        removed: l.difference(&r).cloned().collect(),
    }
}

// ---------------------------------------------------------------------------
// Inline tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_erl_ast::{Anno, RecordFieldDecl};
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

    fn export(name: &str, arity: u32) -> erly_beam_format::Export {
        erly_beam_format::Export {
            name: Atom::known(name),
            arity,
            label: 1,
        }
    }

    fn import(m: &str, name: &str, arity: u32) -> erly_beam_format::Import {
        erly_beam_format::Import {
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
    fn behaviours_added_via_either_spelling() {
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
    fn behaviours_collapse_alternative_spelling() {
        // Both `behaviour` and `behavior` flow into the same set --
        // collapsing happens at build time; here we just exercise the
        // diff over the already-collapsed sets.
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
        let elements: Vec<Term> = s
            .chars()
            .map(|c| Term::SmallInteger(u8::try_from(u32::from(c)).unwrap_or(0)))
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
        assert!(d.compile_info.options_changed.is_some());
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
        assert_eq!(entry.left.len(), 2, "all left values preserved");
        assert_eq!(entry.right.len(), 2, "all right values preserved");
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
    fn native_records_detected_by_records_map() {
        // Form::NativeRecord (EEP-79) must be diffed alongside Form::Record.
        // This test exercises the records_map NativeRecord arm: a module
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
