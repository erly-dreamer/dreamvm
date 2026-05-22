//! Projection from typed [`Finding`] / [`SafetyReport`] values into
//! `rizer_diagnostics::Diagnostic` values.
//!
//! The typed `FindingKind` enum stays the canonical shape: it carries
//! crate-specific structured payloads (`BTreeSet<Pid>`, `ChangeConfidence`,
//! embedded `FunctionSpecDiff`) that the cross-analyzer `Diagnostic` shape
//! does not generalise. The projection is the lossy uniform shape that
//! renderers, LSP bridges, and CI batch tooling reach for.
//!
//! See `docs/crates/rizer-diagnostics.md` for the cross-cutting design and
//! `docs/crates/rizer-hcr-safety.md` for the per-kind code mapping.
//!
//! Severity mapping (HCR-safety -> Diagnostics):
//!
//! - [`Severity::Info`]   -> [`DiagSeverity::Note`]
//! - [`Severity::Safe`]   -> [`DiagSeverity::Note`]
//! - [`Severity::Risky`]  -> [`DiagSeverity::Warning`]
//! - [`Severity::Unsafe`] -> [`DiagSeverity::Error`]
//!
//! `Severity::Info` and `Severity::Safe` collapse onto `Note`: in
//! Diagnostics terms both are non-promoting context. The HCR-side `Verdict`
//! aggregator preserves the four-level distinction internally.

use rizer_diagnostics::{Diagnostic, DiagnosticCode, Severity as DiagSeverity};

use crate::report::{Finding, FindingKind, SafetyReport, Severity};

/// HCR-safety's namespace half of every emitted [`DiagnosticCode`].
const NAMESPACE: &str = "hcr-safety";

impl SafetyReport {
    /// Render every finding in this report as a [`Diagnostic`].
    ///
    /// Order is preserved (matches `findings`). The rendered messages
    /// reuse the typed finding's `message` verbatim. None of the typed
    /// `FindingKind` payload data carries source-text spans yet, so all
    /// produced diagnostics have `primary_span: None`. Adding spans is
    /// in-domain follow-on work that lands when at least one detector
    /// has a source-side anchor (e.g. spec parsing surfaces `Anno`).
    pub fn to_diagnostics(&self) -> Vec<Diagnostic> {
        self.findings.iter().map(Finding::to_diagnostic).collect()
    }
}

impl Finding {
    /// Project a single finding into a [`Diagnostic`].
    ///
    /// Lossy: structured payload fields stay in `self.kind`; the
    /// diagnostic carries severity, code, and message only.
    ///
    /// Severity collapse: `Info` and `Safe` both map to
    /// [`DiagSeverity::Note`]; `Risky` maps to
    /// [`DiagSeverity::Warning`]; `Unsafe` maps to
    /// [`DiagSeverity::Error`].
    pub fn to_diagnostic(&self) -> Diagnostic {
        Diagnostic::new(
            map_severity(self.severity),
            DiagnosticCode::new(NAMESPACE, finding_slug(&self.kind)),
            self.message.clone(),
        )
    }
}

fn map_severity(s: Severity) -> DiagSeverity {
    match s {
        Severity::Info | Severity::Safe => DiagSeverity::Note,
        Severity::Risky => DiagSeverity::Warning,
        Severity::Unsafe => DiagSeverity::Error,
    }
}

/// Stable slug per [`FindingKind`] variant. Renaming a slug is a breaking
/// change for tools suppressing or routing diagnostics by code.
fn finding_slug(kind: &FindingKind) -> &'static str {
    match kind {
        FindingKind::ModuleNameDiffers { .. } => "module-name-differs",
        FindingKind::ParseError { .. } => "parse-error",
        FindingKind::SpecParameterNarrowed { .. } => "spec-parameter-narrowed",
        FindingKind::SpecReturnWidened { .. } => "spec-return-widened",
        FindingKind::SpecAmbiguous { .. } => "spec-ambiguous",
        FindingKind::ExportRemoved { .. } => "export-removed",
        FindingKind::ExportArityChanged { .. } => "export-arity-changed",
        FindingKind::CallbackAdded { .. } => "callback-added",
        FindingKind::CallbackRemoved { .. } => "callback-removed",
        FindingKind::CallbackSignatureChanged { .. } => "callback-signature-changed",
        FindingKind::BehaviourMembershipChanged { .. } => "behaviour-membership-changed",
        FindingKind::GenServerStateShapeChange { .. } => "gen-server-state-shape-change",
        FindingKind::LoadWouldKill { .. } => "load-would-kill",
        FindingKind::SoftPurgeWouldBlock { .. } => "soft-purge-would-block",
        FindingKind::AppupActionWithoutDiff { .. } => "appup-action-without-diff",
        FindingKind::DiffWithoutAppupAction => "diff-without-appup-action",
        FindingKind::SoftUpdateWithStateChange => "soft-update-with-state-change",
        FindingKind::UnchangedVsnWithDiff => "unchanged-vsn-with-diff",
        FindingKind::CompileEnvironmentChanged { .. } => "compile-environment-changed",
        FindingKind::ApplicationCallbackModuleUpgraded { .. } => {
            "application-callback-module-upgraded"
        }
        FindingKind::SupervisorChildModuleUpgraded { .. } => "supervisor-child-module-upgraded",
        FindingKind::CheckSkippedMissingInput { .. } => "check-skipped-missing-input",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{Finding, FindingKind, SafetyReport, Verdict};
    use rizer_symbols::{FunctionRef, ModuleRef};

    fn skipped_finding() -> Finding {
        Finding {
            severity: Severity::Info,
            kind: FindingKind::CheckSkippedMissingInput {
                check: "x",
                missing: "y",
            },
            message: "check skipped".to_string(),
        }
    }

    #[test]
    fn severity_mapping_collapses_info_and_safe_onto_note() {
        assert_eq!(map_severity(Severity::Info), DiagSeverity::Note);
        assert_eq!(map_severity(Severity::Safe), DiagSeverity::Note);
        assert_eq!(map_severity(Severity::Risky), DiagSeverity::Warning);
        assert_eq!(map_severity(Severity::Unsafe), DiagSeverity::Error);
    }

    #[test]
    fn slug_is_kebab_case_per_variant() {
        let module = ModuleRef::Erlang("m".parse().unwrap());
        let f = Finding {
            severity: Severity::Unsafe,
            kind: FindingKind::ExportRemoved {
                function: FunctionRef::new(module, "foo".parse().unwrap(), 2),
            },
            message: "exported foo/2 was removed".to_string(),
        };
        let d = f.to_diagnostic();
        assert_eq!(d.code.namespace, "hcr-safety");
        assert_eq!(d.code.slug, "export-removed");
        assert_eq!(d.severity, DiagSeverity::Error);
        assert_eq!(d.message, "exported foo/2 was removed");
        assert!(d.primary_span.is_none());
        assert!(d.notes.is_empty());
    }

    #[test]
    fn report_to_diagnostics_preserves_order() {
        let report = SafetyReport {
            verdict: Verdict::Safe,
            findings: vec![
                skipped_finding(),
                Finding {
                    severity: Severity::Risky,
                    kind: FindingKind::SoftUpdateWithStateChange,
                    message: "soft update with state change".to_string(),
                },
            ],
            module: ModuleRef::Erlang("m".parse().unwrap()),
        };
        let diags = report.to_diagnostics();
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].code.slug, "check-skipped-missing-input");
        assert_eq!(diags[0].severity, DiagSeverity::Note);
        assert_eq!(diags[1].code.slug, "soft-update-with-state-change");
        assert_eq!(diags[1].severity, DiagSeverity::Warning);
    }
}
