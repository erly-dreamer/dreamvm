//! Spec / signature change detectors.
//!
//! Consumes a `SpecDiff` from `rizer-spec-diff` and emits per-function
//! findings for narrowed parameters, widened returns, and ambiguous
//! changes.

use rizer_spec_diff::{FunctionSpecDiff, SpecDiff};

use crate::report::{Finding, FindingKind, Severity};

/// Walk the spec diff and emit a finding for each function whose signature
/// changed in a safety-relevant way.
///
/// Variants considered:
/// - `ParameterNarrowed` / `BothNarrowed` -> `SpecParameterNarrowed`.
///   Per-parameter index identification is deferred to the `rizer-types`
///   integration.
/// - `ReturnWidened` / `BothWidened` -> `SpecReturnWidened`.
/// - `Ambiguous` / `Mixed` / `Changed` -> `SpecAmbiguous`.
///
/// `ParameterWidened`, `ReturnNarrowed`, `Unchanged`, `Added`, `Removed`
/// are either safe or outside this detector's scope.
pub(crate) fn check(spec_diff: &SpecDiff) -> Vec<Finding> {
    let mut findings = Vec::new();

    for (fref, diff) in &spec_diff.functions {
        match diff {
            FunctionSpecDiff::ParameterNarrowed | FunctionSpecDiff::BothNarrowed => {
                findings.push(Finding {
                    severity: Severity::Risky,
                    kind: FindingKind::SpecParameterNarrowed {
                        function: fref.clone(),
                    },
                    message: format!(
                        "{fref}: parameter spec narrowed; callers passing \
                         values now outside the spec will receive \
                         function-clause errors after the upgrade"
                    ),
                });
            }

            FunctionSpecDiff::ReturnWidened | FunctionSpecDiff::BothWidened => {
                findings.push(Finding {
                    severity: Severity::Risky,
                    kind: FindingKind::SpecReturnWidened {
                        function: fref.clone(),
                    },
                    message: format!(
                        "{fref}: return spec widened; callers pattern-matching \
                         narrowly on the return value may fail after the upgrade"
                    ),
                });
            }

            FunctionSpecDiff::Ambiguous
            | FunctionSpecDiff::Mixed
            | FunctionSpecDiff::Changed { .. } => {
                findings.push(Finding {
                    severity: Severity::Risky,
                    kind: FindingKind::SpecAmbiguous {
                        function: fref.clone(),
                    },
                    message: format!(
                        "{fref}: spec changed in a way the simple subtyping \
                         predicate could not classify; operator review recommended"
                    ),
                });
            }

            // Safe or out-of-scope for this detector.
            FunctionSpecDiff::Unchanged
            | FunctionSpecDiff::ParameterWidened
            | FunctionSpecDiff::ReturnNarrowed
            | FunctionSpecDiff::Added(_)
            | FunctionSpecDiff::Removed(_) => {}
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rizer_spec_diff::{FunctionSpecDiff, SpecDiff};
    use rizer_symbols::{Atom, FunctionRef, ModuleRef};

    use super::*;

    fn module_ref(s: &str) -> ModuleRef {
        ModuleRef::Erlang(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn fref(module: &str, name: &str, arity: u8) -> FunctionRef {
        let m = module_ref(module);
        let n = Atom::from_utf8(name.as_bytes()).expect("valid atom");
        FunctionRef::new(m, n, arity)
    }

    fn make_spec_diff(entries: Vec<(FunctionRef, FunctionSpecDiff)>) -> SpecDiff {
        use rizer_spec_diff::{ExportedTypesDiff, OptionalCallbacksDiff};
        SpecDiff {
            module: rizer_spec_diff::ModuleRefDiff::Same(module_ref("test")),
            functions: entries.into_iter().collect::<BTreeMap<_, _>>(),
            types: BTreeMap::new(),
            callbacks: BTreeMap::new(),
            optional_callbacks: OptionalCallbacksDiff::default(),
            exported_types: ExportedTypesDiff::default(),
        }
    }

    #[test]
    fn spec_return_widened_fires_detector() {
        let fr = fref("my_module", "f", 0);
        let sd = make_spec_diff(vec![(fr.clone(), FunctionSpecDiff::ReturnWidened)]);
        let findings = check(&sd);
        let found = findings.iter().find(
            |f| matches!(&f.kind, FindingKind::SpecReturnWidened { function } if function == &fr),
        );
        let found = found.expect("SpecReturnWidened must fire when ReturnWidened in spec diff");
        assert_eq!(found.severity, Severity::Risky);
    }

    #[test]
    fn spec_ambiguous_fires_detector() {
        let fr = fref("my_module", "g", 1);
        let sd = make_spec_diff(vec![(fr.clone(), FunctionSpecDiff::Ambiguous)]);
        let findings = check(&sd);
        let found = findings.iter().find(
            |f| matches!(&f.kind, FindingKind::SpecAmbiguous { function } if function == &fr),
        );
        let found = found.expect("SpecAmbiguous must fire when Ambiguous in spec diff");
        assert_eq!(found.severity, Severity::Risky);
    }
}
