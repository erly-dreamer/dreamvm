//! Property tests covering verdict aggregation and total-function properties.
//!
//! Two properties:
//! 1. Verdict aggregation: a report's verdict equals the most-severe
//!    finding's severity, with no findings -> `Safe`, only Info -> `Safe`.
//! 2. Total-function: `analyze` does not panic on constructed inputs.

use proptest::prelude::*;

use rizer_beam_format::ParsedBeam;
use rizer_hcr_safety::{
    ChangeConfidence, Finding, FindingKind, HcrSafetyInput, Severity, Verdict, aggregate_verdict,
    analyze,
};
use rizer_symbols::{Atom, FunctionRef, ModuleRef};

// ---------------------------------------------------------------------------
// Fixture bytes
// ---------------------------------------------------------------------------

const SAFE_RECOMPILE_V1: &[u8] = include_bytes!("fixtures/safe-recompile/v1.beam");
const SAFE_RECOMPILE_V2: &[u8] = include_bytes!("fixtures/safe-recompile/v2.beam");
const EXPORT_REMOVED_V1: &[u8] = include_bytes!("fixtures/export-removed/v1.beam");
const EXPORT_REMOVED_V2: &[u8] = include_bytes!("fixtures/export-removed/v2.beam");

// ---------------------------------------------------------------------------
// Strategies
// ---------------------------------------------------------------------------

fn arb_severity() -> impl Strategy<Value = Severity> {
    prop_oneof![
        Just(Severity::Info),
        Just(Severity::Safe),
        Just(Severity::Risky),
        Just(Severity::Unsafe),
    ]
}

fn arb_atom() -> impl Strategy<Value = Atom> {
    prop_oneof![
        Just(Atom::from_utf8(b"ok").unwrap()),
        Just(Atom::from_utf8(b"error").unwrap()),
        Just(Atom::from_utf8(b"module_a").unwrap()),
        Just(Atom::from_utf8(b"f").unwrap()),
    ]
}

fn arb_module_ref() -> impl Strategy<Value = ModuleRef> {
    arb_atom().prop_map(ModuleRef::Erlang)
}

fn arb_function_ref() -> impl Strategy<Value = FunctionRef> {
    (arb_module_ref(), arb_atom(), 0u8..=3u8)
        .prop_map(|(module, name, arity)| FunctionRef::new(module, name, arity))
}

/// A small set of constructible `FindingKind` variants that do not require
/// complex upstream types. Used to generate synthetic findings for
/// verdict-aggregation tests.
fn arb_finding_kind() -> impl Strategy<Value = FindingKind> {
    prop_oneof![
        Just(FindingKind::DiffWithoutAppupAction),
        Just(FindingKind::SoftUpdateWithStateChange),
        Just(FindingKind::UnchangedVsnWithDiff),
        arb_function_ref().prop_map(|f| FindingKind::ExportRemoved { function: f }),
        arb_function_ref().prop_map(|f| FindingKind::CallbackAdded { function: f }),
        arb_function_ref().prop_map(|f| FindingKind::SpecReturnWidened { function: f }),
        arb_function_ref().prop_map(|f| FindingKind::SpecParameterNarrowed { function: f }),
        (
            Just(false),
            prop_oneof![
                Just(ChangeConfidence::High),
                Just(ChangeConfidence::Medium),
                Just(ChangeConfidence::Low),
            ]
        )
            .prop_map(|(has_cc, conf)| FindingKind::GenServerStateShapeChange {
                has_code_change: has_cc,
                confidence: conf,
            }),
        (Just("appup-check"), Just("code_server")).prop_map(|(check, missing)| {
            FindingKind::CheckSkippedMissingInput { check, missing }
        }),
    ]
}

fn arb_finding() -> impl Strategy<Value = Finding> {
    (arb_severity(), arb_finding_kind()).prop_map(|(severity, kind)| Finding {
        severity,
        kind,
        message: "generated".to_string(),
    })
}

fn arb_findings() -> impl Strategy<Value = Vec<Finding>> {
    prop::collection::vec(arb_finding(), 0..8)
}

// ---------------------------------------------------------------------------
// Verdict-aggregation property
// ---------------------------------------------------------------------------

// Verdict-aggregation property: `aggregate_verdict` returns the most-severe
// finding's severity, with no findings -> Safe, only Info findings -> Safe.
proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        ..ProptestConfig::default()
    })]

    #[test]
    fn verdict_equals_most_severe_finding(findings in arb_findings()) {
        // Derive the expected verdict from the spec rule, independent of the
        // implementation under test.
        let expected = {
            let mut v = Verdict::Safe;
            for f in &findings {
                let candidate = match f.severity {
                    Severity::Unsafe => Verdict::Unsafe,
                    Severity::Risky => Verdict::Risky,
                    Severity::Safe => Verdict::Safe,
                    Severity::Info => continue,
                };
                if candidate > v {
                    v = candidate;
                }
            }
            v
        };

        // Call the implementation under test.
        let actual = aggregate_verdict(&findings);
        prop_assert_eq!(actual, expected);
    }

    /// An empty findings list always produces Safe.
    #[test]
    fn empty_findings_implies_safe(_seed in 0u32..100u32) {
        prop_assert_eq!(aggregate_verdict(&[]), Verdict::Safe);
    }

    /// Only Info findings -> Verdict::Safe.
    #[test]
    fn only_info_findings_implies_safe(n in 0usize..5usize) {
        let findings: Vec<Finding> = (0..n)
            .map(|_| Finding {
                severity: Severity::Info,
                kind: FindingKind::CheckSkippedMissingInput {
                    check: "test",
                    missing: "none",
                },
                message: "info".to_string(),
            })
            .collect();

        prop_assert_eq!(aggregate_verdict(&findings), Verdict::Safe);
    }
}

// ---------------------------------------------------------------------------
// Total-function property
// ---------------------------------------------------------------------------

// Total-function property: analyze does not panic on fixture pairs.
proptest! {
    #![proptest_config(ProptestConfig {
        cases: 16,
        ..ProptestConfig::default()
    })]

    #[test]
    fn analyze_safe_recompile_does_not_panic(_seed in 0u32..16u32) {
        let old = ParsedBeam::parse(SAFE_RECOMPILE_V1).expect("parses");
        let new = ParsedBeam::parse(SAFE_RECOMPILE_V2).expect("parses");
        let _report = analyze(&HcrSafetyInput {
            old_module: &old,
            new_module: &new,
            appup: None,
            relup: None,
            release: None,
            code_server: None,
            upgrade: None,
            app_resource: None,
            supervisor_child_specs: None,
        });
    }

    #[test]
    fn analyze_export_removed_does_not_panic(_seed in 0u32..16u32) {
        let old = ParsedBeam::parse(EXPORT_REMOVED_V1).expect("parses");
        let new = ParsedBeam::parse(EXPORT_REMOVED_V2).expect("parses");
        let _report = analyze(&HcrSafetyInput {
            old_module: &old,
            new_module: &new,
            appup: None,
            relup: None,
            release: None,
            code_server: None,
            upgrade: None,
            app_resource: None,
            supervisor_child_specs: None,
        });
    }
}
