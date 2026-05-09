//! Module-identity sanity check.

use rizer_beam_diff::ModuleNameDiff;
use rizer_symbols::ModuleRef;

use crate::report::{Finding, FindingKind, Severity};

/// Format a `ModuleRef` as its canonical BEAM atom string for messages.
fn module_str(m: &ModuleRef) -> String {
    match m.to_atom() {
        Ok(a) => a.as_str().to_string(),
        Err(_) => format!("{m:?}"),
    }
}

/// Check that both sides claim the same module identity.
///
/// If they disagree, returns an `Unsafe` finding. The caller short-circuits
/// further analysis after this.
pub(crate) fn check(diff_module_name: &ModuleNameDiff) -> Option<Finding> {
    match diff_module_name {
        ModuleNameDiff::Same(_) => None,
        ModuleNameDiff::Changed { left, right } => {
            let left_str = module_str(left);
            let right_str = module_str(right);
            Some(Finding {
                severity: Severity::Unsafe,
                kind: FindingKind::ModuleNameDiffers {
                    old: left.clone(),
                    new: right.clone(),
                },
                message: format!(
                    "old BEAM is module `{left_str}` but new BEAM is module `{right_str}`; \
                     these are not the same module and the rest of the analysis is moot"
                ),
            })
        }
    }
}
