//! Code-server-state findings.
//!
//! Requires a `rizer_code_server_model::Snapshot`. When the snapshot is
//! absent the caller emits a `CheckSkippedMissingInput` finding instead.
//!
//! Two checks:
//! - `LoadWouldKill`: simulates loading the new module and surfaces
//!   any processes that would be killed by an auto-purge.
//! - `SoftPurgeWouldBlock`: when the appup specifies `soft_purge`, checks
//!   whether the current old-code holders would block the soft purge.

use rizer_appup::{Appup, Instruction, PurgeKind};
use rizer_code_server_model::{LoadOutcome, ModuleVersion, Snapshot, would_load, would_soft_purge};
use rizer_symbols::Atom;

use crate::report::{Finding, FindingKind, Severity};

/// Simulate loading the new module into the code-server snapshot and emit
/// a finding if processes would be killed.
pub(crate) fn check_load_would_kill(
    snap: &Snapshot,
    module_atom: &Atom,
    appup: Option<&Appup>,
) -> Option<Finding> {
    // Use a synthetic new version label. The exact label is opaque to the
    // model; "new" differs from any realistic existing label.
    let new_ver = ModuleVersion("new".to_string());

    let (_new_snap, outcome) = would_load(snap, module_atom, new_ver);

    if let LoadOutcome::LoadedWithAutoPurge { killed } = outcome {
        if killed.is_empty() {
            return None;
        }

        let appup_pre_purge = appup.and_then(|a| pre_purge_for_module(a, module_atom));

        let severity = if appup_pre_purge == Some(PurgeKind::SoftPurge) {
            // Appup asked for soft purge but the load would kill processes.
            Severity::Unsafe
        } else {
            // Brutal purge or unspecified: operator may have intended this.
            Severity::Risky
        };

        return Some(Finding {
            severity,
            kind: FindingKind::LoadWouldKill {
                killed: killed.clone(),
                appup_pre_purge,
            },
            message: format!(
                "loading the new module would auto-purge old code and kill \
                 {} process(es); appup pre-purge: {}",
                killed.len(),
                match appup_pre_purge {
                    Some(PurgeKind::SoftPurge) => "soft_purge",
                    Some(PurgeKind::BrutalPurge) => "brutal_purge",
                    None => "not specified",
                }
            ),
        });
    }

    None
}

/// Check whether a soft purge would be blocked by current old-code holders.
///
/// Only emitted when the appup specifies `soft_purge` as the pre-purge
/// policy for this module.
pub(crate) fn check_soft_purge_would_block(
    snap: &Snapshot,
    module_atom: &Atom,
    appup: Option<&Appup>,
) -> Option<Finding> {
    // Only check when the appup specifies soft_purge.
    let pre_purge = appup.and_then(|a| pre_purge_for_module(a, module_atom))?;
    if pre_purge != PurgeKind::SoftPurge {
        return None;
    }

    let (_new_snap, outcome) = would_soft_purge(snap, module_atom);

    use rizer_code_server_model::SoftPurgeOutcome;
    if let SoftPurgeOutcome::BlockedByHolders { holders } = outcome {
        if holders.is_empty() {
            return None;
        }
        return Some(Finding {
            severity: Severity::Unsafe,
            kind: FindingKind::SoftPurgeWouldBlock {
                holders: holders.clone(),
            },
            message: format!(
                "appup specifies `soft_purge` but {} process(es) are \
                 holding old code; the soft purge will fail and block the \
                 upgrade",
                holders.len()
            ),
        });
    }

    None
}

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

/// Find the declared pre-purge policy for a module in the appup upgrade
/// instructions (first matching instruction wins, mirroring OTP's
/// appup_search_for_version/2 first-match semantics at the module level).
fn pre_purge_for_module(appup: &Appup, module_atom: &Atom) -> Option<PurgeKind> {
    for vi in &appup.upgrades {
        for instr in &vi.instructions {
            match instr {
                Instruction::Update(u) if &u.module == module_atom => {
                    return Some(u.pre_purge);
                }
                Instruction::LoadModule(l) if &l.module == module_atom => {
                    return Some(l.pre_purge);
                }
                _ => {}
            }
        }
    }
    None
}
