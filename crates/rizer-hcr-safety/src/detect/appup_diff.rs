//! Appup vs diff alignment detectors.
//!
//! Three checks:
//! - `AppupActionWithoutDiff`: appup declares an action but the diff shows
//!   no meaningful change.
//! - `DiffWithoutAppupAction`: the diff shows changes but the appup has no
//!   instruction for this module.
//! - `SoftUpdateWithStateChange`: the appup specifies a soft update
//!   (`Change::Soft`) but the diff indicates a state-shape change that
//!   would require `code_change/3`.

use rizer_appup::{Appup, Change, Instruction};
use rizer_beam_diff::ModuleDiff;
use rizer_symbols::Atom;

use crate::input::UpgradeDirection;
use crate::report::{Finding, FindingKind, Severity};

/// Check appup-vs-diff alignment for the given module.
///
/// `module_atom` is the canonical BEAM atom for the module under analysis.
///
/// `direction` selects which appup sequence to search, mirroring OTP's
/// `systools_relup:get_script_from_appup` at `lib/sasl/src/systools_relup.erl:475-503`:
/// Up searches `upgrades`, Down searches `downgrades`. When `None` the check
/// searches both sequences (conservative aggregate: any match in either
/// direction counts as an action present / soft-update present).
pub(crate) fn check(
    appup: &Appup,
    module_diff: &ModuleDiff,
    module_atom: &Atom,
    gen_server_state_changed: bool,
    direction: Option<&UpgradeDirection>,
) -> Vec<Finding> {
    let mut findings = Vec::new();

    // Find the first matching instruction sequence for this module in the
    // direction-selected sequences (or both when direction is unknown).
    let has_appup_action = has_instruction_for_module(appup, module_atom, direction);

    let diff_is_empty = module_diff.is_empty();

    if has_appup_action && diff_is_empty {
        // Appup declares an action but nothing meaningful changed.
        findings.push(Finding {
            severity: Severity::Info,
            kind: FindingKind::AppupActionWithoutDiff {
                instruction_tag: instruction_tag_for_module(appup, module_atom, direction)
                    .unwrap_or("update"),
            },
            message: format!(
                "appup declares an action for module `{module_atom}` but the \
                 structural diff shows no meaningful change; the upgrade will \
                 perform unnecessary work"
            ),
        });
    }

    if !has_appup_action && !diff_is_empty {
        // Diff shows changes but no appup instruction: the upgrade will
        // silently skip this module.
        findings.push(Finding {
            severity: Severity::Risky,
            kind: FindingKind::DiffWithoutAppupAction,
            message: format!(
                "the diff shows changes in module `{module_atom}` but the \
                 appup has no instruction for it; the release upgrade will \
                 skip this module and the changes will not take effect"
            ),
        });
    }

    // SoftUpdateWithStateChange: soft update + state-shape change.
    if gen_server_state_changed && has_soft_update(appup, module_atom, direction) {
        findings.push(Finding {
            severity: Severity::Unsafe,
            kind: FindingKind::SoftUpdateWithStateChange,
            message: format!(
                "appup specifies a soft update for `{module_atom}` but the \
                 diff indicates a gen_server state-shape change; soft updates \
                 do not invoke `code_change/3` and will leave processes in \
                 an inconsistent state"
            ),
        });
    }

    findings
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Select the instruction sequences to search based on direction.
///
/// Up -> `upgrades`; Down -> `downgrades`; unknown (`None`) -> both.
/// This mirrors OTP's `systools_relup:get_script_from_appup` at
/// `lib/sasl/src/systools_relup.erl:475-503`.
fn sequences_for_direction<'a>(
    appup: &'a Appup,
    direction: Option<&UpgradeDirection>,
) -> Vec<&'a rizer_appup::VersionedInstructions> {
    match direction {
        Some(UpgradeDirection::Up { .. }) => appup.upgrades.iter().collect(),
        Some(UpgradeDirection::Down { .. }) => appup.downgrades.iter().collect(),
        None => appup
            .upgrades
            .iter()
            .chain(appup.downgrades.iter())
            .collect(),
    }
}

/// Returns `true` if the direction-selected sequences contain at least one
/// instruction that references the given module.
fn has_instruction_for_module(
    appup: &Appup,
    module_atom: &Atom,
    direction: Option<&UpgradeDirection>,
) -> bool {
    instruction_tag_for_module(appup, module_atom, direction).is_some()
}

/// Returns the instruction tag string for the first matching instruction in
/// the direction-selected sequences, or `None` if no instruction references
/// this module.
fn instruction_tag_for_module(
    appup: &Appup,
    module_atom: &Atom,
    direction: Option<&UpgradeDirection>,
) -> Option<&'static str> {
    for vi in sequences_for_direction(appup, direction) {
        for instr in &vi.instructions {
            if instruction_module(instr) == Some(module_atom) {
                return Some(instruction_tag(instr));
            }
        }
    }
    None
}

/// Returns the module atom referenced by an instruction, if any.
fn instruction_module(instr: &Instruction) -> Option<&Atom> {
    match instr {
        Instruction::Update(u) => Some(&u.module),
        Instruction::LoadModule(l) => Some(&l.module),
        Instruction::AddModule(a) => Some(&a.module),
        Instruction::DeleteModule(d) => Some(&d.module),
        _ => None,
    }
}

/// Returns a stable string tag for the instruction type.
fn instruction_tag(instr: &Instruction) -> &'static str {
    match instr {
        Instruction::Update(_) => "update",
        Instruction::LoadModule(_) => "load_module",
        Instruction::AddModule(_) => "add_module",
        Instruction::DeleteModule(_) => "delete_module",
        Instruction::AddApplication(_) => "add_application",
        Instruction::RemoveApplication { .. } => "remove_application",
        Instruction::RestartApplication { .. } => "restart_application",
        Instruction::LoadObjectCode { .. } => "load_object_code",
        Instruction::PointOfNoReturn => "point_of_no_return",
        Instruction::Load(_) => "load",
        Instruction::Remove(_) => "remove",
        Instruction::Purge(_) => "purge",
        Instruction::Suspend(_) => "suspend",
        Instruction::Resume(_) => "resume",
        Instruction::CodeChange { .. } => "code_change",
        Instruction::Stop(_) => "stop",
        Instruction::Start(_) => "start",
        Instruction::SyncNodes { .. } => "sync_nodes",
        Instruction::Apply { .. } => "apply",
        Instruction::RestartNewEmulator => "restart_new_emulator",
        Instruction::RestartEmulator => "restart_emulator",
    }
}

/// Returns `true` if any instruction for the module in the direction-selected
/// sequences is a soft update (i.e., `Change::Soft`).
///
/// For Up: searches `upgrades`; for Down: searches `downgrades`; for unknown:
/// searches both (conservative aggregate).
fn has_soft_update(
    appup: &Appup,
    module_atom: &Atom,
    direction: Option<&UpgradeDirection>,
) -> bool {
    for vi in sequences_for_direction(appup, direction) {
        for instr in &vi.instructions {
            if let Instruction::Update(u) = instr
                && &u.module == module_atom
                && u.change == Change::Soft
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use rizer_appup::{
        Appup, Change, Instruction, LoadModuleInstruction, ModType, PurgeKind, SuspendTimeout,
        UpdateInstruction, Version, VersionMatch, VersionedInstructions,
    };
    use rizer_symbols::Atom;

    use crate::input::UpgradeDirection;

    use super::{has_instruction_for_module, has_soft_update};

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

    fn make_update_soft_instr(module: &str) -> Instruction {
        Instruction::Update(UpdateInstruction {
            module: atom(module),
            mod_type: ModType::Dynamic,
            timeout: SuspendTimeout::Default,
            change: Change::Soft,
            pre_purge: PurgeKind::SoftPurge,
            post_purge: PurgeKind::BrutalPurge,
            dep_modules: vec![],
            supervisor: false,
        })
    }

    fn exact_vi(ver: &str, instrs: Vec<Instruction>) -> VersionedInstructions {
        VersionedInstructions {
            from_or_to: VersionMatch::Exact(vsn(ver)),
            instructions: instrs,
        }
    }

    // -----------------------------------------------------------------------
    // has_instruction_for_module: direction-aware tests
    // -----------------------------------------------------------------------

    /// Instruction in upgrades is found when direction is Up.
    #[test]
    fn has_instruction_found_in_upgrades_with_up_direction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::SoftPurge)],
            )],
            downgrades: vec![],
        };
        let dir = UpgradeDirection::Up {
            base_vsn: vsn("1.0.0"),
        };
        assert!(
            has_instruction_for_module(&appup, &atom("my_mod"), Some(&dir)),
            "Up direction must find the upgrade-sequence instruction"
        );
    }

    /// Instruction in upgrades is NOT found when direction is Down.
    #[test]
    fn has_instruction_not_found_in_upgrades_with_down_direction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::SoftPurge)],
            )],
            downgrades: vec![],
        };
        let dir = UpgradeDirection::Down {
            base_vsn: vsn("1.0.0"),
        };
        assert!(
            !has_instruction_for_module(&appup, &atom("my_mod"), Some(&dir)),
            "Down direction must not find an instruction that lives only in upgrades"
        );
    }

    /// Instruction in downgrades is found when direction is Down.
    #[test]
    fn has_instruction_found_in_downgrades_with_down_direction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![],
            downgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::BrutalPurge)],
            )],
        };
        let dir = UpgradeDirection::Down {
            base_vsn: vsn("1.0.0"),
        };
        assert!(
            has_instruction_for_module(&appup, &atom("my_mod"), Some(&dir)),
            "Down direction must find the downgrade-sequence instruction"
        );
    }

    /// Instruction in downgrades is NOT found when direction is Up.
    #[test]
    fn has_instruction_not_found_in_downgrades_with_up_direction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![],
            downgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::BrutalPurge)],
            )],
        };
        let dir = UpgradeDirection::Up {
            base_vsn: vsn("1.0.0"),
        };
        assert!(
            !has_instruction_for_module(&appup, &atom("my_mod"), Some(&dir)),
            "Up direction must not find an instruction that lives only in downgrades"
        );
    }

    /// Direction unknown: instruction found in either sequence is a match.
    #[test]
    fn has_instruction_found_when_direction_unknown_and_instruction_in_downgrades() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![],
            downgrades: vec![exact_vi(
                "1.0.0",
                vec![make_load_module_instr("my_mod", PurgeKind::BrutalPurge)],
            )],
        };
        assert!(
            has_instruction_for_module(&appup, &atom("my_mod"), None),
            "direction=None must search both sequences (found in downgrades)"
        );
    }

    // -----------------------------------------------------------------------
    // has_soft_update: direction-aware tests
    // -----------------------------------------------------------------------

    /// Soft update in upgrades is found when direction is Up.
    #[test]
    fn has_soft_update_found_in_upgrades_with_up_direction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi("1.0.0", vec![make_update_soft_instr("my_mod")])],
            downgrades: vec![],
        };
        let dir = UpgradeDirection::Up {
            base_vsn: vsn("1.0.0"),
        };
        assert!(
            has_soft_update(&appup, &atom("my_mod"), Some(&dir)),
            "Up direction must find the soft update in upgrades"
        );
    }

    /// Soft update in upgrades is NOT found when direction is Down.
    #[test]
    fn has_soft_update_not_found_in_upgrades_with_down_direction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![exact_vi("1.0.0", vec![make_update_soft_instr("my_mod")])],
            downgrades: vec![],
        };
        let dir = UpgradeDirection::Down {
            base_vsn: vsn("1.0.0"),
        };
        assert!(
            !has_soft_update(&appup, &atom("my_mod"), Some(&dir)),
            "Down direction must not find a soft update that lives only in upgrades"
        );
    }

    /// Soft update in downgrades is found when direction is Down.
    #[test]
    fn has_soft_update_found_in_downgrades_with_down_direction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![],
            downgrades: vec![exact_vi("1.0.0", vec![make_update_soft_instr("my_mod")])],
        };
        let dir = UpgradeDirection::Down {
            base_vsn: vsn("1.0.0"),
        };
        assert!(
            has_soft_update(&appup, &atom("my_mod"), Some(&dir)),
            "Down direction must find the soft update in downgrades"
        );
    }

    /// Soft update in downgrades is NOT found when direction is Up.
    #[test]
    fn has_soft_update_not_found_in_downgrades_with_up_direction() {
        let appup = Appup {
            current_vsn: vsn("2.0.0"),
            upgrades: vec![],
            downgrades: vec![exact_vi("1.0.0", vec![make_update_soft_instr("my_mod")])],
        };
        let dir = UpgradeDirection::Up {
            base_vsn: vsn("1.0.0"),
        };
        assert!(
            !has_soft_update(&appup, &atom("my_mod"), Some(&dir)),
            "Up direction must not find a soft update that lives only in downgrades"
        );
    }
}
