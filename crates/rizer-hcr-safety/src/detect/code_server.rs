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

use rizer_appup::{Appup, Instruction, PurgeKind, Version, VersionMatch};
use rizer_code_server_model::{LoadOutcome, ModuleVersion, Snapshot, would_load, would_soft_purge};
use rizer_symbols::Atom;

use crate::input::UpgradeDirection;
use crate::report::{Finding, FindingKind, Severity};

/// Simulate loading the new module into the code-server snapshot and emit
/// a finding if processes would be killed.
pub(crate) fn check_load_would_kill(
    snap: &Snapshot,
    module_atom: &Atom,
    appup: Option<&Appup>,
    upgrade: Option<&UpgradeDirection>,
) -> Option<Finding> {
    // Use a synthetic new version label. The exact label is opaque to the
    // model; "new" differs from any realistic existing label.
    let new_ver = ModuleVersion("new".to_string());

    let (_new_snap, outcome) = would_load(snap, module_atom, new_ver);

    if let LoadOutcome::LoadedWithAutoPurge { killed } = outcome {
        if killed.is_empty() {
            return None;
        }

        let appup_pre_purge = appup.and_then(|a| pre_purge_for_module(a, module_atom, upgrade));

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
    upgrade: Option<&UpgradeDirection>,
) -> Option<Finding> {
    // Only check when the appup specifies soft_purge.
    let pre_purge = appup.and_then(|a| pre_purge_for_module(a, module_atom, upgrade))?;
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
/// sequences.
///
/// **Direction-known path** (`upgrade` is `Some`): mirrors OTP's
/// `systools_relup:get_script_from_appup` at `lib/sasl/src/systools_relup.erl:475-503`,
/// which selects `UpVsnRUs` for upgrades and `DnVsnRUs` for downgrades, then
/// matches the base version against the appup's `from_or_to` field via
/// `appup_search_for_version/2` at `:505-517`. Only the matching direction's
/// sequences are searched; the first matching version entry wins (first-match
/// semantics per OTP). `VersionMatch::Regex` entries are not evaluated (rizer
/// does not execute the PCRE pattern); they are skipped silently.
///
/// **Direction-unknown path** (`upgrade` is `None`): conservative aggregate.
/// Both upgrade and downgrade sequences are searched and the most pessimistic
/// `PurgeKind` is returned (`BrutalPurge` > `SoftPurge`). This ensures that
/// callers without direction information receive a maximally-cautious result
/// rather than `None`, preventing misclassification of downgrade severity.
fn pre_purge_for_module(
    appup: &Appup,
    module_atom: &Atom,
    upgrade: Option<&UpgradeDirection>,
) -> Option<PurgeKind> {
    match upgrade {
        Some(dir) => {
            // OTP-faithful: pick the sequences for the given direction and
            // match only entries whose from_or_to is an exact match for
            // base_vsn. Regex entries are skipped (not evaluated here).
            // TODO(scope-doc): Regex VersionMatch entries are not evaluated;
            // version-regex matching is deferred -- see rizer-hcr-safety.md
            // Open Questions.
            let (sequences, base_vsn) = match dir {
                UpgradeDirection::Up { base_vsn } => (appup.upgrades.as_slice(), base_vsn),
                UpgradeDirection::Down { base_vsn } => (appup.downgrades.as_slice(), base_vsn),
            };
            for vi in sequences {
                if !version_match_exact(&vi.from_or_to, base_vsn) {
                    continue;
                }
                if let Some(kind) = first_pre_purge_in_instructions(&vi.instructions, module_atom) {
                    return Some(kind);
                }
            }
            None
        }
        None => {
            // Conservative aggregate: walk all sequences in both directions.
            // Return the most pessimistic PurgeKind found.
            // Pessimism order: BrutalPurge > SoftPurge.
            // Rationale: callers without direction info must not under-report
            // severity; BrutalPurge can kill processes, SoftPurge may block --
            // the more aggressive classification is the safe default when the
            // direction is unknown.
            let mut worst: Option<PurgeKind> = None;
            let all = appup.upgrades.iter().chain(appup.downgrades.iter());
            for vi in all {
                for instr in &vi.instructions {
                    let kind = match instr {
                        Instruction::Update(u) if &u.module == module_atom => u.pre_purge,
                        Instruction::LoadModule(l) if &l.module == module_atom => l.pre_purge,
                        Instruction::Load(l) if &l.module == module_atom => l.pre_purge,
                        Instruction::Remove(r) if &r.module == module_atom => r.pre_purge,
                        _ => continue,
                    };
                    worst = Some(most_pessimistic(worst, kind));
                }
            }
            worst
        }
    }
}

/// Return the more aggressive of two `PurgeKind` values.
/// `BrutalPurge` > `SoftPurge`: brutal kills processes; soft may block.
fn most_pessimistic(current: Option<PurgeKind>, candidate: PurgeKind) -> PurgeKind {
    match (current, candidate) {
        (Some(PurgeKind::BrutalPurge), _) | (_, PurgeKind::BrutalPurge) => PurgeKind::BrutalPurge,
        _ => PurgeKind::SoftPurge,
    }
}

/// Return true iff `vm` is an exact match for `vsn`.
fn version_match_exact(vm: &VersionMatch, vsn: &Version) -> bool {
    matches!(vm, VersionMatch::Exact(v) if v == vsn)
}

/// Return the pre-purge kind for the first instruction in `instrs` that
/// names `module_atom`, or `None` if no such instruction exists.
fn first_pre_purge_in_instructions(
    instrs: &[Instruction],
    module_atom: &Atom,
) -> Option<PurgeKind> {
    for instr in instrs {
        match instr {
            Instruction::Update(u) if &u.module == module_atom => return Some(u.pre_purge),
            Instruction::LoadModule(l) if &l.module == module_atom => return Some(l.pre_purge),
            Instruction::Load(l) if &l.module == module_atom => return Some(l.pre_purge),
            Instruction::Remove(r) if &r.module == module_atom => return Some(r.pre_purge),
            _ => {}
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

    use crate::input::UpgradeDirection;

    use super::pre_purge_for_module;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn vsn(s: &str) -> Version {
        Version(s.to_string())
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

    fn make_vi(from_or_to: VersionMatch, instrs: Vec<Instruction>) -> VersionedInstructions {
        VersionedInstructions {
            from_or_to,
            instructions: instrs,
        }
    }

    fn exact_vi(ver: &str, instrs: Vec<Instruction>) -> VersionedInstructions {
        make_vi(VersionMatch::Exact(vsn(ver)), instrs)
    }

    // -----------------------------------------------------------------------
    // Direction-aware tests (new)
    // -----------------------------------------------------------------------

    /// Upgrade direction returns the value from the upgrades sequence and
    /// ignores the downgrades sequence even when its value differs.
    #[test]
    fn pre_purge_returns_upgrade_value_when_direction_is_up() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::SoftPurge)],
            )],
            downgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::BrutalPurge)],
            )],
        };
        let dir = UpgradeDirection::Up {
            base_vsn: vsn("1.0.0"),
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), Some(&dir)),
            Some(PurgeKind::SoftPurge),
            "Up direction must use the upgrades sequence (SoftPurge), \
             not the downgrades sequence (BrutalPurge)"
        );
    }

    /// Downgrade direction returns the value from the downgrades sequence and
    /// ignores the upgrades sequence even when its value differs.
    #[test]
    fn pre_purge_returns_downgrade_value_when_direction_is_down() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::SoftPurge)],
            )],
            downgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::BrutalPurge)],
            )],
        };
        let dir = UpgradeDirection::Down {
            base_vsn: vsn("1.0.0"),
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), Some(&dir)),
            Some(PurgeKind::BrutalPurge),
            "Down direction must use the downgrades sequence (BrutalPurge), \
             not the upgrades sequence (SoftPurge)"
        );
    }

    /// Conservative aggregate (direction absent) returns the most pessimistic
    /// value from both sequences: BrutalPurge beats SoftPurge.
    #[test]
    fn pre_purge_returns_conservative_aggregate_when_direction_absent() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::SoftPurge)],
            )],
            downgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::BrutalPurge)],
            )],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), None),
            Some(PurgeKind::BrutalPurge),
            "direction=None must return the most pessimistic value \
             across all sequences (BrutalPurge > SoftPurge)"
        );
    }

    /// Returns None when no instruction in either sequence names the module.
    #[test]
    fn pre_purge_returns_none_when_no_matching_instruction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("other_mod", PurgeKind::BrutalPurge)],
            )],
            downgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("other_mod", PurgeKind::SoftPurge)],
            )],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), None),
            None,
            "module absent in all sequences must return None"
        );
    }

    /// Version mismatch: base_vsn does not match the from_or_to entry; no
    /// instruction should be found even though the module name matches.
    #[test]
    fn pre_purge_skips_non_matching_version() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::SoftPurge)],
            )],
            downgrades: vec![],
        };
        let dir = UpgradeDirection::Up {
            base_vsn: vsn("2.0.0"),
        }; // wrong base version
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), Some(&dir)),
            None,
            "base_vsn mismatch must skip the entry and return None"
        );
    }

    // -----------------------------------------------------------------------
    // Existing tests updated to pass the direction argument
    // (direction=None exercises the conservative aggregate path, which
    // still searches all sequences -- backward compatible behaviour)
    // -----------------------------------------------------------------------

    #[test]
    fn pre_purge_found_in_upgrades() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::SoftPurge)],
            )],
            downgrades: vec![],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), None),
            Some(PurgeKind::SoftPurge)
        );
    }

    #[test]
    fn pre_purge_found_in_downgrades() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![],
            downgrades: vec![exact_vi(
                "1.0.0",
                vec![make_update_instr("my_mod", PurgeKind::SoftPurge)],
            )],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), None),
            Some(PurgeKind::SoftPurge),
            "downgrade sequences must be searched in conservative aggregate"
        );
    }

    #[test]
    fn pre_purge_found_in_load_low_level_instruction() {
        // OTP's release_handler_1.erl:164-173 check_old_processes/2 matches
        // both {load, {Mod, PPM, _}} and {update, ...} for the pre-purge
        // check, so the low-level Load instruction must be searched too.
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![Instruction::Load(LoadLowInstruction {
                    module: atom("my_mod"),
                    pre_purge: PurgeKind::SoftPurge,
                    post_purge: PurgeKind::BrutalPurge,
                })],
            )],
            downgrades: vec![],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), None),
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
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![Instruction::Remove(RemoveLowInstruction {
                    module: atom("my_mod"),
                    pre_purge: PurgeKind::SoftPurge,
                    post_purge: PurgeKind::BrutalPurge,
                })],
            )],
            downgrades: vec![],
        };
        assert_eq!(
            pre_purge_for_module(&appup, &atom("my_mod"), None),
            Some(PurgeKind::SoftPurge),
            "low-level Remove instructions carry pre_purge and must be matched"
        );
    }

    #[test]
    fn pre_purge_returns_none_when_module_absent() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("other_mod", PurgeKind::BrutalPurge)],
            )],
            downgrades: vec![],
        };
        assert_eq!(pre_purge_for_module(&appup, &atom("my_mod"), None), None);
    }
}
