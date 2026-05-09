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

use crate::report::{Finding, FindingKind, Severity};

/// Check appup-vs-diff alignment for the given module.
///
/// `module_atom` is the canonical BEAM atom for the module under analysis.
pub(crate) fn check(
    appup: &Appup,
    module_diff: &ModuleDiff,
    module_atom: &Atom,
    gen_server_state_changed: bool,
) -> Vec<Finding> {
    let mut findings = Vec::new();

    // Find the first matching upgrade instruction sequence for this module.
    let has_appup_action = has_instruction_for_module(appup, module_atom);

    let diff_is_empty = module_diff.is_empty();

    if has_appup_action && diff_is_empty {
        // Appup declares an action but nothing meaningful changed.
        findings.push(Finding {
            severity: Severity::Info,
            kind: FindingKind::AppupActionWithoutDiff {
                instruction_tag: instruction_tag_for_module(appup, module_atom).unwrap_or("update"),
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
    if gen_server_state_changed && has_soft_update(appup, module_atom) {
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

/// Returns `true` if the appup's upgrade sequences contain at least one
/// instruction that references the given module.
fn has_instruction_for_module(appup: &Appup, module_atom: &Atom) -> bool {
    instruction_tag_for_module(appup, module_atom).is_some()
}

/// Returns the instruction tag string for the first matching instruction,
/// or `None` if no instruction references this module.
fn instruction_tag_for_module(appup: &Appup, module_atom: &Atom) -> Option<&'static str> {
    for vi in &appup.upgrades {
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

/// Returns `true` if any upgrade instruction for the module is a soft
/// update (i.e., `Change::Soft`).
fn has_soft_update(appup: &Appup, module_atom: &Atom) -> bool {
    for vi in &appup.upgrades {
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
