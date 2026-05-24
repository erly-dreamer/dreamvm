//! Attribute / compile-info change detectors.
//!
//! Two checks:
//! - `UnchangedVsnWithDiff`: the `-vsn` attribute didn't change despite
//!   other observable changes.
//! - `CompileEnvironmentChanged`: compiler version or compile options differ.

use rizer_beam_diff::{AttributesDiff, CompileInfoDiff, ModuleDiff};
use rizer_symbols::Atom;

use crate::report::{Finding, FindingKind, Severity};

/// Check whether the `-vsn` attribute is unchanged while the module diff
/// is otherwise non-empty.
pub(crate) fn check_vsn(
    attributes_diff: &AttributesDiff,
    module_diff: &ModuleDiff,
) -> Option<Finding> {
    let vsn_key: Atom = "vsn".parse().expect("static atom");

    // vsn is unchanged when it's not in added, removed, or changed.
    let vsn_changed = attributes_diff.added.contains_key(&vsn_key)
        || attributes_diff.removed.contains_key(&vsn_key)
        || attributes_diff.changed.contains_key(&vsn_key);

    if vsn_changed {
        return None;
    }

    // vsn is unchanged -- only report if anything else changed.
    // Remove the vsn axis from the "is anything different?" check by
    // asking if the diff is non-empty beyond vsn. Since vsn is in
    // attributes and we already know it didn't change, a non-empty diff
    // on any other axis qualifies.
    let something_else_changed = !module_diff.exports.is_empty()
        || !module_diff.imports.is_empty()
        || !module_diff.behaviours.is_empty()
        || !module_diff.compile_info.is_empty()
        || module_diff.absform.as_ref().is_some_and(|a| !a.is_empty())
        || has_non_vsn_attribute_change(attributes_diff, &vsn_key);

    if something_else_changed {
        Some(Finding {
            severity: Severity::Risky,
            kind: FindingKind::UnchangedVsnWithDiff,
            message: "the `-vsn` attribute did not change despite other observable \
                      differences in the module; OTP's release_handler passes `-vsn` \
                      as the `OldVsn` argument to `code_change/3`, so an unchanged \
                      vsn may cause `code_change` to misidentify the state version"
                .to_string(),
        })
    } else {
        None
    }
}

/// Check whether the compile-info changed (compiler version or options).
pub(crate) fn check_compile_env(compile_info_diff: &CompileInfoDiff) -> Option<Finding> {
    let compiler_version_changed = compile_info_diff.compiler_version_changed.is_some();
    let opts_changed = compile_info_diff.options_changed.is_some();

    if !compiler_version_changed && !opts_changed {
        return None;
    }

    let (old_cv, new_cv) = if let Some((old, new)) = &compile_info_diff.compiler_version_changed {
        (Some(old.clone()), Some(new.clone()))
    } else {
        (None, None)
    };

    // A wide compiler-version skip (different major component) is Risky.
    let severity = if let (Some(old), Some(new)) = (&old_cv, &new_cv) {
        if otp_major_version_differs(old, new) {
            Severity::Risky
        } else {
            Severity::Info
        }
    } else {
        Severity::Info
    };

    Some(Finding {
        severity,
        kind: FindingKind::CompileEnvironmentChanged {
            old_compiler_version: old_cv,
            new_compiler_version: new_cv,
        },
        message: "compile environment changed between old and new BEAM".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn has_non_vsn_attribute_change(diff: &AttributesDiff, vsn_key: &Atom) -> bool {
    diff.added.keys().any(|k| k != vsn_key)
        || diff.removed.keys().any(|k| k != vsn_key)
        || diff.changed.keys().any(|k| k != vsn_key)
}

/// Returns `true` when the two OTP release strings have major version numbers
/// that differ by more than one (a "wide" skip per the scope doc).
///
/// A single-major skip (e.g. 27 -> 28) maps to `Info`; only 27 -> 29 or
/// wider maps to `Risky`. When either string cannot be parsed, returns
/// `false` (conservative -- don't escalate on unparseable input).
fn otp_major_version_differs(old: &str, new: &str) -> bool {
    let old_major = parse_major(old);
    let new_major = parse_major(new);
    match (old_major, new_major) {
        (Some(o), Some(n)) => o.abs_diff(n) > 1,
        _ => false,
    }
}

fn parse_major(release: &str) -> Option<u32> {
    release.split('.').next().and_then(|s| s.parse().ok())
}

#[cfg(test)]
mod tests {
    use rizer_beam_diff::{
        AttributesDiff, BehavioursDiff, CompileInfoDiff, ExportsDiff, ImportsDiff, ModuleDiff,
        ModuleNameDiff,
    };
    use rizer_etf::Term;
    use rizer_symbols::{Atom, ModuleRef};

    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn empty_module_diff() -> ModuleDiff {
        ModuleDiff {
            module_name: ModuleNameDiff::Same(ModuleRef::Erlang(atom("test"))),
            exports: ExportsDiff::default(),
            imports: ImportsDiff::default(),
            attributes: AttributesDiff::default(),
            behaviours: BehavioursDiff::default(),
            compile_info: CompileInfoDiff::default(),
            absform: None,
        }
    }

    #[test]
    fn parse_major_standard_release_strings() {
        assert_eq!(parse_major("28.0"), Some(28));
        assert_eq!(parse_major("27.3.1"), Some(27));
        assert_eq!(parse_major("26"), Some(26));
    }

    #[test]
    fn parse_major_edge_cases() {
        assert_eq!(parse_major(""), None, "empty string returns None");
        assert_eq!(parse_major("."), None, "leading dot returns None");
        assert_eq!(parse_major("abc.0"), None, "non-numeric major returns None");
        assert_eq!(
            parse_major("28.abc"),
            Some(28),
            "non-numeric minor is ignored"
        );
    }

    #[test]
    fn otp_major_version_differs_detects_cross_major() {
        // Wide skip (>1 major): Risky.
        assert!(otp_major_version_differs("27.0", "29.0"));
        assert!(otp_major_version_differs("26.0", "28.0"));
        // Single-major skip (exactly 1): not wide, stays Info.
        assert!(!otp_major_version_differs("27.0", "28.0"));
        assert!(!otp_major_version_differs("28.0", "28.1"));
        assert!(!otp_major_version_differs("28.0", "28.0"));
    }

    #[test]
    fn otp_major_version_differs_returns_false_on_unparseable_input() {
        // When either side cannot be parsed, be conservative: return false.
        assert!(!otp_major_version_differs("", "28.0"));
        assert!(!otp_major_version_differs("28.0", ""));
        assert!(!otp_major_version_differs("abc", "28.0"));
    }

    #[test]
    fn unchanged_vsn_with_diff_fires_when_other_attribute_added() {
        let mut attrs = AttributesDiff::default();
        attrs
            .added
            .insert(atom("author"), vec![Term::Atom(atom("me"))]);

        let module_diff = empty_module_diff();
        let found = check_vsn(&attrs, &module_diff);
        let found = found.expect("UnchangedVsnWithDiff must fire when non-vsn attribute changed");
        assert!(
            matches!(found.kind, FindingKind::UnchangedVsnWithDiff),
            "expected UnchangedVsnWithDiff, got: {:?}",
            found.kind
        );
        assert_eq!(found.severity, Severity::Risky);
    }

    #[test]
    fn unchanged_vsn_message_attributes_failure_to_code_change_oldvsn() {
        // OTP's release_handler records {Mod, OldVsn, NewVsn} in add_vsns/3
        // (release_handler_1.erl:752-762) and passes OldVsn as the first
        // argument to code_change/3 (release_handler_1.erl:411-431). The
        // message must attribute the risk to that OldVsn argument, not to
        // an imagined release_handler "sequencing" or "skip" behaviour.
        let mut attrs = AttributesDiff::default();
        attrs
            .added
            .insert(atom("author"), vec![Term::Atom(atom("me"))]);

        let module_diff = empty_module_diff();
        let found =
            check_vsn(&attrs, &module_diff).expect("UnchangedVsnWithDiff must fire on this input");
        assert!(
            found.message.contains("OldVsn"),
            "message must reference the OldVsn argument; got: {}",
            found.message
        );
        assert!(
            found.message.contains("code_change"),
            "message must reference code_change; got: {}",
            found.message
        );
        assert!(
            !found.message.contains("sequence"),
            "message must not claim release_handler `sequences` upgrades \
             via -vsn; got: {}",
            found.message
        );
        assert!(
            !found.message.contains("skip"),
            "message must not claim release_handler may `skip` modules \
             with unchanged vsn; got: {}",
            found.message
        );
    }
}
