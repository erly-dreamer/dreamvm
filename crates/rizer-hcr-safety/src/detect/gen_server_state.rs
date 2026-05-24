//! gen_server state-shape change detector.
//!
//! Heuristic: if both sides declare `-behaviour(gen_server)` and
//! `init/1`'s body (function presence) or return-spec changed on the
//! new side, and `code_change/3` is absent on the new side, there is
//! a risk that the gen_server process state record changed without a
//! migration handler.
//!
//! This is intentionally heuristic. The scope doc notes that confidence-
//! tuning requires real-world data; v0.1 ships conservative buckets.

use rizer_beam_diff::{AbsformDiff, BehavioursDiff, CompiledModule};
use rizer_spec_diff::{FunctionSpecDiff, SpecDiff};
use rizer_symbols::Atom;

use crate::report::{ChangeConfidence, Finding, FindingKind, Severity};

/// Emit a finding when the module is a gen_server and the state shape
/// appears to have changed without a `code_change/3` handler.
///
/// Returns `None` when:
/// - the module is not a gen_server on either side, or
/// - the signal is below the minimum confidence threshold, or
/// - `code_change/3` is present on the new side (presence check only;
///   stub-vs-real-handler analysis is deferred to a follow-on once
///   consumer feedback shapes the heuristic).
pub(crate) fn check(
    new: &CompiledModule,
    absform_diff: &AbsformDiff,
    beh_diff: &BehavioursDiff,
    spec_diff: &SpecDiff,
) -> Option<Finding> {
    let gen_server_atom: Atom = "gen_server".parse().expect("static atom");
    let old_is_gen_server = beh_diff.old_members.contains(&gen_server_atom);
    let new_is_gen_server = beh_diff.new_members.contains(&gen_server_atom);

    if !old_is_gen_server || !new_is_gen_server {
        return None;
    }

    // Both sides claim gen_server. The membership-changed case is handled
    // separately by BehaviourMembershipChanged; the added/removed sets
    // here are by construction empty for gen_server when both sides claim
    // it, so no further guard is needed.

    // Determine whether code_change/3 is present on the new side.
    let code_change_atom: Atom = "code_change".parse().expect("static atom");
    let has_code_change = new
        .abstract_form
        .as_ref()
        .is_some_and(|forms| has_function(forms, &code_change_atom, 3));

    // Determine whether init/1 changed.
    let init_atom: Atom = "init".parse().expect("static atom");
    let (init_body_changed, init_spec_changed) = init_changed(absform_diff, spec_diff, &init_atom);

    // No observable change in init/1 -> no state-shape signal.
    if !init_body_changed && !init_spec_changed {
        // If code_change/3 is absent but some other function body changed,
        // emit a Low-confidence finding: a state-shape change may have
        // occurred in a helper called by init/1 that is not visible to the
        // presence diff. Gating on any_function_changed prevents noise on
        // every unchanged gen_server pair.
        let any_function_changed = !absform_diff.functions_present.added.is_empty()
            || !absform_diff.functions_present.removed.is_empty();
        if !has_code_change && any_function_changed {
            return Some(gen_server_finding(false, ChangeConfidence::Low));
        }
        return None;
    }

    let confidence = if init_spec_changed {
        // Spec evidence is the strongest signal.
        ChangeConfidence::High
    } else {
        // Body evidence alone is moderate.
        ChangeConfidence::Medium
    };

    Some(gen_server_finding(has_code_change, confidence))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn gen_server_finding(has_code_change: bool, confidence: ChangeConfidence) -> Finding {
    let code_change_note = if has_code_change {
        "a `code_change/3` function is present but may be a stub"
    } else {
        "no `code_change/3` function found on the new side"
    };
    let severity = if has_code_change {
        // code_change/3 present: the operator may have a handler; Risky.
        Severity::Risky
    } else {
        // No code_change/3: the state migration will not run; Unsafe.
        Severity::Unsafe
    };

    Finding {
        severity,
        kind: FindingKind::GenServerStateShapeChange {
            has_code_change,
            confidence,
        },
        message: format!(
            "gen_server `init/1` appears to have changed its state shape \
             ({confidence:?} confidence); {code_change_note}; processes \
             upgraded mid-flight will crash on the first message after \
             the upgrade if the state is not migrated"
        ),
    }
}

/// Check whether `init/1` changed at the body or spec level.
fn init_changed(
    absform_diff: &AbsformDiff,
    spec_diff: &SpecDiff,
    init_atom: &Atom,
) -> (bool, bool) {
    // Body change: init/1 appeared in functions_present.added or removed
    // between the two sides. In practice init/1 is always present on both
    // sides in a gen_server; a body change is indicated by the spec diff
    // (init/1's spec changed) since functions_present only tracks added /
    // removed, not body changes.
    //
    // The absform diff doesn't directly surface "function body changed";
    // it only surfaces "function added" or "function removed". So body
    // change detection falls back to spec diff.
    let init_arity_1_removed = absform_diff
        .functions_present
        .removed
        .iter()
        .any(|f| f.name() == init_atom && f.arity() == 1);
    let init_arity_1_added = absform_diff
        .functions_present
        .added
        .iter()
        .any(|f| f.name() == init_atom && f.arity() == 1);
    let body_changed = init_arity_1_removed || init_arity_1_added;

    // Spec change: look for init/1 in the spec diff.
    let spec_changed = spec_diff.functions.iter().any(|(fref, d)| {
        fref.name() == init_atom
            && fref.arity() == 1
            && !matches!(
                d,
                FunctionSpecDiff::Unchanged
                    | FunctionSpecDiff::Added(_)
                    | FunctionSpecDiff::Removed(_)
            )
    });

    (body_changed, spec_changed)
}

/// Check whether a function with the given name and arity is defined in
/// the absform.
fn has_function(forms: &[rizer_erl_ast::Form], name: &Atom, arity: u8) -> bool {
    forms.iter().any(|form| {
        if let rizer_erl_ast::Form::Function {
            name: fn_name,
            arity: fn_arity,
            ..
        } = form
        {
            fn_name == name && *fn_arity == u32::from(arity)
        } else {
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rizer_beam_diff::{
        AbsformDiff, BehavioursDiff, CallbacksPresenceDiff, CompiledModule, FunctionsPresenceDiff,
        RecordsDiff,
    };
    use rizer_erl_ast::{Anno, Form};
    use rizer_spec_diff::{ExportedTypesDiff, ModuleRefDiff, OptionalCallbacksDiff, SpecDiff};
    use rizer_symbols::{Atom, FunctionRef, ModuleRef};

    use super::*;
    use crate::report::{FindingKind, Severity};

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn fref(module: &str, name: &str, arity: u8) -> FunctionRef {
        FunctionRef::new(ModuleRef::Erlang(atom(module)), atom(name), arity)
    }

    fn empty_compiled(module: &str) -> CompiledModule {
        CompiledModule {
            module: ModuleRef::Erlang(atom(module)),
            exports: vec![],
            imports: vec![],
            attributes: vec![],
            compile_info: vec![],
            behaviours: BTreeSet::new(),
            compiler_version: None,
            source: None,
            abstract_form: None,
        }
    }

    fn gen_server_beh_diff(_module: &str) -> BehavioursDiff {
        let gs = atom("gen_server");
        let mut members = BTreeSet::new();
        members.insert(gs);
        BehavioursDiff {
            old_members: members.clone(),
            new_members: members,
            added: BTreeSet::new(),
            removed: BTreeSet::new(),
        }
    }

    fn empty_spec_diff() -> SpecDiff {
        SpecDiff {
            module: ModuleRefDiff::Same(ModuleRef::Erlang(atom("test"))),
            functions: Default::default(),
            types: Default::default(),
            callbacks: Default::default(),
            optional_callbacks: OptionalCallbacksDiff {
                added: BTreeSet::new(),
                removed: BTreeSet::new(),
            },
            exported_types: ExportedTypesDiff {
                added: BTreeSet::new(),
                removed: BTreeSet::new(),
            },
        }
    }

    fn function_form(name: &str, arity: u32) -> Form {
        Form::Function {
            name: atom(name),
            arity,
            clauses: vec![],
            anno: Anno::default(),
        }
    }

    /// When `init/1` spec changes and `code_change/3` is absent, the detector
    /// emits `GenServerStateShapeChange` with `Severity::Unsafe`.
    #[test]
    fn gen_server_state_shape_unsafe_when_no_code_change() {
        let new = empty_compiled("my_server");
        let beh_diff = gen_server_beh_diff("my_server");

        // Simulate init/1 being added on the new side (body changed).
        let init_fref = fref("my_server", "init", 1);
        let mut added = BTreeSet::new();
        added.insert(init_fref);
        let absform_diff = AbsformDiff {
            records: RecordsDiff::default(),
            callbacks_present: CallbacksPresenceDiff::default(),
            functions_present: FunctionsPresenceDiff {
                added,
                removed: BTreeSet::new(),
            },
        };

        let result = check(&new, &absform_diff, &beh_diff, &empty_spec_diff());
        let finding = result.expect("must emit a finding");
        assert_eq!(finding.severity, Severity::Unsafe);
        assert!(
            matches!(
                &finding.kind,
                FindingKind::GenServerStateShapeChange {
                    has_code_change: false,
                    ..
                }
            ),
            "expected has_code_change=false, got: {:?}",
            finding.kind
        );
    }

    /// When `code_change/3` IS present, the detector emits
    /// `GenServerStateShapeChange` with `Severity::Risky` (not Unsafe).
    #[test]
    fn gen_server_state_shape_risky_when_code_change_present() {
        let mut new = empty_compiled("my_server");
        // Place code_change/3 in the abstract form so has_function returns true.
        new.abstract_form = Some(vec![function_form("code_change", 3)]);

        let beh_diff = gen_server_beh_diff("my_server");

        let init_fref = fref("my_server", "init", 1);
        let mut added = BTreeSet::new();
        added.insert(init_fref);
        let absform_diff = AbsformDiff {
            records: RecordsDiff::default(),
            callbacks_present: CallbacksPresenceDiff::default(),
            functions_present: FunctionsPresenceDiff {
                added,
                removed: BTreeSet::new(),
            },
        };

        let result = check(&new, &absform_diff, &beh_diff, &empty_spec_diff());
        let finding = result.expect("must emit a finding when code_change/3 is present");
        assert_eq!(
            finding.severity,
            Severity::Risky,
            "code_change/3 present -> Risky, not Unsafe"
        );
        assert!(
            matches!(
                &finding.kind,
                FindingKind::GenServerStateShapeChange {
                    has_code_change: true,
                    ..
                }
            ),
            "expected has_code_change=true, got: {:?}",
            finding.kind
        );
    }
}
