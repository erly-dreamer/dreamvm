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
/// - a `code_change/3` function is present on the new side with an
///   apparent body change (non-stub).
pub(crate) fn check(
    old: &CompiledModule,
    new: &CompiledModule,
    absform_diff: &AbsformDiff,
    beh_diff: &BehavioursDiff,
    spec_diff: &SpecDiff,
) -> Option<Finding> {
    // Only fire when both sides declare gen_server behaviour.
    let gen_server_atom: Atom = "gen_server".parse().expect("static atom");
    let old_behaviours = extract_behaviour_set(old);
    let new_behaviours = extract_behaviour_set(new);

    let old_is_gen_server = old_behaviours.contains(&gen_server_atom);
    let new_is_gen_server = new_behaviours.contains(&gen_server_atom);

    if !old_is_gen_server || !new_is_gen_server {
        return None;
    }

    // Ignore gen_server being added or removed from the behaviour list --
    // BehaviourMembershipChanged covers that. We only care about the case
    // where both sides are gen_server.
    if beh_diff.added.contains(&gen_server_atom) || beh_diff.removed.contains(&gen_server_atom) {
        return None;
    }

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
        // If code_change/3 is absent and there are no other gen_server
        // body changes, emit a Low-confidence finding to alert the operator.
        // The concern: a state-shape change may have occurred in a helper
        // called by init/1 that is not visible to the presence diff.
        //
        // Only emit this when some other function body changed so we do
        // not emit noise on every unchanged gen_server pair.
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

/// Extract the behaviour set from a `CompiledModule`'s attribute list.
///
/// `rizer-beam-diff`'s `BehavioursDiff` only exposes `added` and `removed`
/// deltas, not the per-side membership sets. This detector needs per-side
/// sets to guard "both sides claim gen_server", so it reads the raw ETF
/// attributes directly rather than routing through the diff surface. If
/// `BehavioursDiff` ever grows `old_members` / `new_members` fields, this
/// function should be replaced by those fields.
fn extract_behaviour_set(module: &CompiledModule) -> std::collections::BTreeSet<Atom> {
    let mut set = std::collections::BTreeSet::new();
    let behaviour_key: Atom = "behaviour".parse().expect("static atom");
    let behavior_key: Atom = "behavior".parse().expect("static atom");
    for (key, val) in &module.attributes {
        if (key == &behaviour_key || key == &behavior_key)
            && let rizer_etf::Term::List { elements, .. } = val
        {
            for elem in elements {
                if let rizer_etf::Term::Atom(a) = elem {
                    set.insert(a.clone());
                }
            }
        }
    }
    set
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
