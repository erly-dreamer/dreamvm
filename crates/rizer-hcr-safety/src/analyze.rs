//! Orchestration: extract upstream structures, run each detector,
//! aggregate the verdict.

use rizer_beam_diff::{BeamDiffError, CompiledModule, ModuleDiff, from_parsed_beam};
use rizer_beam_format::ParsedBeam;
use rizer_spec::SpecDb;
use rizer_spec_diff::{SpecDiff, diff_specs};
use rizer_symbols::ModuleRef;

use crate::detect;
use crate::input::HcrSafetyInput;
use crate::report::{Finding, FindingKind, SafetyReport, Severity, Verdict};

// Stable check-label strings used in CheckSkippedMissingInput findings.
const CHECK_CODE_SERVER: &str = "code-server state analysis";
const CHECK_APPUP: &str = "appup alignment";
const CHECK_RELUP: &str = "relup instruction alignment";
const CHECK_RELEASE: &str = "release app-graph analysis";
const CHECK_APP_CALLBACK: &str = "application callback module detection";
const CHECK_CHILD_SPEC: &str = "supervisor-child-spec-module";
const MISSING_CODE_SERVER: &str = "code_server snapshot";
const MISSING_APPUP: &str = "appup";
const MISSING_RELUP: &str = "relup";
const MISSING_RELEASE: &str = "release";
const MISSING_APP_RESOURCE: &str = "app resource";
const MISSING_SUPERVISOR_CHILD_SPECS: &str = "supervisor_child_specs";

/// Run the full HCR safety analysis over the given inputs.
///
/// Total over the input shape: never returns `Err`. Structural problems
/// (mismatched module names, parse failures) surface as findings.
pub fn analyze(input: &HcrSafetyInput<'_>) -> SafetyReport {
    let mut findings: Vec<Finding> = Vec::new();

    // -- Extract old-side CompiledModule --------------------------------------
    let (old_compiled, old_module_ref) = match build_compiled_module(input.old_module) {
        Ok(cm) => {
            let mref = cm.module.clone();
            (cm, mref)
        }
        Err(e) => {
            // Cannot proceed without at least one valid side.
            findings.push(parse_error_finding("old", &e));
            return report_with(
                findings,
                ModuleRef::Erlang("unknown".parse().expect("static atom")),
            );
        }
    };

    // -- Extract new-side CompiledModule --------------------------------------
    let new_compiled = match build_compiled_module(input.new_module) {
        Ok(cm) => cm,
        Err(e) => {
            findings.push(parse_error_finding("new", &e));
            return report_with(findings, old_module_ref);
        }
    };

    // -- Module-identity check -----------------------------------------------
    let module_diff: ModuleDiff = rizer_beam_diff::diff_modules(&old_compiled, &new_compiled);

    if let Some(f) = detect::module_identity::check(&module_diff.module_name) {
        findings.push(f);
        // Short-circuit: downstream checks assume same module.
        return report_with(findings, old_module_ref);
    }

    // From here on both sides agree on module identity.
    let module_ref = old_module_ref.clone();

    // Canonical BEAM atom for this module (needed by some detectors).
    let module_atom = module_ref.to_atom().unwrap_or_else(|_| {
        // Fall back: use the old side's raw atom directly.
        match &old_compiled.module {
            ModuleRef::Erlang(a) => a.clone(),
            _ => "unknown".parse().expect("static atom"),
        }
    });

    // -- Build SpecDbs -------------------------------------------------------
    let old_spec_db = build_spec_db(&old_compiled, &module_ref);
    let new_spec_db = build_spec_db(&new_compiled, &module_ref);

    // Only diff specs when we have both.
    let spec_diff_opt: Option<SpecDiff> = match (&old_spec_db, &new_spec_db) {
        (Some(old_db), Some(new_db)) => Some(diff_specs(old_db, new_db)),
        _ => None,
    };

    // -- Spec findings -------------------------------------------------------
    if let Some(ref sd) = spec_diff_opt {
        findings.extend(detect::spec::check(sd));
    }

    // -- Export findings -----------------------------------------------------
    findings.extend(detect::export::check(&module_diff.exports));

    // -- Behaviour / callback findings ---------------------------------------
    if let Some(ref absform_diff) = module_diff.absform {
        findings.extend(detect::behaviour::check_callback_presence(absform_diff));
    }
    if let Some(ref sd) = spec_diff_opt {
        findings.extend(detect::behaviour::check_callback_signatures(sd));
    }
    if let Some(f) = detect::behaviour::check_behaviour_membership(&module_diff.behaviours) {
        findings.push(f);
    }

    // -- gen_server state-shape findings -------------------------------------
    let gen_server_state_changed =
        if let (Some(absform_diff), Some(sd)) = (&module_diff.absform, &spec_diff_opt) {
            let f = detect::gen_server_state::check(
                &new_compiled,
                absform_diff,
                &module_diff.behaviours,
                sd,
            );
            let changed = f.as_ref().is_some_and(|finding| {
                matches!(&finding.kind, FindingKind::GenServerStateShapeChange { .. })
            });
            if let Some(f) = f {
                findings.push(f);
            }
            changed
        } else {
            false
        };

    // -- Code-server-state findings ------------------------------------------
    if let Some(snap) = input.code_server {
        if let Some(f) = detect::code_server::check_load_would_kill(
            snap,
            &module_atom,
            input.appup,
            input.upgrade.as_ref(),
        ) {
            findings.push(f);
        }
        if let Some(f) = detect::code_server::check_soft_purge_would_block(
            snap,
            &module_atom,
            input.appup,
            input.upgrade.as_ref(),
        ) {
            findings.push(f);
        }
    } else {
        findings.push(skipped_finding(CHECK_CODE_SERVER, MISSING_CODE_SERVER));
    }

    // -- Appup vs diff alignment ---------------------------------------------
    if let Some(appup) = input.appup {
        findings.extend(detect::appup_diff::check(
            appup,
            &module_diff,
            &module_atom,
            gen_server_state_changed,
            input.upgrade.as_ref(),
        ));
    } else {
        findings.push(skipped_finding(CHECK_APPUP, MISSING_APPUP));
    }

    // -- Relup alignment (future findings; note absence) ---------------------
    if input.relup.is_none() {
        findings.push(skipped_finding(CHECK_RELUP, MISSING_RELUP));
    }

    // -- Release app-graph analysis (future findings; note absence) ----------
    if input.release.is_none() {
        findings.push(skipped_finding(CHECK_RELEASE, MISSING_RELEASE));
    }

    // -- Application callback module detection -------------------------------
    if let Some(app) = input.app_resource {
        if let Some(f) = detect::app_callback::check(app, &module_atom) {
            findings.push(f);
        }
    } else {
        findings.push(skipped_finding(CHECK_APP_CALLBACK, MISSING_APP_RESOURCE));
    }

    // -- Supervisor child-spec module detection ------------------------------
    if let Some(scs) = input.supervisor_child_specs {
        findings.extend(detect::child_spec::check(scs, &module_atom));
    } else {
        findings.push(skipped_finding(
            CHECK_CHILD_SPEC,
            MISSING_SUPERVISOR_CHILD_SPECS,
        ));
    }

    // -- Attribute / compile-info findings -----------------------------------
    if let Some(f) = detect::attributes::check_vsn(&module_diff.attributes, &module_diff) {
        findings.push(f);
    }
    if let Some(f) = detect::attributes::check_compile_env(&module_diff.compile_info) {
        findings.push(f);
    }

    report_with(findings, module_ref)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a `CompiledModule` from a `ParsedBeam`.
fn build_compiled_module(parsed: &ParsedBeam<'_>) -> Result<CompiledModule, BeamDiffError> {
    from_parsed_beam(parsed)
}

/// Build a `SpecDb` from a `CompiledModule`'s abstract form, if present.
///
/// Returns `None` when the abstract form is absent (stripped BEAM) or when
/// the spec parse fails (unusual; logged implicitly by returning None).
fn build_spec_db(cm: &CompiledModule, module_ref: &ModuleRef) -> Option<SpecDb> {
    let forms = cm.abstract_form.as_deref()?;
    rizer_spec::from_forms(module_ref.clone(), forms).ok()
}

/// Construct a `CheckSkippedMissingInput` finding.
fn skipped_finding(check: &'static str, missing: &'static str) -> Finding {
    Finding {
        severity: Severity::Info,
        kind: FindingKind::CheckSkippedMissingInput { check, missing },
        message: format!("check `{check}` was skipped because `{missing}` was not provided"),
    }
}

/// Construct a finding for a `BeamDiffError` on one of the two input BEAMs.
fn parse_error_finding(side: &'static str, err: &BeamDiffError) -> Finding {
    Finding {
        severity: Severity::Unsafe,
        kind: FindingKind::ParseError {
            side,
            detail: err.to_string(),
        },
        message: format!("failed to extract CompiledModule from {side} BEAM: {err}"),
    }
}

/// Aggregate findings into a `SafetyReport`.
fn report_with(findings: Vec<Finding>, module: ModuleRef) -> SafetyReport {
    let verdict = aggregate_verdict(&findings);
    SafetyReport {
        verdict,
        findings,
        module,
    }
}

/// Compute the most-severe verdict from a list of findings.
///
/// Severity ordering: Unsafe > Risky > Safe > Info.
/// Info findings do not promote the verdict.
/// An empty list (or only Info findings) -> `Verdict::Safe`.
pub fn aggregate_verdict(findings: &[Finding]) -> Verdict {
    let mut verdict = Verdict::Safe;
    for f in findings {
        let candidate = match f.severity {
            Severity::Unsafe => Verdict::Unsafe,
            Severity::Risky => Verdict::Risky,
            Severity::Safe => Verdict::Safe,
            // Info does not promote the verdict.
            Severity::Info => continue,
        };
        if candidate > verdict {
            verdict = candidate;
        }
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_error_finding_emits_parse_error_kind() {
        use rizer_erl_ast::Anno;
        let err = BeamDiffError::MissingModuleAtom {
            anno: Box::new(Anno::default()),
        };
        let f = parse_error_finding("old", &err);
        assert_eq!(f.severity, Severity::Unsafe);
        assert!(
            matches!(&f.kind, FindingKind::ParseError { side, .. } if *side == "old"),
            "expected ParseError(old), got: {:?}",
            f.kind
        );
    }
}
