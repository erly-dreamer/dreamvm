//! `from_term` entry point and per-instruction parsers.
//!
//! Converts a `erly_etf::Term` (the result of OTP's `file:consult/1`
//! re-encoded as ETF) into a typed [`Appup`]. Defaults are materialised
//! on parse; callers always see a fully-populated value.

use erly_etf::{Sign, Term};
use erly_symbols::Atom;

use super::Appup;
use super::error::{AppupError, ToplevelDetail, VersionSide};
use super::types::{
    AddApplicationInstruction, AddModuleInstruction, ApplicationStartType, Change, CodeChangeMode,
    DeleteModuleInstruction, Instruction, LoadLowInstruction, LoadModuleInstruction, ModType,
    PurgeKind, RemoveLowInstruction, SuspendTarget, SuspendTimeout, SyncNodesSource,
    UpdateInstruction, Version, VersionMatch, VersionRegex, VersionedInstructions,
};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Parse a `erly_etf::Term` into a typed [`Appup`].
///
/// The input must be a 3-tuple `{Vsn, [{UpFromVsn, Instructions}],
/// [{DownToVsn, Instructions}]}` as produced by OTP's `file:consult/1`
/// on a `.appup` source file (typically re-encoded as ETF for offline
/// consumption).
///
/// Takes ownership so the parser can move the subterms it keeps rather
/// than deep-copying them: `{advanced, Extra}` change payloads,
/// `code_change` extras, `sync_nodes` ids, and `sync_nodes` / `apply`
/// argument lists are all arbitrary user terms. Callers who need the
/// input term afterwards clone before calling.
///
/// All instruction defaults are materialised on parse. Errors do not
/// carry source positions; `.appup` terms have none.
pub fn from_term(term: Term) -> Result<Appup, AppupError> {
    let mut tuple = erly_etf::into_tuple(term, 3)
        .map_err(|got| AppupError::MalformedToplevel {
            detail: match got {
                erly_etf::TermDescription::Tuple(actual_arity) => {
                    ToplevelDetail::BadArity { actual_arity }
                }
                _ => ToplevelDetail::NotATuple,
            },
        })?
        .into_iter();
    let vsn_term = take_next(&mut tuple);
    let upgrades_term = take_next(&mut tuple);
    let downgrades_term = take_next(&mut tuple);

    let current_vsn = parse_version_string(&vsn_term).ok_or(AppupError::MalformedToplevel {
        detail: ToplevelDetail::CurrentVsnNotString,
    })?;

    let upgrades = parse_versioned_list(upgrades_term, VersionSide::Up)?;
    let downgrades = parse_versioned_list(downgrades_term, VersionSide::Down)?;

    Ok(Appup {
        current_vsn,
        upgrades,
        downgrades,
    })
}

// ---------------------------------------------------------------------------
// Version and VersionMatch
// ---------------------------------------------------------------------------

/// Parse a term as an Erlang `string()` (charlist).
///
/// Shared decoder for every version slot in an appup file. OTP's appup
/// documentation types each call site's slot as `string()`: the top-level
/// current version (`Vsn`), the exact-string arm of an `UpFromVsn` /
/// `DownToVsn` selector, and the library version of `load_object_code`.
/// The selector slots additionally allow a `binary()` -- that arm is the
/// regex form handled by [`parse_version_match`] and never reaches this
/// decoder.
///
/// Version strings are treated as UTF-8 (semver-style version strings
/// are ASCII). Returns `None` if the term cannot be decoded as a string.
fn parse_version_string(term: &Term) -> Option<Version> {
    // `erly_etf::decode_string` is the workspace's charlist decoder. It also
    // accepts `Term::Binary`, which no version slot may take: a binary
    // selector is an appup regex (`VersionMatch::Regex`), handled by the
    // caller, and accepting it here would coerce one shape into another at
    // the format boundary. Reject it explicitly before delegating.
    if matches!(term, Term::Binary(_)) {
        return None;
    }
    erly_etf::decode_string(term).ok().map(Version)
}

/// Parse a term as a `VersionMatch`: either an exact string or a regex binary.
///
/// Consumes the term: the regex arm carries the binary's bytes through
/// into [`VersionRegex`].
fn parse_version_match(mut term: Term, side: VersionSide) -> Result<VersionMatch, AppupError> {
    match &mut term {
        Term::Binary(bytes) => return Ok(VersionMatch::Regex(VersionRegex(std::mem::take(bytes)))),
        Term::BitBinary(bits) if matches!(bits.bits_in_last_byte(), 0 | 8) => {
            return Ok(VersionMatch::Regex(VersionRegex(
                std::mem::take(bits).into_parts().0,
            )));
        }
        _ => {}
    }
    parse_version_string(&term)
        .map(VersionMatch::Exact)
        .ok_or_else(|| AppupError::MalformedVersionMatch {
            side,
            detail: format!(
                "expected a string() (charlist) or binary(), found {}",
                term_type_name(&term)
            ),
        })
}

// ---------------------------------------------------------------------------
// Versioned instruction list
// ---------------------------------------------------------------------------

fn parse_versioned_list(
    term: Term,
    side: VersionSide,
) -> Result<Vec<VersionedInstructions>, AppupError> {
    let entries = erly_etf::into_list(term).map_err(|_| {
        let detail = match side {
            VersionSide::Up => ToplevelDetail::UpgradesNotList,
            VersionSide::Down => ToplevelDetail::DowngradesNotList,
        };
        AppupError::MalformedToplevel { detail }
    })?;

    entries
        .into_iter()
        .enumerate()
        .map(|(entry_index, entry)| parse_versioned_entry(entry, side, entry_index))
        .collect()
}

fn parse_versioned_entry(
    term: Term,
    side: VersionSide,
    entry_index: usize,
) -> Result<VersionedInstructions, AppupError> {
    let mut tuple = erly_etf::into_tuple(term, 2)
        .map_err(|got| AppupError::MalformedVersionMatch {
            side,
            detail: match got {
                erly_etf::TermDescription::Tuple(arity) => {
                    format!("entry must be a 2-tuple, got {arity}-tuple")
                }
                _ => "each entry must be a 2-tuple {Vsn, Instructions}".to_string(),
            },
        })?
        .into_iter();
    let vsn_term = take_next(&mut tuple);
    let instructions_term = take_next(&mut tuple);

    let from_or_to = parse_version_match(vsn_term, side)?;

    let instructions = erly_etf::into_list(instructions_term).map_err(|_| {
        // Built only on the failure path, and named by one-based position
        // plus selector: a selector can repeat across entries, the position
        // cannot.
        let selector = match &from_or_to {
            VersionMatch::Exact(v) => v.0.clone(),
            VersionMatch::Regex(r) => String::from_utf8_lossy(&r.0).into_owned(),
        };
        AppupError::MalformedInstructionList {
            side,
            detail: format!(
                "entry {} ({}): instruction list must be a proper list",
                entry_index + 1,
                selector
            ),
        }
    })?;
    let instructions = instructions
        .into_iter()
        .map(parse_instruction)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(VersionedInstructions {
        from_or_to,
        instructions,
    })
}

// ---------------------------------------------------------------------------
// Instruction dispatch
// ---------------------------------------------------------------------------

pub(crate) fn parse_instruction(mut term: Term) -> Result<Instruction, AppupError> {
    // Multi-way dispatch where only the non-empty-tuple arm consumes, so
    // no single `erly_etf::into_*` helper covers it: take the tuple's
    // elements in place and leave the other arms their borrow.
    let elems = match &mut term {
        // Bare atoms
        Term::Atom(a) => return parse_bare_atom_instruction(a),
        // Tuples: dispatch on tag
        Term::Tuple(elems) if !elems.is_empty() => std::mem::take(elems),
        Term::Tuple(_) => {
            return Err(AppupError::EtfShapeMismatch {
                expected: "non-empty tuple instruction",
                found: "empty tuple",
            });
        }
        other => {
            return Err(AppupError::EtfShapeMismatch {
                expected: "instruction (atom or tuple)",
                found: term_type_name(other),
            });
        }
    };

    let tag = as_atom(&elems[0]).ok_or_else(|| AppupError::EtfShapeMismatch {
        expected: "atom tag at tuple position 0",
        found: term_type_name(&elems[0]),
    })?;
    dispatch_tuple_instruction(tag.as_str(), elems)
}

fn parse_bare_atom_instruction(atom: &Atom) -> Result<Instruction, AppupError> {
    match atom.as_str() {
        "restart" => Ok(Instruction::Restart),
        "reboot" => Ok(Instruction::Reboot),
        "point_of_no_return" => Ok(Instruction::PointOfNoReturn),
        "restart_new_emulator" => Ok(Instruction::RestartNewEmulator),
        "restart_emulator" => Ok(Instruction::RestartEmulator),
        other => Err(AppupError::UnknownInstructionTag {
            tag: other.to_string(),
        }),
    }
}

/// Dispatch on the instruction tag.
///
/// The per-instruction parsers take the element vector by value when the
/// instruction carries an arbitrary user term through into the typed value
/// (`update`'s `{advanced, Extra}`, `code_change` extras, `sync_nodes`,
/// `apply`) and by reference when everything it keeps is an `Atom` or an
/// enum. A function that only reads should not demand ownership.
fn dispatch_tuple_instruction(tag: &str, elems: Vec<Term>) -> Result<Instruction, AppupError> {
    match tag {
        "update" => parse_update(elems),
        "load_module" => parse_load_module(&elems),
        "add_module" => parse_add_module(&elems),
        "delete_module" => parse_delete_module(&elems),
        "add_application" => parse_add_application(&elems),
        "remove_application" => parse_remove_application(&elems),
        "restart_application" => parse_restart_application(&elems),
        "load_object_code" => parse_load_object_code(&elems),
        "load" => parse_load_low(&elems),
        "remove" => parse_remove_low(&elems),
        "purge" => parse_purge(&elems),
        "suspend" => parse_suspend(&elems),
        "resume" => parse_resume(&elems),
        "code_change" => parse_code_change(elems),
        "stop" => parse_stop(&elems),
        "start" => parse_start(&elems),
        "sync_nodes" => parse_sync_nodes(elems),
        "apply" => parse_apply(elems),
        other => Err(AppupError::UnknownInstructionTag {
            tag: other.to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// update -- eight wire forms, disambiguated by arity + third-element shape
// ---------------------------------------------------------------------------
//
// Forms per the OTP doc:
//   {update, Mod}                                             -- 2-tuple
//   {update, Mod, supervisor}                                 -- 3-tuple (supervisor)
//   {update, Mod, Change}    Change = soft | {advanced,Extra} -- 3-tuple (change)
//   {update, Mod, DepMods}   DepMods = [Mod]                  -- 3-tuple (dep list)
//   {update, Mod, Change, DepMods}                            -- 4-tuple
//   {update, Mod, Change, PrePurge, PostPurge, DepMods}       -- 6-tuple
//   {update, Mod, Timeout, Change, PrePurge, PostPurge, DepMods} -- 7-tuple
//   {update, Mod, ModType, Timeout, Change, PrePurge, PostPurge, DepMods} -- 8-tuple

fn parse_update(elems: Vec<Term>) -> Result<Instruction, AppupError> {
    // elems[0] is the tag "update"
    let arity = elems.len();
    if arity < 2 || arity == 5 || arity > 8 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "update".to_string(),
            expected_arities: &[2, 3, 4, 6, 7, 8],
            actual_arity: arity,
        });
    }

    let module = require_atom(&elems, 1, "update", "module")?;

    let defaults = UpdateDefaults::default();

    // Every form reads its remaining slots left to right from position 2,
    // so a draining iterator hands each one over by value in wire order.
    // `Change::Advanced` keeps its `Extra` payload, which is why this
    // instruction consumes the vector.
    let mut rest = elems.into_iter().skip(2);

    match arity {
        2 => {
            // {update, Mod}
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type: defaults.mod_type,
                timeout: defaults.timeout,
                change: defaults.change,
                pre_purge: defaults.pre_purge,
                post_purge: defaults.post_purge,
                dep_modules: defaults.dep_modules,
            }))
        }
        3 => {
            // Three-way disambiguation on the third element:
            // - atom `supervisor`  -> supervisor flag form
            // - atom `soft` or 2-tuple `{advanced, _}` -> Change form
            // - list -> DepMods form
            let third = take_next(&mut rest);
            if is_atom_str(&third, "supervisor") {
                Ok(Instruction::Update(UpdateInstruction {
                    module,
                    mod_type: ModType::Static,
                    timeout: defaults.timeout,
                    change: Change::Advanced(Term::Nil),
                    pre_purge: defaults.pre_purge,
                    post_purge: defaults.post_purge,
                    dep_modules: defaults.dep_modules,
                }))
            } else if is_change_term(&third) {
                let change = parse_change(third, "update")?;
                Ok(Instruction::Update(UpdateInstruction {
                    module,
                    mod_type: defaults.mod_type,
                    timeout: defaults.timeout,
                    change,
                    pre_purge: defaults.pre_purge,
                    post_purge: defaults.post_purge,
                    dep_modules: defaults.dep_modules,
                }))
            } else if is_proper_list(&third) {
                let dep_modules = parse_atom_list(&third, "update", "dep_modules")?;
                Ok(Instruction::Update(UpdateInstruction {
                    module,
                    mod_type: defaults.mod_type,
                    timeout: defaults.timeout,
                    change: defaults.change,
                    pre_purge: defaults.pre_purge,
                    post_purge: defaults.post_purge,
                    dep_modules,
                }))
            } else {
                Err(AppupError::BadInstructionField {
                    tag: "update",
                    field: "arg3",
                    detail: format!(
                        "3-tuple third element must be `supervisor`, a Change term, or a list; \
                         found {}",
                        term_type_name(&third)
                    ),
                })
            }
        }
        4 => {
            // {update, Mod, Change, DepMods}
            let change = parse_change(take_next(&mut rest), "update")?;
            let dep_modules = parse_atom_list(&take_next(&mut rest), "update", "dep_modules")?;
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type: defaults.mod_type,
                timeout: defaults.timeout,
                change,
                pre_purge: defaults.pre_purge,
                post_purge: defaults.post_purge,
                dep_modules,
            }))
        }
        6 => {
            // {update, Mod, Change, PrePurge, PostPurge, DepMods}
            let change = parse_change(take_next(&mut rest), "update")?;
            let pre_purge = parse_purge_kind(&take_next(&mut rest), "update", "pre_purge")?;
            let post_purge = parse_purge_kind(&take_next(&mut rest), "update", "post_purge")?;
            let dep_modules = parse_atom_list(&take_next(&mut rest), "update", "dep_modules")?;
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type: defaults.mod_type,
                timeout: defaults.timeout,
                change,
                pre_purge,
                post_purge,
                dep_modules,
            }))
        }
        7 => {
            // {update, Mod, Timeout, Change, PrePurge, PostPurge, DepMods}
            let timeout = parse_suspend_timeout(&take_next(&mut rest), "update", "timeout")?;
            let change = parse_change(take_next(&mut rest), "update")?;
            let pre_purge = parse_purge_kind(&take_next(&mut rest), "update", "pre_purge")?;
            let post_purge = parse_purge_kind(&take_next(&mut rest), "update", "post_purge")?;
            let dep_modules = parse_atom_list(&take_next(&mut rest), "update", "dep_modules")?;
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type: defaults.mod_type,
                timeout,
                change,
                pre_purge,
                post_purge,
                dep_modules,
            }))
        }
        8 => {
            // {update, Mod, ModType, Timeout, Change, PrePurge, PostPurge, DepMods}
            let mod_type = parse_mod_type(&take_next(&mut rest), "update")?;
            let timeout = parse_suspend_timeout(&take_next(&mut rest), "update", "timeout")?;
            let change = parse_change(take_next(&mut rest), "update")?;
            let pre_purge = parse_purge_kind(&take_next(&mut rest), "update", "pre_purge")?;
            let post_purge = parse_purge_kind(&take_next(&mut rest), "update", "post_purge")?;
            let dep_modules = parse_atom_list(&take_next(&mut rest), "update", "dep_modules")?;
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type,
                timeout,
                change,
                pre_purge,
                post_purge,
                dep_modules,
            }))
        }
        _ => unreachable!("arity already checked above"),
    }
}

// Defaults per the OTP appup doc.
struct UpdateDefaults {
    mod_type: ModType,
    timeout: SuspendTimeout,
    change: Change,
    pre_purge: PurgeKind,
    post_purge: PurgeKind,
    dep_modules: Vec<Atom>,
}

impl Default for UpdateDefaults {
    fn default() -> Self {
        UpdateDefaults {
            mod_type: ModType::Dynamic,
            timeout: SuspendTimeout::Default,
            change: Change::Soft,
            pre_purge: PurgeKind::BrutalPurge,
            post_purge: PurgeKind::BrutalPurge,
            dep_modules: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// load_module
// ---------------------------------------------------------------------------

fn parse_load_module(elems: &[Term]) -> Result<Instruction, AppupError> {
    match elems.len() {
        2 => {
            // {load_module, Mod}
            let module = require_atom(elems, 1, "load_module", "module")?;
            Ok(Instruction::LoadModule(LoadModuleInstruction {
                module,
                pre_purge: PurgeKind::BrutalPurge,
                post_purge: PurgeKind::BrutalPurge,
                dep_modules: vec![],
            }))
        }
        3 => {
            // {load_module, Mod, DepMods}
            let module = require_atom(elems, 1, "load_module", "module")?;
            let dep_modules = parse_atom_list(&elems[2], "load_module", "dep_modules")?;
            Ok(Instruction::LoadModule(LoadModuleInstruction {
                module,
                pre_purge: PurgeKind::BrutalPurge,
                post_purge: PurgeKind::BrutalPurge,
                dep_modules,
            }))
        }
        5 => {
            // {load_module, Mod, PrePurge, PostPurge, DepMods}
            let module = require_atom(elems, 1, "load_module", "module")?;
            let pre_purge = parse_purge_kind(&elems[2], "load_module", "pre_purge")?;
            let post_purge = parse_purge_kind(&elems[3], "load_module", "post_purge")?;
            let dep_modules = parse_atom_list(&elems[4], "load_module", "dep_modules")?;
            Ok(Instruction::LoadModule(LoadModuleInstruction {
                module,
                pre_purge,
                post_purge,
                dep_modules,
            }))
        }
        n => Err(AppupError::UnsupportedInstructionShape {
            tag: "load_module".to_string(),
            expected_arities: &[2, 3, 5],
            actual_arity: n,
        }),
    }
}

// ---------------------------------------------------------------------------
// add_module
// ---------------------------------------------------------------------------

fn parse_add_module(elems: &[Term]) -> Result<Instruction, AppupError> {
    match elems.len() {
        2 => {
            let module = require_atom(elems, 1, "add_module", "module")?;
            Ok(Instruction::AddModule(AddModuleInstruction {
                module,
                dep_modules: vec![],
            }))
        }
        3 => {
            let module = require_atom(elems, 1, "add_module", "module")?;
            let dep_modules = parse_atom_list(&elems[2], "add_module", "dep_modules")?;
            Ok(Instruction::AddModule(AddModuleInstruction {
                module,
                dep_modules,
            }))
        }
        n => Err(AppupError::UnsupportedInstructionShape {
            tag: "add_module".to_string(),
            expected_arities: &[2, 3],
            actual_arity: n,
        }),
    }
}

// ---------------------------------------------------------------------------
// delete_module
// ---------------------------------------------------------------------------

fn parse_delete_module(elems: &[Term]) -> Result<Instruction, AppupError> {
    match elems.len() {
        2 => {
            let module = require_atom(elems, 1, "delete_module", "module")?;
            Ok(Instruction::DeleteModule(DeleteModuleInstruction {
                module,
                dep_modules: vec![],
            }))
        }
        3 => {
            let module = require_atom(elems, 1, "delete_module", "module")?;
            let dep_modules = parse_atom_list(&elems[2], "delete_module", "dep_modules")?;
            Ok(Instruction::DeleteModule(DeleteModuleInstruction {
                module,
                dep_modules,
            }))
        }
        n => Err(AppupError::UnsupportedInstructionShape {
            tag: "delete_module".to_string(),
            expected_arities: &[2, 3],
            actual_arity: n,
        }),
    }
}

// ---------------------------------------------------------------------------
// add_application
// ---------------------------------------------------------------------------

fn parse_add_application(elems: &[Term]) -> Result<Instruction, AppupError> {
    match elems.len() {
        2 => {
            let application = require_atom(elems, 1, "add_application", "application")?;
            Ok(Instruction::AddApplication(AddApplicationInstruction {
                application,
                start_type: ApplicationStartType::Permanent,
            }))
        }
        3 => {
            let application = require_atom(elems, 1, "add_application", "application")?;
            let start_type = parse_application_start_type(&elems[2])?;
            Ok(Instruction::AddApplication(AddApplicationInstruction {
                application,
                start_type,
            }))
        }
        n => Err(AppupError::UnsupportedInstructionShape {
            tag: "add_application".to_string(),
            expected_arities: &[2, 3],
            actual_arity: n,
        }),
    }
}

fn parse_application_start_type(term: &Term) -> Result<ApplicationStartType, AppupError> {
    let a = as_atom(term).ok_or_else(|| AppupError::BadInstructionField {
        tag: "add_application",
        field: "type",
        detail: format!("expected atom, found {}", term_type_name(term)),
    })?;
    match a.as_str() {
        "permanent" => Ok(ApplicationStartType::Permanent),
        "transient" => Ok(ApplicationStartType::Transient),
        "temporary" => Ok(ApplicationStartType::Temporary),
        "load" => Ok(ApplicationStartType::Load),
        "none" => Ok(ApplicationStartType::None),
        other => Err(AppupError::BadInstructionField {
            tag: "add_application",
            field: "type",
            detail: format!(
                "unknown start type {other:?}; expected permanent|transient|temporary|load|none"
            ),
        }),
    }
}

// ---------------------------------------------------------------------------
// remove_application / restart_application
// ---------------------------------------------------------------------------

fn parse_remove_application(elems: &[Term]) -> Result<Instruction, AppupError> {
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "remove_application".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let application = require_atom(elems, 1, "remove_application", "application")?;
    Ok(Instruction::RemoveApplication { application })
}

fn parse_restart_application(elems: &[Term]) -> Result<Instruction, AppupError> {
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "restart_application".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let application = require_atom(elems, 1, "restart_application", "application")?;
    Ok(Instruction::RestartApplication { application })
}

// ---------------------------------------------------------------------------
// load_object_code
// ---------------------------------------------------------------------------

fn parse_load_object_code(elems: &[Term]) -> Result<Instruction, AppupError> {
    // {load_object_code, {App, Vsn, [Mod]}}
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "load_object_code".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let inner = as_tuple(&elems[1]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "load_object_code",
        field: "arg",
        detail: "expected 3-tuple {App, Vsn, [Mod]}".to_string(),
    })?;
    if inner.len() != 3 {
        return Err(AppupError::BadInstructionField {
            tag: "load_object_code",
            field: "arg",
            detail: format!(
                "expected 3-tuple {{App, Vsn, [Mod]}}, got {}-tuple",
                inner.len()
            ),
        });
    }
    let application = as_atom(&inner[0]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "load_object_code",
        field: "application",
        detail: format!("expected atom, found {}", term_type_name(&inner[0])),
    })?;
    let vsn = parse_version_string(&inner[1]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "load_object_code",
        field: "vsn",
        detail: "expected string()".to_string(),
    })?;
    let modules = parse_atom_list(&inner[2], "load_object_code", "modules")?;
    Ok(Instruction::LoadObjectCode {
        application,
        vsn,
        modules,
    })
}

// ---------------------------------------------------------------------------
// load (low-level)
// ---------------------------------------------------------------------------

fn parse_load_low(elems: &[Term]) -> Result<Instruction, AppupError> {
    // {load, {Mod, PrePurge, PostPurge}}
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "load".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let inner = as_tuple(&elems[1]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "load",
        field: "arg",
        detail: "expected 3-tuple {Mod, PrePurge, PostPurge}".to_string(),
    })?;
    if inner.len() != 3 {
        return Err(AppupError::BadInstructionField {
            tag: "load",
            field: "arg",
            detail: format!("expected 3-tuple, got {}-tuple", inner.len()),
        });
    }
    let module = as_atom(&inner[0]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "load",
        field: "module",
        detail: format!("expected atom, found {}", term_type_name(&inner[0])),
    })?;
    let pre_purge = parse_purge_kind(&inner[1], "load", "pre_purge")?;
    let post_purge = parse_purge_kind(&inner[2], "load", "post_purge")?;
    Ok(Instruction::Load(LoadLowInstruction {
        module,
        pre_purge,
        post_purge,
    }))
}

// ---------------------------------------------------------------------------
// remove (low-level)
// ---------------------------------------------------------------------------

fn parse_remove_low(elems: &[Term]) -> Result<Instruction, AppupError> {
    // {remove, {Mod, PrePurge, PostPurge}}
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "remove".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let inner = as_tuple(&elems[1]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "remove",
        field: "arg",
        detail: "expected 3-tuple {Mod, PrePurge, PostPurge}".to_string(),
    })?;
    if inner.len() != 3 {
        return Err(AppupError::BadInstructionField {
            tag: "remove",
            field: "arg",
            detail: format!("expected 3-tuple, got {}-tuple", inner.len()),
        });
    }
    let module = as_atom(&inner[0]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "remove",
        field: "module",
        detail: format!("expected atom, found {}", term_type_name(&inner[0])),
    })?;
    let pre_purge = parse_purge_kind(&inner[1], "remove", "pre_purge")?;
    let post_purge = parse_purge_kind(&inner[2], "remove", "post_purge")?;
    Ok(Instruction::Remove(RemoveLowInstruction {
        module,
        pre_purge,
        post_purge,
    }))
}

// ---------------------------------------------------------------------------
// purge / resume / stop / start
// ---------------------------------------------------------------------------

fn parse_purge(elems: &[Term]) -> Result<Instruction, AppupError> {
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "purge".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let modules = parse_atom_list(&elems[1], "purge", "modules")?;
    Ok(Instruction::Purge(modules))
}

fn parse_resume(elems: &[Term]) -> Result<Instruction, AppupError> {
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "resume".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let modules = parse_atom_list(&elems[1], "resume", "modules")?;
    Ok(Instruction::Resume(modules))
}

fn parse_stop(elems: &[Term]) -> Result<Instruction, AppupError> {
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "stop".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let modules = parse_atom_list(&elems[1], "stop", "modules")?;
    Ok(Instruction::Stop(modules))
}

fn parse_start(elems: &[Term]) -> Result<Instruction, AppupError> {
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "start".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let modules = parse_atom_list(&elems[1], "start", "modules")?;
    Ok(Instruction::Start(modules))
}

// ---------------------------------------------------------------------------
// suspend
// ---------------------------------------------------------------------------

fn parse_suspend(elems: &[Term]) -> Result<Instruction, AppupError> {
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "suspend".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let targets = match &elems[1] {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements
            .iter()
            .map(parse_suspend_target)
            .collect::<Result<Vec<_>, _>>()?,
        _ => {
            return Err(AppupError::BadInstructionField {
                tag: "suspend",
                field: "targets",
                detail: "expected proper list".to_string(),
            });
        }
    };
    Ok(Instruction::Suspend(targets))
}

fn parse_suspend_target(term: &Term) -> Result<SuspendTarget, AppupError> {
    match term {
        Term::Atom(atom) => Ok(SuspendTarget::Module(atom.clone())),
        Term::Tuple(inner) if inner.len() == 2 => {
            let module = as_atom(&inner[0]).ok_or_else(|| AppupError::BadInstructionField {
                tag: "suspend",
                field: "module",
                detail: format!("expected atom, found {}", term_type_name(&inner[0])),
            })?;
            let timeout = parse_suspend_timeout(&inner[1], "suspend", "timeout")?;
            Ok(SuspendTarget::WithTimeout { module, timeout })
        }
        other => Err(AppupError::BadInstructionField {
            tag: "suspend",
            field: "target",
            detail: format!(
                "expected atom or {{Mod, Timeout}}, found {}",
                term_type_name(other)
            ),
        }),
    }
}

// ---------------------------------------------------------------------------
// code_change
// ---------------------------------------------------------------------------

fn parse_code_change(elems: Vec<Term>) -> Result<Instruction, AppupError> {
    let arity = elems.len();
    if arity != 2 && arity != 3 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "code_change".to_string(),
            expected_arities: &[2, 3],
            actual_arity: arity,
        });
    }
    // Each target's `Extra` is an arbitrary user term, moved out below.
    let mut rest = elems.into_iter().skip(1);
    let mode = if arity == 3 {
        // {code_change, Mode, [{Mod, Extra}]}
        parse_code_change_mode(&take_next(&mut rest))?
    } else {
        // {code_change, [{Mod, Extra}]} -- mode defaults to up
        CodeChangeMode::Up
    };
    let targets = parse_code_change_targets(take_next(&mut rest))?;
    Ok(Instruction::CodeChange { mode, targets })
}

fn parse_code_change_mode(term: &Term) -> Result<CodeChangeMode, AppupError> {
    let a = as_atom(term).ok_or_else(|| AppupError::BadInstructionField {
        tag: "code_change",
        field: "mode",
        detail: format!("expected `up` or `down`, found {}", term_type_name(term)),
    })?;
    match a.as_str() {
        "up" => Ok(CodeChangeMode::Up),
        "down" => Ok(CodeChangeMode::Down),
        other => Err(AppupError::BadInstructionField {
            tag: "code_change",
            field: "mode",
            detail: format!("expected `up` or `down`, found {other:?}"),
        }),
    }
}

/// Parse the `[{Mod, Extra}]` target list.
///
/// Consumes the term: each `Extra` is an arbitrary user term passed
/// straight to the module's `code_change/3`, and is moved into the result.
fn parse_code_change_targets(term: Term) -> Result<Vec<(Atom, Term)>, AppupError> {
    let elements = erly_etf::into_list(term).map_err(|_| AppupError::BadInstructionField {
        tag: "code_change",
        field: "targets",
        detail: "expected proper list".to_string(),
    })?;
    elements
        .into_iter()
        .map(|entry| {
            let mut inner = erly_etf::into_tuple(entry, 2)
                .map_err(|got| AppupError::BadInstructionField {
                    tag: "code_change",
                    field: "target",
                    detail: match got {
                        erly_etf::TermDescription::Tuple(arity) => {
                            format!("expected 2-tuple, got {arity}-tuple")
                        }
                        _ => "each target must be a 2-tuple {Mod, Extra}".to_string(),
                    },
                })?
                .into_iter();
            let module_term = take_next(&mut inner);
            let extra = take_next(&mut inner);
            let module = as_atom(&module_term).ok_or_else(|| AppupError::BadInstructionField {
                tag: "code_change",
                field: "module",
                detail: format!("expected atom, found {}", term_type_name(&module_term)),
            })?;
            Ok((module, extra))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// sync_nodes
// ---------------------------------------------------------------------------

fn parse_sync_nodes(elems: Vec<Term>) -> Result<Instruction, AppupError> {
    if elems.len() != 3 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "sync_nodes".to_string(),
            expected_arities: &[3],
            actual_arity: elems.len(),
        });
    }
    // `Id` is an arbitrary user term and the MFA form's argument list is
    // arbitrary too, so both are moved out rather than copied.
    let mut rest = elems.into_iter().skip(1);
    let id = take_next(&mut rest);
    let nodes = parse_sync_nodes_source(take_next(&mut rest))?;
    Ok(Instruction::SyncNodes { id, nodes })
}

fn parse_sync_nodes_source(mut term: Term) -> Result<SyncNodesSource, AppupError> {
    if is_proper_list(&term) {
        // [Node, ...]
        let nodes = parse_atom_list(&term, "sync_nodes", "nodes")?;
        return Ok(SyncNodesSource::Explicit(nodes));
    }
    // Only the `{M, F, A}` arm consumes, so take its elements in place
    // rather than routing the whole term through `into_tuple`.
    let inner = match &mut term {
        Term::Tuple(inner) if inner.len() == 3 => std::mem::take(inner),
        other => {
            return Err(AppupError::BadInstructionField {
                tag: "sync_nodes",
                field: "nodes",
                detail: format!(
                    "expected [Node] or {{M, F, A}}, found {}",
                    term_type_name(other)
                ),
            });
        }
    };
    let mut inner = inner.into_iter();
    let module_term = take_next(&mut inner);
    let function_term = take_next(&mut inner);
    let args_term = take_next(&mut inner);

    let module = as_atom(&module_term).ok_or_else(|| AppupError::BadInstructionField {
        tag: "sync_nodes",
        field: "mfa_module",
        detail: format!("expected atom, found {}", term_type_name(&module_term)),
    })?;
    let function = as_atom(&function_term).ok_or_else(|| AppupError::BadInstructionField {
        tag: "sync_nodes",
        field: "mfa_function",
        detail: format!("expected atom, found {}", term_type_name(&function_term)),
    })?;
    let args = erly_etf::into_list(args_term).map_err(|_| AppupError::BadInstructionField {
        tag: "sync_nodes",
        field: "mfa_args",
        detail: "expected proper list".to_string(),
    })?;
    Ok(SyncNodesSource::Mfa {
        module,
        function,
        args,
    })
}

// ---------------------------------------------------------------------------
// apply
// ---------------------------------------------------------------------------

fn parse_apply(elems: Vec<Term>) -> Result<Instruction, AppupError> {
    // {apply, {M, F, A}}
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "apply".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    // `A` is an arbitrary argument list, moved out rather than copied.
    let mfa_term = take_next(&mut elems.into_iter().skip(1));
    let mut inner = erly_etf::into_tuple(mfa_term, 3)
        .map_err(|got| AppupError::BadInstructionField {
            tag: "apply",
            field: "mfa",
            detail: match got {
                erly_etf::TermDescription::Tuple(arity) => {
                    format!("expected 3-tuple, got {arity}-tuple")
                }
                _ => "expected 3-tuple {M, F, A}".to_string(),
            },
        })?
        .into_iter();
    let module_term = take_next(&mut inner);
    let function_term = take_next(&mut inner);
    let args_term = take_next(&mut inner);

    let module = as_atom(&module_term).ok_or_else(|| AppupError::BadInstructionField {
        tag: "apply",
        field: "module",
        detail: format!("expected atom, found {}", term_type_name(&module_term)),
    })?;
    let function = as_atom(&function_term).ok_or_else(|| AppupError::BadInstructionField {
        tag: "apply",
        field: "function",
        detail: format!("expected atom, found {}", term_type_name(&function_term)),
    })?;
    let args = erly_etf::into_list(args_term).map_err(|_| AppupError::BadInstructionField {
        tag: "apply",
        field: "args",
        detail: "expected proper list".to_string(),
    })?;
    Ok(Instruction::Apply {
        module,
        function,
        args,
    })
}

// ---------------------------------------------------------------------------
// Sub-type parsers (Change, PurgeKind, ModType, SuspendTimeout)
// ---------------------------------------------------------------------------

/// Returns `true` iff the term is a valid `Change` value: atom `soft` or
/// 2-tuple `{advanced, _}`.
fn is_change_term(term: &Term) -> bool {
    match term {
        Term::Atom(a) => a.as_str() == "soft",
        Term::Tuple(inner) if inner.len() == 2 => {
            matches!(&inner[0], Term::Atom(a) if a.as_str() == "advanced")
        }
        _ => false,
    }
}

/// Parse a `Change` value.
///
/// Consumes the term: `Change::Advanced` carries the `Extra` payload
/// through unchanged, and that is an arbitrary user term.
fn parse_change(mut term: Term, tag: &'static str) -> Result<Change, AppupError> {
    // Only the `{advanced, Extra}` arm consumes, so take the tuple's
    // elements in place and leave `soft` its borrow.
    let inner = match &mut term {
        Term::Atom(a) if a.as_str() == "soft" => return Ok(Change::Soft),
        Term::Tuple(inner) if inner.len() == 2 => std::mem::take(inner),
        other => {
            return Err(AppupError::BadInstructionField {
                tag,
                field: "change",
                detail: format!(
                    "expected `soft` or {{advanced, Extra}}, found {}",
                    term_type_name(other)
                ),
            });
        }
    };
    let mut inner = inner.into_iter();
    let head = take_next(&mut inner);
    let extra = take_next(&mut inner);
    match &head {
        Term::Atom(a) if a.as_str() == "advanced" => Ok(Change::Advanced(extra)),
        other => Err(AppupError::BadInstructionField {
            tag,
            field: "change",
            detail: format!(
                "2-tuple Change must be {{advanced, Extra}}, got tag {:?}",
                term_type_name(other)
            ),
        }),
    }
}

fn parse_purge_kind(
    term: &Term,
    tag: &'static str,
    field: &'static str,
) -> Result<PurgeKind, AppupError> {
    let a = as_atom(term).ok_or_else(|| AppupError::BadInstructionField {
        tag,
        field,
        detail: format!("expected atom, found {}", term_type_name(term)),
    })?;
    match a.as_str() {
        "brutal_purge" => Ok(PurgeKind::BrutalPurge),
        "soft_purge" => Ok(PurgeKind::SoftPurge),
        other => Err(AppupError::BadInstructionField {
            tag,
            field,
            detail: format!("expected `brutal_purge` or `soft_purge`, found {other:?}"),
        }),
    }
}

fn parse_mod_type(term: &Term, tag: &'static str) -> Result<ModType, AppupError> {
    let a = as_atom(term).ok_or_else(|| AppupError::BadInstructionField {
        tag,
        field: "mod_type",
        detail: format!("expected atom, found {}", term_type_name(term)),
    })?;
    match a.as_str() {
        "dynamic" => Ok(ModType::Dynamic),
        "static" => Ok(ModType::Static),
        other => Err(AppupError::BadInstructionField {
            tag,
            field: "mod_type",
            detail: format!("expected `dynamic` or `static`, found {other:?}"),
        }),
    }
}

pub(crate) fn parse_suspend_timeout(
    term: &Term,
    tag: &'static str,
    field: &'static str,
) -> Result<SuspendTimeout, AppupError> {
    match term {
        Term::Atom(a) => match a.as_str() {
            "default" => Ok(SuspendTimeout::Default),
            "infinity" => Ok(SuspendTimeout::Infinity),
            other => Err(AppupError::BadInstructionField {
                tag,
                field,
                detail: format!(
                    "expected `default`, `infinity`, or integer > 0; found atom {other:?}"
                ),
            }),
        },
        Term::SmallInteger(n) => std::num::NonZeroU64::new(u64::from(*n))
            .map(SuspendTimeout::Millis)
            .ok_or_else(|| AppupError::BadInstructionField {
                tag,
                field,
                detail: "timeout must be > 0".to_string(),
            }),
        Term::Integer(n) => u64::try_from(*n)
            .ok()
            .and_then(std::num::NonZeroU64::new)
            .map(SuspendTimeout::Millis)
            .ok_or_else(|| AppupError::BadInstructionField {
                tag,
                field,
                detail: format!("timeout must be > 0, got {n}"),
            }),
        Term::BigInt(big) => {
            // Bignums are never truncated: negative and over-wide values get
            // their own typed field errors, and past those guards the shared
            // bounded projection `erly_etf::bigint_to_u64` (digits are
            // little-endian base-256; u64 is 8 bytes) always yields a value.
            if big.sign == Sign::Negative {
                return Err(AppupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout must be > 0 (negative bignum)".to_string(),
                });
            }
            if big.digits.len() > 8 {
                return Err(AppupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout bignum overflows u64".to_string(),
                });
            }
            let val = erly_etf::bigint_to_u64(big).expect("non-negative bignum within 8 digits");
            std::num::NonZeroU64::new(val)
                .map(SuspendTimeout::Millis)
                .ok_or_else(|| AppupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout must be > 0".to_string(),
                })
        }
        other => Err(AppupError::BadInstructionField {
            tag,
            field,
            detail: format!(
                "expected `default`, `infinity`, or integer > 0; found {}",
                term_type_name(other)
            ),
        }),
    }
}

// ---------------------------------------------------------------------------
// Term shape helpers
// ---------------------------------------------------------------------------

/// Pull the next element out of an already-arity-checked tuple.
///
/// Every call site checks the element count first -- either through
/// `erly_etf::into_tuple`, which only yields a `Vec` of the requested
/// arity, or through an explicit `len()` guard -- so the iterator cannot
/// run dry.
fn take_next(it: &mut impl Iterator<Item = Term>) -> Term {
    it.next().expect("element count checked by the caller")
}

fn as_tuple(term: &Term) -> Option<&Vec<Term>> {
    match term {
        Term::Tuple(v) => Some(v),
        _ => None,
    }
}

fn as_atom(term: &Term) -> Option<Atom> {
    match term {
        Term::Atom(a) => Some(a.clone()),
        _ => None,
    }
}

fn is_atom_str(term: &Term, s: &str) -> bool {
    matches!(term, Term::Atom(a) if a.as_str() == s)
}

fn is_proper_list(term: &Term) -> bool {
    match term {
        Term::Nil => true,
        Term::List { tail, .. } => matches!(tail.as_ref(), Term::Nil),
        _ => false,
    }
}

fn require_atom(
    elems: &[Term],
    idx: usize,
    tag: &'static str,
    field: &'static str,
) -> Result<Atom, AppupError> {
    as_atom(&elems[idx]).ok_or_else(|| AppupError::BadInstructionField {
        tag,
        field,
        detail: format!("expected atom, found {}", term_type_name(&elems[idx])),
    })
}

fn parse_atom_list(
    term: &Term,
    tag: &'static str,
    field: &'static str,
) -> Result<Vec<Atom>, AppupError> {
    match term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(AppupError::BadInstructionField {
                    tag,
                    field,
                    detail: "expected proper list".to_string(),
                });
            }
            elements
                .iter()
                .map(|e| {
                    as_atom(e).ok_or_else(|| AppupError::BadInstructionField {
                        tag,
                        field,
                        detail: format!("list element must be atom, found {}", term_type_name(e)),
                    })
                })
                .collect()
        }
        other => Err(AppupError::BadInstructionField {
            tag,
            field,
            detail: format!("expected list, found {}", term_type_name(other)),
        }),
    }
}

pub(crate) fn term_type_name(term: &Term) -> &'static str {
    match term {
        Term::SmallInteger(_) => "small_integer",
        Term::Integer(_) => "integer",
        Term::BigInt(_) => "bigint",
        Term::Float(_) => "float",
        Term::Atom(_) => "atom",
        Term::Tuple(_) => "tuple",
        Term::Nil => "nil",
        Term::List { .. } => "list",
        Term::Binary(_) => "binary",
        Term::BitBinary(_) => "bit_binary",
        Term::Map(_) => "map",
        Term::NativeRecord(_) => "native_record",
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "new_fun",
    }
}
