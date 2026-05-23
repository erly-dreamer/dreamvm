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
// Helpers
// ---------------------------------------------------------------------------

/// Find the declared pre-purge policy for a module in the appup instruction
/// sequences (first matching instruction wins, mirroring OTP's
/// appup_search_for_version/2 first-match semantics at the module level).
///
/// Both upgrade and downgrade sequences are searched so that downgrade
/// scenarios (`release_handler:downgrade_app/2,3`) return the correct
/// pre-purge policy rather than `None`.
fn pre_purge_for_module(appup: &Appup, module_atom: &Atom) -> Option<PurgeKind> {
    let all_sequences = appup.upgrades.iter().chain(appup.downgrades.iter());
    for vi in all_sequences {
        for instr in &vi.instructions {
            match instr {
                Instruction::Update(u) if &u.module == module_atom => {
                    return Some(u.pre_purge);
                }
                Instruction::LoadModule(l) if &l.module == module_atom => {
                    return Some(l.pre_purge);
                }
                Instruction::Load(l) if &l.module == module_atom => {
                    return Some(l.pre_purge);
                }
                Instruction::Remove(r) if &r.module == module_atom => {
                    return Some(r.pre_purge);
                }
                _ => {}
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use rizer_appup::{
        Appup, Change, Instruction, LoadLowInstruction, LoadModuleInstruction, ModType, PurgeKind,
        RemoveLowInstruction, SuspendTimeout, UpdateInstruction, Version, VersionMatch,
        VersionedInstructions,
    };
    use rizer_symbols::Atom;

    use super::pre_purge_for_module;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn make_load_module_instr(module: &str, pre_purge: PurgeKind) -> Instruction {
        Instruction::LoadModule(LoadModuleInstruction {
            module: atom(module),
            pre_purge,
            post_purge: PurgeKind::BrutalPurge,
            dep_modules: vec![],
        })
    }

    fn make_update_instr(module: &str, pre_purge: PurgeKind) -> Instruction {
        Instruction::Update(UpdateInstruction {
            module: atom(module),
            mod_type: ModType::Dynamic,
            timeout: SuspendTimeout::Default,
            change: Change::Soft,
            pre_purge,
            post_purge: PurgeKind::BrutalPurge,
            dep_modules: vec![],
            supervisor: false,
        })
    }

    fn make_vi(instrs: Vec<Instruction>) -> VersionedInstructions {
        VersionedInstructions {
            from_or_to: VersionMatch::Exact(Version("1.0.0".to_string())),
            instructions: instrs,
        }
    }

    #[test]
    fn pre_purge_found_in_upgrades() {
        let appup = Appup {
            current_vsn: Version("2.0.0".to_string()),
            upgrades: vec![make_vi(vec![make_load_module_instr(
                "my_mod",
                PurgeKind::SoftPurge,
            )])],
            downgrades: vec![],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod")),
            Some(PurgeKind::SoftPurge)
        );
    }

    #[test]
    fn pre_purge_found_in_downgrades() {
        let appup = Appup {
            current_vsn: Version("2.0.0".to_string()),
            upgrades: vec![],
            downgrades: vec![make_vi(vec![make_update_instr(
                "my_mod",
                PurgeKind::SoftPurge,
            )])],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod")),
            Some(PurgeKind::SoftPurge),
            "downgrade sequences must be searched"
        );
    }

    #[test]
    fn pre_purge_found_in_load_low_level_instruction() {
        // OTP's release_handler_1.erl:164-173 check_old_processes/2 matches
        // both {load, {Mod, PPM, _}} and {update, ...} for the pre-purge
        // check, so the low-level Load instruction must be searched too.
        let appup = Appup {
            current_vsn: Version("2.0.0".to_string()),
            upgrades: vec![make_vi(vec![Instruction::Load(LoadLowInstruction {
                module: atom("my_mod"),
                pre_purge: PurgeKind::SoftPurge,
                post_purge: PurgeKind::BrutalPurge,
            })])],
            downgrades: vec![],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod")),
            Some(PurgeKind::SoftPurge),
            "low-level Load instructions carry pre_purge and must be matched"
        );
    }

    #[test]
    fn pre_purge_found_in_remove_low_level_instruction() {
        // OTP's release_handler_1.erl:164-173 also matches
        // {remove, {Mod, PPM, _}}; rizer's Instruction::Remove carries
        // pre_purge and must be searched.
        let appup = Appup {
            current_vsn: Version("2.0.0".to_string()),
            upgrades: vec![make_vi(vec![Instruction::Remove(RemoveLowInstruction {
                module: atom("my_mod"),
                pre_purge: PurgeKind::SoftPurge,
                post_purge: PurgeKind::BrutalPurge,
            })])],
            downgrades: vec![],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod")),
            Some(PurgeKind::SoftPurge),
            "low-level Remove instructions carry pre_purge and must be matched"
        );
    }

    #[test]
    fn pre_purge_returns_none_when_module_absent() {
        let appup = Appup {
            current_vsn: Version("2.0.0".to_string()),
            upgrades: vec![make_vi(vec![make_load_module_instr(
                "other_mod",
                PurgeKind::BrutalPurge,
            )])],
            downgrades: vec![],
        };
        assert_eq!(pre_purge_for_module(&appup, &atom("my_mod")), None);
    }
}
