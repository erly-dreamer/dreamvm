//! Behaviour and callback change detectors.
//!
//! Three sub-checks:
//! - Callback added / removed (from the absform `CallbacksPresenceDiff`).
//! - Callback signature changed (from the `SpecDiff.callbacks` table).
//! - Behaviour membership changed (from `BehavioursDiff`).

use rizer_beam_diff::{AbsformDiff, BehavioursDiff};
use rizer_spec_diff::{CallbackDiff, SpecDiff};

use crate::report::{Finding, FindingKind, Severity};

/// Emit findings for callback presence changes (added / removed
/// `-callback` declarations).
///
/// Uses the absform-level `CallbacksPresenceDiff` for the
/// added/removed signal; the signature-change signal comes from
/// the spec-diff (see `check_callback_signatures`).
pub(crate) fn check_callback_presence(absform_diff: &AbsformDiff) -> Vec<Finding> {
    let mut findings = Vec::new();
    let cb = &absform_diff.callbacks_present;

    for fref in &cb.added {
        findings.push(Finding {
            severity: Severity::Risky,
            kind: FindingKind::CallbackAdded {
                function: fref.clone(),
            },
            message: format!(
                "callback `{fref}` was added; existing implementing modules \
                 that do not define it will crash when the behaviour dispatches \
                 to it"
            ),
        });
    }

    for fref in &cb.removed {
        findings.push(Finding {
            severity: Severity::Safe,
            kind: FindingKind::CallbackRemoved {
                function: fref.clone(),
            },
            message: format!(
                "callback `{fref}` was removed; implementing modules that \
                 defined it now have a dead function"
            ),
        });
    }

    findings
}

/// Emit findings for callback signature changes.
///
/// Uses the `SpecDiff.callbacks` table, which captures semantic
/// changes that the absform presence diff does not (e.g. a callback
/// that was present on both sides but whose clauses changed).
pub(crate) fn check_callback_signatures(spec_diff: &SpecDiff) -> Vec<Finding> {
    let mut findings = Vec::new();

    for (fref, cb_diff) in &spec_diff.callbacks {
        let diff_variant = match cb_diff {
            CallbackDiff::Unchanged | CallbackDiff::Added(_) | CallbackDiff::Removed(_) => {
                // Added/removed are already covered by presence diff.
                // Unchanged is fine.
                continue;
            }
            CallbackDiff::SignatureChanged { .. } => cb_diff.clone(),
        };

        // Map CallbackDiff to a FunctionSpecDiff for the finding field.
        // `CallbackDiff::SignatureChanged` does not classify narrow/widen
        // (per spec-diff scope); we surface it as `FunctionSpecDiff::Changed`.
        let spec_diff_variant = match &diff_variant {
            CallbackDiff::SignatureChanged { left, right } => {
                rizer_spec_diff::FunctionSpecDiff::Changed {
                    left: rizer_spec::Spec {
                        function: fref.clone(),
                        clauses: left.clauses.clone(),
                        anno: left.anno.clone(),
                    },
                    right: rizer_spec::Spec {
                        function: fref.clone(),
                        clauses: right.clauses.clone(),
                        anno: right.anno.clone(),
                    },
                }
            }
            _ => unreachable!("only SignatureChanged reaches here"),
        };

        findings.push(Finding {
            severity: Severity::Risky,
            kind: FindingKind::CallbackSignatureChanged {
                function: fref.clone(),
                diff: spec_diff_variant,
            },
            message: format!(
                "callback `{fref}` signature changed; implementing modules \
                 may be type-incompatible with the new contract"
            ),
        });
    }

    findings
}

/// Emit a finding when the set of declared behaviours changes.
///
/// A single `BehaviourMembershipChanged` finding lists all added and
/// removed behaviours rather than one finding per behaviour.
pub(crate) fn check_behaviour_membership(beh_diff: &BehavioursDiff) -> Option<Finding> {
    if beh_diff.added.is_empty() && beh_diff.removed.is_empty() {
        return None;
    }

    let mut parts = Vec::new();
    if !beh_diff.added.is_empty() {
        let names: Vec<_> = beh_diff.added.iter().map(|a| a.as_str()).collect();
        parts.push(format!("added: {}", names.join(", ")));
    }
    if !beh_diff.removed.is_empty() {
        let names: Vec<_> = beh_diff.removed.iter().map(|a| a.as_str()).collect();
        parts.push(format!("removed: {}", names.join(", ")));
    }

    // Adding a behaviour is `Risky` (new callbacks to implement);
    // only removing is `Safe`. When both happen, take the higher.
    let severity = if !beh_diff.added.is_empty() {
        Severity::Risky
    } else {
        Severity::Safe
    };

    Some(Finding {
        severity,
        kind: FindingKind::BehaviourMembershipChanged {
            added: beh_diff.added.clone(),
            removed: beh_diff.removed.clone(),
        },
        message: format!("behaviour declarations changed: {}", parts.join("; ")),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rizer_beam_diff::{AbsformDiff, CallbacksPresenceDiff, FunctionsPresenceDiff, RecordsDiff};
    use rizer_symbols::{Atom, FunctionRef, ModuleRef};

    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn fref(module: &str, name: &str, arity: u8) -> FunctionRef {
        FunctionRef::new(ModuleRef::Erlang(atom(module)), atom(name), arity)
    }

    #[test]
    fn callback_removed_fires_detector() {
        let fr = fref("my_behaviour", "on_start", 0);
        let mut removed = BTreeSet::new();
        removed.insert(fr.clone());
        let absform_diff = AbsformDiff {
            records: RecordsDiff::default(),
            callbacks_present: CallbacksPresenceDiff {
                added: BTreeSet::new(),
                removed,
            },
            functions_present: FunctionsPresenceDiff::default(),
        };
        let findings = check_callback_presence(&absform_diff);
        let found = findings.iter().find(
            |f| matches!(&f.kind, FindingKind::CallbackRemoved { function } if function == &fr),
        );
        let found = found.expect("CallbackRemoved must fire when a callback is removed");
        assert_eq!(found.severity, Severity::Safe);
    }
}
