//! Export-surface change detectors.
//!
//! Detects removed exports and arity-changed exports by comparing the
//! `ExportsDiff` from `rizer-beam-diff`.

use std::collections::BTreeMap;

use rizer_beam_diff::ExportsDiff;
use rizer_symbols::Atom;

use crate::report::{Finding, FindingKind, Severity};

/// Walk the exports diff and emit findings for removed or arity-changed
/// exports.
///
/// An arity change is detected when a name appears in both `removed` and
/// `added` with different arities. The removed-arity finding is suppressed
/// for that name (the arity-changed finding covers it); any name that
/// appears only in `removed` emits an `ExportRemoved` finding.
pub(crate) fn check(exports_diff: &ExportsDiff) -> Vec<Finding> {
    let mut findings = Vec::new();

    // Build a name -> arities map for added exports.
    // FunctionRef is comparable by (module, name, arity) so we can
    // group by name.
    let mut added_by_name: BTreeMap<Atom, Vec<u8>> = BTreeMap::new();
    for fref in &exports_diff.added {
        added_by_name
            .entry(fref.name().clone())
            .or_default()
            .push(fref.arity());
    }

    for fref in &exports_diff.removed {
        let name = fref.name();
        let old_arity = fref.arity();

        if let Some(new_arities) = added_by_name.get(name) {
            // Same name, different arity: arity-changed finding.
            for &new_arity in new_arities {
                if new_arity != old_arity {
                    findings.push(Finding {
                        severity: Severity::Risky,
                        kind: FindingKind::ExportArityChanged {
                            function_name: name.clone(),
                            old_arity,
                            new_arity,
                        },
                        message: format!(
                            "export `{name}/{old_arity}` was removed and \
                             `{name}/{new_arity}` was added; callers of the \
                             old arity will crash after the upgrade"
                        ),
                    });
                }
            }
        } else {
            // Plain removal.
            findings.push(Finding {
                severity: Severity::Unsafe,
                kind: FindingKind::ExportRemoved {
                    function: fref.clone(),
                },
                message: format!(
                    "export `{fref}` was removed; any remote call to this \
                     function after the upgrade will crash"
                ),
            });
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rizer_beam_diff::ExportsDiff;
    use rizer_symbols::{Atom, FunctionRef, ModuleRef};

    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn fref(module: &str, name: &str, arity: u8) -> FunctionRef {
        FunctionRef::new(ModuleRef::Erlang(atom(module)), atom(name), arity)
    }

    #[test]
    fn export_arity_changed_fires_detector() {
        let mut added = BTreeSet::new();
        added.insert(fref("my_mod", "f", 2));
        let mut removed = BTreeSet::new();
        removed.insert(fref("my_mod", "f", 1));
        let diff = ExportsDiff { added, removed };
        let findings = check(&diff);
        let found = findings.iter().find(|f| {
            matches!(
                &f.kind,
                FindingKind::ExportArityChanged {
                    old_arity: 1,
                    new_arity: 2,
                    ..
                }
            )
        });
        let found = found.expect("ExportArityChanged must fire when arity changes");
        assert_eq!(found.severity, Severity::Risky);
    }
}
