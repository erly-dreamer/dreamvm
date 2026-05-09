//! Walk two [`CompiledModule`] values once and produce a [`ModuleDiff`].
//!
//! Total over both inputs. No errors: by construction-time both inputs
//! were valid enough to build, so the diff itself cannot fail. Each
//! axis is computed independently; the order below matches the field
//! order in [`ModuleDiff`].

use std::collections::{BTreeMap, BTreeSet};

use rizer_erl_ast::{Form, RecordFieldDecl, SpecTarget};
use rizer_etf::Term;
use rizer_symbols::{Atom, FunctionRef, ModuleRef};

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
    let behaviours = diff_behaviours(&left.attributes, &right.attributes);
    let compile_info = diff_compile_info(&left.compile_info, &right.compile_info);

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
fn exports_to_set(
    home: &ModuleRef,
    exports: &[rizer_beam_format::Export],
) -> BTreeSet<FunctionRef> {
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
fn imports_to_set(imports: &[rizer_beam_format::Import]) -> BTreeSet<FunctionRef> {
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
    left: &[rizer_beam_format::Export],
    right_module: &ModuleRef,
    right: &[rizer_beam_format::Export],
) -> ExportsDiff {
    let l = exports_to_set(left_module, left);
    let r = exports_to_set(right_module, right);
    ExportsDiff {
        added: r.difference(&l).cloned().collect(),
        removed: l.difference(&r).cloned().collect(),
    }
}

fn diff_imports(
    left: &[rizer_beam_format::Import],
    right: &[rizer_beam_format::Import],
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

/// Group a proplist into a `BTreeMap<Atom, Vec<Term>>` so multiset
/// comparison can run per-key.
///
/// Order under each key preserves source order; the v0.1 diff
/// compares value vectors as ordered sequences (open question 3 in
/// the scope doc).
fn group_proplist(entries: &[(Atom, Term)]) -> BTreeMap<Atom, Vec<Term>> {
    let mut out: BTreeMap<Atom, Vec<Term>> = BTreeMap::new();
    for (k, v) in entries {
        out.entry(k.clone()).or_default().push(v.clone());
    }
    out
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
                    k.clone(),
                    AttributeValueDiff {
                        left: lv.clone(),
                        right: rv.clone(),
                    },
                );
            }
            None => {
                diff.removed.insert(k.clone(), lv.clone());
            }
        }
    }
    for (k, rv) in &r {
        if !l.contains_key(k) {
            diff.added.insert(k.clone(), rv.clone());
        }
    }
    diff
}

// ---------------------------------------------------------------------------
// Behaviours
// ---------------------------------------------------------------------------

/// Extract the set of declared behaviour modules from a proplist.
///
/// OTP accepts both `behaviour` and `behavior` spellings as separate
/// attribute names; we collapse them into a single set. Multiple
/// `-behaviour(...)` declarations in source surface as multiple
/// proplist entries with the same key; each entry's value is a single
/// `Term::Atom` per the OTP compiler's emission.
fn behaviours_from_attributes(entries: &[(Atom, Term)]) -> BTreeSet<Atom> {
    let mut out = BTreeSet::new();
    for (k, v) in entries {
        let name = k.as_str();
        if name != "behaviour" && name != "behavior" {
            continue;
        }
        // OTP emits the value as either `Term::Atom(M)` or a list
        // `[M]`; handle both shapes.
        match v {
            Term::Atom(a) => {
                out.insert(a.clone());
            }
            Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                for e in elements {
                    if let Term::Atom(a) = e {
                        out.insert(a.clone());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn diff_behaviours(left: &[(Atom, Term)], right: &[(Atom, Term)]) -> BehavioursDiff {
    let l = behaviours_from_attributes(left);
    let r = behaviours_from_attributes(right);
    let added = r.difference(&l).cloned().collect();
    let removed = l.difference(&r).cloned().collect();
    BehavioursDiff {
        old_members: l,
        new_members: r,
        added,
        removed,
    }
}

// ---------------------------------------------------------------------------
// Compile info
// ---------------------------------------------------------------------------

/// Return the first `Term::Atom`-keyed string value in a proplist's
/// value list, when the values resolve to UTF-8.
///
/// `otp_release` and `source` both encode as a single `Term::List` of
/// integer codepoints (a charlist) under OTP. Returning `None` for
/// anything else (a binary, a deep list, etc.) lets the diff fall
/// back into `other` rather than splitting the value path.
fn first_string_value(values: &[Term]) -> Option<String> {
    let v = values.first()?;
    charlist_to_string(v)
}

/// Convert an Erlang charlist `Term` to a `String`, when possible.
///
/// OTP encodes `otp_release` and `source` as charlists. Binary-form
/// strings (`<<"OTP-28">>`) are not the canonical shape in `CInf`,
/// but if a future OTP release switches to one we'd want a typed
/// difference rather than a structural diff in `other`. For now we
/// surface what OTP currently emits and leave the binary case to
/// land in `other`.
fn charlist_to_string(t: &Term) -> Option<String> {
    let elements = match t {
        Term::Nil => return Some(String::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements,
        _ => return None,
    };
    let mut out = String::with_capacity(elements.len());
    for elem in elements {
        let codepoint: u32 = match elem {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => *n as u32,
            _ => return None,
        };
        let ch = char::from_u32(codepoint)?;
        out.push(ch);
    }
    Some(out)
}

fn diff_compile_info(left: &[(Atom, Term)], right: &[(Atom, Term)]) -> CompileInfoDiff {
    let l = group_proplist(left);
    let r = group_proplist(right);

    let mut diff = CompileInfoDiff::default();

    for (k, lv) in &l {
        let key_str = k.as_str();
        match r.get(k) {
            Some(rv) if rv == lv => {}
            Some(rv) => match key_str {
                "otp_release" => {
                    if let (Some(ls), Some(rs)) = (first_string_value(lv), first_string_value(rv)) {
                        diff.otp_release_changed = Some((ls, rs));
                    } else {
                        diff.other.insert(
                            k.clone(),
                            AttributeValueDiff {
                                left: lv.clone(),
                                right: rv.clone(),
                            },
                        );
                    }
                }
                "source" => {
                    if let (Some(ls), Some(rs)) = (first_string_value(lv), first_string_value(rv)) {
                        diff.source_changed = Some((ls, rs));
                    } else {
                        diff.other.insert(
                            k.clone(),
                            AttributeValueDiff {
                                left: lv.clone(),
                                right: rv.clone(),
                            },
                        );
                    }
                }
                "options" => {
                    diff.options_changed = Some((lv.clone(), rv.clone()));
                }
                _ => {
                    diff.other.insert(
                        k.clone(),
                        AttributeValueDiff {
                            left: lv.clone(),
                            right: rv.clone(),
                        },
                    );
                }
            },
            None => {
                // Key disappearing on one side -- including a named
                // `otp_release` / `source` / `options` -- falls into
                // `other`. The named-field optionals require *both*
                // sides to have a value the helper can string-decode,
                // so a one-sided disappearance keeps them `None` and
                // surfaces the loss in `other` instead.
                diff.other.insert(
                    k.clone(),
                    AttributeValueDiff {
                        left: lv.clone(),
                        right: Vec::new(),
                    },
                );
            }
        }
    }
    for (k, rv) in &r {
        if !l.contains_key(k) {
            diff.other.insert(
                k.clone(),
                AttributeValueDiff {
                    left: Vec::new(),
                    right: rv.clone(),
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
fn records_map(forms: &[Form]) -> BTreeMap<Atom, Vec<Atom>> {
    let mut out: BTreeMap<Atom, Vec<Atom>> = BTreeMap::new();
    for form in forms {
        if let Form::Record { name, fields, .. } = form {
            out.insert(
                name.clone(),
                fields
                    .iter()
                    .map(|f: &RecordFieldDecl| f.name.clone())
                    .collect(),
            );
        }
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
/// order differs (OTP records are positionally indexed -- a reorder
/// breaks every caller).
fn compare_record_fields(left: &[Atom], right: &[Atom]) -> Option<RecordFieldsDiff> {
    if left == right {
        return None;
    }
    let l_set: BTreeSet<&Atom> = left.iter().collect();
    let r_set: BTreeSet<&Atom> = right.iter().collect();
    let added: Vec<Atom> = r_set.difference(&l_set).map(|a| (*a).clone()).collect();
    let removed: Vec<Atom> = l_set.difference(&r_set).map(|a| (*a).clone()).collect();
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
    use rizer_erl_ast::{Anno, RecordFieldDecl};
    use rizer_etf::Term;
    use rizer_symbols::{Atom, ModuleRef};

    fn atom(s: &str) -> Atom {
        s.parse().unwrap()
    }

    fn module() -> ModuleRef {
        ModuleRef::Erlang(atom("m"))
    }

    fn empty_module() -> CompiledModule {
        CompiledModule {
            module: module(),
            exports: Vec::new(),
            imports: Vec::new(),
            attributes: Vec::new(),
            compile_info: Vec::new(),
            abstract_form: None,
        }
    }

    fn export(name: &str, arity: u32) -> rizer_beam_format::Export {
        rizer_beam_format::Export {
            name: atom(name),
            arity,
            label: 1,
        }
    }

    fn import(m: &str, name: &str, arity: u32) -> rizer_beam_format::Import {
        rizer_beam_format::Import {
            module: atom(m),
            name: atom(name),
            arity,
        }
    }

    fn fref(home: ModuleRef, name: &str, arity: u8) -> FunctionRef {
        FunctionRef::new(home, atom(name), arity)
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
        left.module = ModuleRef::Erlang(atom("m1"));
        right.module = ModuleRef::Erlang(atom("m2"));
        let d = diff_modules(&left, &right);
        match d.module_name {
            ModuleNameDiff::Changed { left: l, right: r } => {
                assert_eq!(l, ModuleRef::Erlang(atom("m1")));
                assert_eq!(r, ModuleRef::Erlang(atom("m2")));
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
        assert!(
            d.imports
                .added
                .contains(&fref(ModuleRef::Erlang(atom("lists")), "append", 2))
        );
        assert!(
            d.imports
                .removed
                .contains(&fref(ModuleRef::Erlang(atom("lists")), "reverse", 1))
        );
    }

    // -----------------------------------------------------------------
    // Attributes
    // -----------------------------------------------------------------

    #[test]
    fn attribute_added_only() {
        let mut right = empty_module();
        right.attributes = vec![(atom("vsn"), Term::SmallInteger(1))];
        let d = diff_modules(&empty_module(), &right);
        assert!(d.attributes.added.contains_key(&atom("vsn")));
        assert!(d.attributes.removed.is_empty());
        assert!(d.attributes.changed.is_empty());
    }

    #[test]
    fn attribute_removed_only() {
        let mut left = empty_module();
        left.attributes = vec![(atom("vsn"), Term::SmallInteger(1))];
        let d = diff_modules(&left, &empty_module());
        assert!(d.attributes.removed.contains_key(&atom("vsn")));
    }

    #[test]
    fn attribute_value_changed() {
        let mut left = empty_module();
        left.attributes = vec![(atom("vsn"), Term::SmallInteger(1))];
        let mut right = empty_module();
        right.attributes = vec![(atom("vsn"), Term::SmallInteger(2))];
        let d = diff_modules(&left, &right);
        assert!(d.attributes.changed.contains_key(&atom("vsn")));
        let avd = &d.attributes.changed[&atom("vsn")];
        assert_eq!(avd.left, vec![Term::SmallInteger(1)]);
        assert_eq!(avd.right, vec![Term::SmallInteger(2)]);
    }

    #[test]
    fn attribute_multiset_order_matters_in_v0_1() {
        // Open question 3: v0.1 compares value vectors as ordered
        // sequences. This test pins the current behaviour.
        let mut left = empty_module();
        left.attributes = vec![
            (atom("k"), Term::SmallInteger(1)),
            (atom("k"), Term::SmallInteger(2)),
        ];
        let mut right = empty_module();
        right.attributes = vec![
            (atom("k"), Term::SmallInteger(2)),
            (atom("k"), Term::SmallInteger(1)),
        ];
        let d = diff_modules(&left, &right);
        assert!(d.attributes.changed.contains_key(&atom("k")));
    }

    // -----------------------------------------------------------------
    // Behaviours
    // -----------------------------------------------------------------

    #[test]
    fn behaviours_added_via_either_spelling() {
        let mut right = empty_module();
        right.attributes = vec![(atom("behaviour"), Term::Atom(atom("gen_server")))];
        let d = diff_modules(&empty_module(), &right);
        assert!(d.behaviours.added.contains(&atom("gen_server")));
    }

    #[test]
    fn behaviours_collapse_alternative_spelling() {
        // Both `behaviour` and `behavior` flow into the same set.
        let mut left = empty_module();
        left.attributes = vec![(atom("behaviour"), Term::Atom(atom("gen_server")))];
        let mut right = empty_module();
        right.attributes = vec![(atom("behavior"), Term::Atom(atom("gen_server")))];
        let d = diff_modules(&left, &right);
        assert!(d.behaviours.is_empty());
    }

    #[test]
    fn behaviours_per_side_membership_tracks_both_sides() {
        let mut left = empty_module();
        left.attributes = vec![(atom("behaviour"), Term::Atom(atom("gen_server")))];
        let mut right = empty_module();
        right.attributes = vec![
            (atom("behaviour"), Term::Atom(atom("gen_server"))),
            (atom("behaviour"), Term::Atom(atom("supervisor"))),
        ];
        let d = diff_modules(&left, &right);
        assert!(d.behaviours.old_members.contains(&atom("gen_server")));
        assert!(!d.behaviours.old_members.contains(&atom("supervisor")));
        assert!(d.behaviours.new_members.contains(&atom("gen_server")));
        assert!(d.behaviours.new_members.contains(&atom("supervisor")));
        assert!(d.behaviours.added.contains(&atom("supervisor")));
        assert!(d.behaviours.removed.is_empty());
    }

    #[test]
    fn behaviours_also_appear_in_attributes_diff() {
        // The scope doc routes -behaviour both ways: into the named
        // BehavioursDiff and as a regular AttributesDiff entry.
        let mut right = empty_module();
        right.attributes = vec![(atom("behaviour"), Term::Atom(atom("gen_server")))];
        let d = diff_modules(&empty_module(), &right);
        assert!(d.behaviours.added.contains(&atom("gen_server")));
        assert!(d.attributes.added.contains_key(&atom("behaviour")));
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
    fn compile_info_otp_release_changed() {
        let mut left = empty_module();
        left.compile_info = vec![(atom("otp_release"), charlist("27"))];
        let mut right = empty_module();
        right.compile_info = vec![(atom("otp_release"), charlist("28"))];
        let d = diff_modules(&left, &right);
        assert_eq!(
            d.compile_info.otp_release_changed,
            Some(("27".to_string(), "28".to_string()))
        );
        assert!(d.compile_info.source_changed.is_none());
        assert!(d.compile_info.options_changed.is_none());
        assert!(d.compile_info.other.is_empty());
    }

    #[test]
    fn compile_info_other_collects_unknown_keys() {
        let mut left = empty_module();
        left.compile_info = vec![(atom("version"), Term::SmallInteger(1))];
        let mut right = empty_module();
        right.compile_info = vec![(atom("version"), Term::SmallInteger(2))];
        let d = diff_modules(&left, &right);
        assert!(d.compile_info.other.contains_key(&atom("version")));
    }

    #[test]
    fn compile_info_options_changed() {
        let mut left = empty_module();
        left.compile_info = vec![(atom("options"), Term::Nil)];
        let mut right = empty_module();
        right.compile_info = vec![(atom("options"), Term::SmallInteger(99))];
        let d = diff_modules(&left, &right);
        assert!(d.compile_info.options_changed.is_some());
    }

    // -----------------------------------------------------------------
    // Records
    // -----------------------------------------------------------------

    fn rec_form(name: &str, fields: &[&str]) -> Form {
        Form::Record {
            name: atom(name),
            fields: fields
                .iter()
                .map(|f| RecordFieldDecl {
                    name: atom(f),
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
        assert!(abs.records.added.contains(&atom("b")));
        assert!(abs.records.removed.contains(&atom("c")));
        let a_diff = &abs.records.changed[&atom("a")];
        assert_eq!(a_diff.added, vec![atom("z")]);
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
        let p_diff = &d.absform.as_ref().unwrap().records.changed[&atom("p")];
        assert!(p_diff.reordered);
        assert!(p_diff.added.is_empty());
        assert!(p_diff.removed.is_empty());
    }

    // -----------------------------------------------------------------
    // Callbacks / functions presence
    // -----------------------------------------------------------------

    fn callback_form(name: &str, arity: u32) -> Form {
        Form::Spec {
            target: SpecTarget::Callback,
            name: atom(name),
            arity,
            clauses: Vec::new(),
            anno: Anno::default(),
        }
    }

    fn function_form(name: &str, arity: u32) -> Form {
        Form::Function {
            name: atom(name),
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
