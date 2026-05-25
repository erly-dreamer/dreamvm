//! Supervisor-child-spec-module detector.
//!
//! Checks whether the module under upgrade is named in any supervisor's
//! child spec -- either as a child's start MFA module or in a child's
//! `modules` list. When it is, the upgrade touches a supervised process,
//! so the child's restart strategy and code_change ordering are in play
//! and an operator review is warranted.
//!
//! OTP reference: the `modules` field of a child spec tells the
//! `release_handler` which modules to suspend / code_change during a
//! release upgrade (`lib/sasl/src/release_handler.erl`). The start MFA
//! module is the behaviour module that the child process runs; changing
//! it across an upgrade requires careful sequencing.
//!
//! Conservative unknown handling: `Resolved::Unknown` start modules and
//! `Modules::Dynamic` are never matched -- we never fabricate a finding
//! from an unresolvable spec.

use rizer_childspec::{Modules, Resolved};
use rizer_symbols::Atom;

use crate::input::SupervisorModuleSpecs;
use crate::report::{ChildSpecRef, Finding, FindingKind, Severity};

/// Check whether `module_atom` is named in any of the given supervisor
/// child specs.
///
/// Returns zero or more findings -- one per (supervisor, via) pair that
/// matches the upgraded module. When `supervisor_child_specs` contains
/// multiple children that reference the module via the same (supervisor,
/// via) combination, the result is deduped to a single finding.
///
/// Conservative: `Resolved::Unknown` start modules and `Modules::Dynamic`
/// are never matched. `StartModule` is preferred over `ModulesList` when
/// a single child matches both (start is checked first; no double-emit per
/// child).
pub(crate) fn check(
    supervisor_child_specs: &[SupervisorModuleSpecs],
    module_atom: &Atom,
) -> Vec<Finding> {
    let mut findings: Vec<Finding> = Vec::new();

    for sms in supervisor_child_specs {
        let supervisor = &sms.supervisor;

        for child in &sms.specs.children {
            let via = match &child.start {
                Resolved::Known(start_mfa) if &start_mfa.module == module_atom => {
                    ChildSpecRef::StartModule
                }
                _ => {
                    // Start did not match; check the modules list.
                    match &child.modules {
                        Resolved::Known(Modules::List(mods)) if mods.contains(module_atom) => {
                            ChildSpecRef::ModulesList
                        }
                        _ => continue,
                    }
                }
            };

            // Emit a finding for this (supervisor, via) pair if we have
            // not already emitted one (dedup across multiple children that
            // happen to match the same supervisor + reference mode).
            let already_emitted = findings.iter().any(|f| {
                matches!(
                    &f.kind,
                    FindingKind::SupervisorChildModuleUpgraded {
                        supervisor: s,
                        via: v,
                        ..
                    } if s == supervisor && *v == via
                )
            });

            if already_emitted {
                continue;
            }

            let supervisor_name = supervisor.as_str().to_string();
            let module_name = module_atom.as_str().to_string();
            let via_description = match via {
                ChildSpecRef::StartModule => "start MFA module",
                ChildSpecRef::ModulesList => "`modules` list",
            };

            findings.push(Finding {
                severity: Severity::Risky,
                kind: FindingKind::SupervisorChildModuleUpgraded {
                    supervisor: supervisor.clone(),
                    module: module_atom.clone(),
                    via,
                },
                message: format!(
                    "module `{module_name}` is referenced as the {via_description} in a child \
                     spec of supervisor `{supervisor_name}`; upgrading it touches a supervised \
                     process -- verify the child's restart strategy and code_change ordering \
                     are accounted for in the upgrade plan"
                ),
            });
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use rizer_childspec::{
        ChildSpec, ChildType, Completeness, Modules, Resolved, RestartType, Shutdown, StartMfa,
        SupervisorChildSpecs,
    };
    use rizer_symbols::Atom;

    use super::*;
    use crate::input::SupervisorModuleSpecs;
    use crate::report::{ChildSpecRef, FindingKind, Severity};

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn child_with_start(module: &str) -> ChildSpec {
        ChildSpec {
            id: Resolved::Known(rizer_etf::Term::Atom(atom(module))),
            start: Resolved::Known(StartMfa {
                module: atom(module),
                function: atom("start_link"),
                arity: 1,
            }),
            restart: Resolved::Known(RestartType::Permanent),
            shutdown: Resolved::Known(Shutdown::Timeout(5000)),
            child_type: Resolved::Known(ChildType::Worker),
            modules: Resolved::Known(Modules::List(vec![atom(module)])),
            significant: Resolved::Known(false),
        }
    }

    fn child_with_modules_list_only(module: &str) -> ChildSpec {
        ChildSpec {
            id: Resolved::Known(rizer_etf::Term::Atom(atom("other_id"))),
            start: Resolved::Known(StartMfa {
                module: atom("other_module"),
                function: atom("start_link"),
                arity: 0,
            }),
            restart: Resolved::Known(RestartType::Permanent),
            shutdown: Resolved::Known(Shutdown::Timeout(5000)),
            child_type: Resolved::Known(ChildType::Worker),
            modules: Resolved::Known(Modules::List(vec![atom(module)])),
            significant: Resolved::Known(false),
        }
    }

    fn child_with_unknown_start() -> ChildSpec {
        ChildSpec {
            id: Resolved::Unknown,
            start: Resolved::Unknown,
            restart: Resolved::Known(RestartType::Permanent),
            shutdown: Resolved::Known(Shutdown::Timeout(5000)),
            child_type: Resolved::Known(ChildType::Worker),
            modules: Resolved::Unknown,
            significant: Resolved::Known(false),
        }
    }

    fn child_with_dynamic_modules(start_module: &str) -> ChildSpec {
        ChildSpec {
            id: Resolved::Known(rizer_etf::Term::Atom(atom(start_module))),
            start: Resolved::Known(StartMfa {
                module: atom("other_module"),
                function: atom("start_link"),
                arity: 0,
            }),
            restart: Resolved::Known(RestartType::Permanent),
            shutdown: Resolved::Known(Shutdown::Timeout(5000)),
            child_type: Resolved::Known(ChildType::Worker),
            modules: Resolved::Known(Modules::Dynamic),
            significant: Resolved::Known(false),
        }
    }

    fn supervisor_module_specs(
        supervisor: &str,
        children: Vec<ChildSpec>,
    ) -> SupervisorModuleSpecs {
        SupervisorModuleSpecs {
            supervisor: atom(supervisor),
            specs: SupervisorChildSpecs {
                children,
                completeness: Completeness::Complete,
            },
        }
    }

    // 1. Match on start module -> one SupervisorChildModuleUpgraded { via: StartModule }
    #[test]
    fn fires_on_start_module_match() {
        let sms = supervisor_module_specs("my_sup", vec![child_with_start("my_worker")]);
        let findings = check(&[sms], &atom("my_worker"));
        assert_eq!(findings.len(), 1);
        let f = &findings[0];
        assert_eq!(f.severity, Severity::Risky);
        assert!(
            matches!(
                &f.kind,
                FindingKind::SupervisorChildModuleUpgraded {
                    supervisor,
                    module,
                    via: ChildSpecRef::StartModule,
                } if supervisor.as_str() == "my_sup" && module.as_str() == "my_worker"
            ),
            "unexpected kind: {:?}",
            f.kind
        );
        assert!(
            f.message.contains("my_worker"),
            "message must name the module"
        );
        assert!(
            f.message.contains("my_sup"),
            "message must name the supervisor"
        );
    }

    // 2. Match on modules list -> { via: ModulesList }
    #[test]
    fn fires_on_modules_list_match() {
        let sms =
            supervisor_module_specs("my_sup", vec![child_with_modules_list_only("my_worker")]);
        let findings = check(&[sms], &atom("my_worker"));
        assert_eq!(findings.len(), 1);
        assert!(
            matches!(
                &findings[0].kind,
                FindingKind::SupervisorChildModuleUpgraded {
                    via: ChildSpecRef::ModulesList,
                    ..
                }
            ),
            "expected ModulesList, got: {:?}",
            findings[0].kind
        );
    }

    // 3. Child with start: Unknown and modules: Unknown -> NO finding
    #[test]
    fn no_finding_for_fully_unknown_child() {
        let sms = supervisor_module_specs("my_sup", vec![child_with_unknown_start()]);
        // The unknown child's start/modules are Unknown; no atom to match against.
        let findings = check(&[sms], &atom("my_worker"));
        assert!(
            findings.is_empty(),
            "Unknown start+modules must not produce a finding"
        );
    }

    // 4. modules: Known(Dynamic) -> NO finding (unless start matches)
    #[test]
    fn no_finding_for_dynamic_modules_when_start_does_not_match() {
        let sms =
            supervisor_module_specs("my_sup", vec![child_with_dynamic_modules("other_module")]);
        let findings = check(&[sms], &atom("my_worker"));
        assert!(
            findings.is_empty(),
            "Dynamic modules must not match; start module is other_module"
        );
    }

    // 5. Module not referenced by any child -> NO finding
    #[test]
    fn no_finding_when_module_not_in_any_child() {
        let sms = supervisor_module_specs("my_sup", vec![child_with_start("some_other_worker")]);
        let findings = check(&[sms], &atom("my_worker"));
        assert!(
            findings.is_empty(),
            "no finding when module is not referenced"
        );
    }

    // 6. supervisor_child_specs is an empty slice (simulating the None path
    //    handled in analyze.rs) -> no findings from the detector itself.
    //    The None -> CheckSkippedMissingInput path is tested in analyze.rs;
    //    here we confirm the detector produces nothing for an empty slice.
    #[test]
    fn no_finding_for_empty_supervisor_list() {
        let findings = check(&[], &atom("my_worker"));
        assert!(findings.is_empty(), "empty slice must produce no findings");
    }

    // 7. A child matching BOTH start and modules-list -> exactly ONE finding,
    //    via: StartModule (start is checked first).
    #[test]
    fn start_module_preferred_over_modules_list_when_both_match() {
        // child_with_start("my_worker") has start.module == "my_worker" AND
        // modules == List(["my_worker"]) -- both match.
        let sms = supervisor_module_specs("my_sup", vec![child_with_start("my_worker")]);
        let findings = check(&[sms], &atom("my_worker"));
        assert_eq!(findings.len(), 1, "exactly one finding for one child");
        assert!(
            matches!(
                &findings[0].kind,
                FindingKind::SupervisorChildModuleUpgraded {
                    via: ChildSpecRef::StartModule,
                    ..
                }
            ),
            "StartModule must be preferred over ModulesList"
        );
    }

    // Bonus: dedup -- two children in the same supervisor both referencing
    // the module via StartModule -> one finding, not two.
    #[test]
    fn dedup_across_multiple_matching_children_in_same_supervisor() {
        let sms = supervisor_module_specs(
            "my_sup",
            vec![child_with_start("my_worker"), child_with_start("my_worker")],
        );
        let findings = check(&[sms], &atom("my_worker"));
        assert_eq!(
            findings.len(),
            1,
            "dedup: only one finding per (supervisor, via)"
        );
    }

    // The dedup is keyed on (supervisor, via), NOT via alone: two DISTINCT
    // supervisors that each reference the same module must yield two findings
    // (one per supervisor). Guards against a future widening of the dedup key
    // that would collapse distinct supervisors.
    #[test]
    fn distinct_supervisors_each_yield_a_finding() {
        let specs = vec![
            supervisor_module_specs("sup_a", vec![child_with_start("my_worker")]),
            supervisor_module_specs("sup_b", vec![child_with_start("my_worker")]),
        ];
        let findings = check(&specs, &atom("my_worker"));
        assert_eq!(
            findings.len(),
            2,
            "distinct supervisors referencing the same module must not collapse"
        );
        let supervisors: Vec<&str> = findings
            .iter()
            .filter_map(|f| match &f.kind {
                FindingKind::SupervisorChildModuleUpgraded { supervisor, .. } => {
                    Some(supervisor.as_str())
                }
                _ => None,
            })
            .collect();
        assert!(supervisors.contains(&"sup_a") && supervisors.contains(&"sup_b"));
    }
}
