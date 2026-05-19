//! `from_term` entry point and per-instruction parsers.
//!
//! Converts a `rizer_etf::Term` (the result of OTP's `file:consult/1`
//! re-encoded as ETF) into a typed [`Appup`]. Defaults are materialised
//! on parse; consumers always see a fully-populated value.

use rizer_etf::{Sign, Term};
use rizer_symbols::Atom;

use crate::Appup;
use crate::error::{AppupError, ToplevelDetail, VersionSide};
use crate::types::{
    AddApplicationInstruction, AddModuleInstruction, ApplicationStartType, Change, CodeChangeMode,
    DeleteModuleInstruction, Instruction, LoadLowInstruction, LoadModuleInstruction, ModType,
    PurgeKind, RemoveLowInstruction, SuspendTarget, SuspendTimeout, SyncNodesSource,
    UpdateInstruction, Version, VersionMatch, VersionRegex, VersionedInstructions,
};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Parse a `rizer_etf::Term` into a typed [`Appup`].
///
/// The input must be a 3-tuple `{Vsn, [{UpFromVsn, Instructions}],
/// [{DownToVsn, Instructions}]}` as produced by OTP's `file:consult/1`
/// on a `.appup` source file (typically re-encoded as ETF for offline
/// consumption).
///
/// All instruction defaults are materialised on parse. Errors carry no
/// source positions -- `.appup` terms have none.
pub fn from_term(term: &Term) -> Result<Appup, AppupError> {
    let tuple = as_tuple(term).ok_or(AppupError::MalformedToplevel {
        detail: ToplevelDetail::NotATuple,
    })?;

    if tuple.len() != 3 {
        return Err(AppupError::MalformedToplevel {
            detail: ToplevelDetail::BadArity {
                actual_arity: tuple.len().min(255) as u8,
            },
        });
    }

    let current_vsn = parse_version_string(&tuple[0]).ok_or(AppupError::MalformedToplevel {
        detail: ToplevelDetail::CurrentVsnNotString,
    })?;

    let upgrades = parse_versioned_list(&tuple[1], VersionSide::Up)?;
    let downgrades = parse_versioned_list(&tuple[2], VersionSide::Down)?;

    Ok(Appup {
        current_vsn,
        upgrades,
        downgrades,
    })
}

// ---------------------------------------------------------------------------
// Version and VersionMatch
// ---------------------------------------------------------------------------

/// Parse a term as an Erlang `string()` (charlist or String-type atom in
/// some encoders, but per OTP's appup doc it is a `string()`, which is a
/// charlist of character codes in ETF). In practice OTP's `file:consult`
/// emits the version as a `Term::List` of small integers, or as a
/// `Term::Binary` when encoded with certain erlang versions.
///
/// Per scope-doc Open Q2: v0.1 treats `string()` as UTF-8 (valid since
/// semver-style version strings are ASCII). Returns `None` if the term
/// cannot be decoded as a string.
fn parse_version_string(term: &Term) -> Option<Version> {
    match term {
        // Erlang charlist: a proper list of SmallInteger / Integer values
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            let chars: Option<String> = elements
                .iter()
                .map(|e| match e {
                    Term::SmallInteger(b) => char::from_u32(u32::from(*b)),
                    Term::Integer(i) if *i >= 0 => char::from_u32(*i as u32),
                    _ => None,
                })
                .collect();
            chars.map(Version)
        }
        Term::Nil => Some(Version(String::new())),
        // Some ETF encoders might represent short strings as Binary
        Term::Binary(bytes) => std::str::from_utf8(bytes)
            .ok()
            .map(|s| Version(s.to_string())),
        _ => None,
    }
}

/// Parse a term as a `VersionMatch`: either an exact string or a regex binary.
fn parse_version_match(term: &Term, side: VersionSide) -> Result<VersionMatch, AppupError> {
    match term {
        Term::Binary(bytes) => Ok(VersionMatch::Regex(VersionRegex(bytes.clone()))),
        _ => {
            let v =
                parse_version_string(term).ok_or_else(|| AppupError::MalformedVersionMatch {
                    side,
                    detail: format!(
                        "expected a string() (charlist) or binary(), found {:?}",
                        term_type_name(term)
                    ),
                })?;
            Ok(VersionMatch::Exact(v))
        }
    }
}

// ---------------------------------------------------------------------------
// Versioned instruction list
// ---------------------------------------------------------------------------

fn parse_versioned_list(
    term: &Term,
    side: VersionSide,
) -> Result<Vec<VersionedInstructions>, AppupError> {
    match term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements
            .iter()
            .map(|entry| parse_versioned_entry(entry, side))
            .collect(),
        _ => {
            let detail = match side {
                VersionSide::Up => ToplevelDetail::UpgradesNotList,
                VersionSide::Down => ToplevelDetail::DowngradesNotList,
            };
            Err(AppupError::MalformedToplevel { detail })
        }
    }
}

fn parse_versioned_entry(
    term: &Term,
    side: VersionSide,
) -> Result<VersionedInstructions, AppupError> {
    let tuple = as_tuple(term).ok_or_else(|| AppupError::MalformedVersionMatch {
        side,
        detail: "each entry must be a 2-tuple {Vsn, Instructions}".to_string(),
    })?;

    if tuple.len() != 2 {
        return Err(AppupError::MalformedVersionMatch {
            side,
            detail: format!("entry must be a 2-tuple, got {}-tuple", tuple.len()),
        });
    }

    let from_or_to = parse_version_match(&tuple[0], side)?;

    let instructions = match &tuple[1] {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements
            .iter()
            .map(parse_instruction)
            .collect::<Result<Vec<_>, _>>()?,
        _ => {
            return Err(AppupError::MalformedVersionMatch {
                side,
                detail: "instruction list must be a proper list".to_string(),
            });
        }
    };

    Ok(VersionedInstructions {
        from_or_to,
        instructions,
    })
}

// ---------------------------------------------------------------------------
// Instruction dispatch
// ---------------------------------------------------------------------------

pub(crate) fn parse_instruction(term: &Term) -> Result<Instruction, AppupError> {
    match term {
        // Bare atoms
        Term::Atom(a) => parse_bare_atom_instruction(a),
        // Tuples: dispatch on tag
        Term::Tuple(elems) if !elems.is_empty() => {
            let tag = as_atom(&elems[0]).ok_or_else(|| AppupError::EtfShapeMismatch {
                expected: "atom tag at tuple position 0",
                found: term_type_name(&elems[0]),
            })?;
            dispatch_tuple_instruction(tag.as_str(), elems)
        }
        Term::Tuple(_) => Err(AppupError::EtfShapeMismatch {
            expected: "non-empty tuple instruction",
            found: "empty tuple",
        }),
        other => Err(AppupError::EtfShapeMismatch {
            expected: "instruction (atom or tuple)",
            found: term_type_name(other),
        }),
    }
}

fn parse_bare_atom_instruction(atom: &Atom) -> Result<Instruction, AppupError> {
    match atom.as_str() {
        "point_of_no_return" => Ok(Instruction::PointOfNoReturn),
        "restart_new_emulator" => Ok(Instruction::RestartNewEmulator),
        "restart_emulator" => Ok(Instruction::RestartEmulator),
        other => Err(AppupError::UnknownInstructionTag {
            tag: other.to_string(),
        }),
    }
}

fn dispatch_tuple_instruction(tag: &str, elems: &[Term]) -> Result<Instruction, AppupError> {
    match tag {
        "update" => parse_update(elems),
        "load_module" => parse_load_module(elems),
        "add_module" => parse_add_module(elems),
        "delete_module" => parse_delete_module(elems),
        "add_application" => parse_add_application(elems),
        "remove_application" => parse_remove_application(elems),
        "restart_application" => parse_restart_application(elems),
        "load_object_code" => parse_load_object_code(elems),
        "load" => parse_load_low(elems),
        "remove" => parse_remove_low(elems),
        "purge" => parse_purge(elems),
        "suspend" => parse_suspend(elems),
        "resume" => parse_resume(elems),
        "code_change" => parse_code_change(elems),
        "stop" => parse_stop(elems),
        "start" => parse_start(elems),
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

fn parse_update(elems: &[Term]) -> Result<Instruction, AppupError> {
    // elems[0] is the tag "update"
    let arity = elems.len();
    if arity < 2 || arity == 5 || arity > 8 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "update".to_string(),
            expected_arities: &[2, 3, 4, 6, 7, 8],
            actual_arity: arity.min(255) as u8,
        });
    }

    let module = require_atom(elems, 1, "update", "module")?;

    let defaults = UpdateDefaults::default();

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
                supervisor: false,
            }))
        }
        3 => {
            // Three-way disambiguation on the third element:
            // - atom `supervisor`  -> supervisor flag form
            // - atom `soft` or 2-tuple `{advanced, _}` -> Change form
            // - list -> DepMods form
            let third = &elems[2];
            if is_atom_str(third, "supervisor") {
                Ok(Instruction::Update(UpdateInstruction {
                    module,
                    mod_type: defaults.mod_type,
                    timeout: defaults.timeout,
                    change: defaults.change,
                    pre_purge: defaults.pre_purge,
                    post_purge: defaults.post_purge,
                    dep_modules: defaults.dep_modules,
                    supervisor: true,
                }))
            } else if is_change_term(third) {
                let change = parse_change(third, "update")?;
                Ok(Instruction::Update(UpdateInstruction {
                    module,
                    mod_type: defaults.mod_type,
                    timeout: defaults.timeout,
                    change,
                    pre_purge: defaults.pre_purge,
                    post_purge: defaults.post_purge,
                    dep_modules: defaults.dep_modules,
                    supervisor: false,
                }))
            } else if is_proper_list(third) {
                let dep_modules = parse_atom_list(third, "update", "dep_modules")?;
                Ok(Instruction::Update(UpdateInstruction {
                    module,
                    mod_type: defaults.mod_type,
                    timeout: defaults.timeout,
                    change: defaults.change,
                    pre_purge: defaults.pre_purge,
                    post_purge: defaults.post_purge,
                    dep_modules,
                    supervisor: false,
                }))
            } else {
                Err(AppupError::BadInstructionField {
                    tag: "update",
                    field: "arg3",
                    detail: format!(
                        "3-tuple third element must be `supervisor`, a Change term, or a list; \
                         found {:?}",
                        term_type_name(third)
                    ),
                })
            }
        }
        4 => {
            // {update, Mod, Change, DepMods}
            let change = parse_change(&elems[2], "update")?;
            let dep_modules = parse_atom_list(&elems[3], "update", "dep_modules")?;
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type: defaults.mod_type,
                timeout: defaults.timeout,
                change,
                pre_purge: defaults.pre_purge,
                post_purge: defaults.post_purge,
                dep_modules,
                supervisor: false,
            }))
        }
        6 => {
            // {update, Mod, Change, PrePurge, PostPurge, DepMods}
            let change = parse_change(&elems[2], "update")?;
            let pre_purge = parse_purge_kind(&elems[3], "update", "pre_purge")?;
            let post_purge = parse_purge_kind(&elems[4], "update", "post_purge")?;
            let dep_modules = parse_atom_list(&elems[5], "update", "dep_modules")?;
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type: defaults.mod_type,
                timeout: defaults.timeout,
                change,
                pre_purge,
                post_purge,
                dep_modules,
                supervisor: false,
            }))
        }
        7 => {
            // {update, Mod, Timeout, Change, PrePurge, PostPurge, DepMods}
            let timeout = parse_suspend_timeout(&elems[2], "update", "timeout")?;
            let change = parse_change(&elems[3], "update")?;
            let pre_purge = parse_purge_kind(&elems[4], "update", "pre_purge")?;
            let post_purge = parse_purge_kind(&elems[5], "update", "post_purge")?;
            let dep_modules = parse_atom_list(&elems[6], "update", "dep_modules")?;
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type: defaults.mod_type,
                timeout,
                change,
                pre_purge,
                post_purge,
                dep_modules,
                supervisor: false,
            }))
        }
        8 => {
            // {update, Mod, ModType, Timeout, Change, PrePurge, PostPurge, DepMods}
            let mod_type = parse_mod_type(&elems[2], "update")?;
            let timeout = parse_suspend_timeout(&elems[3], "update", "timeout")?;
            let change = parse_change(&elems[4], "update")?;
            let pre_purge = parse_purge_kind(&elems[5], "update", "pre_purge")?;
            let post_purge = parse_purge_kind(&elems[6], "update", "post_purge")?;
            let dep_modules = parse_atom_list(&elems[7], "update", "dep_modules")?;
            Ok(Instruction::Update(UpdateInstruction {
                module,
                mod_type,
                timeout,
                change,
                pre_purge,
                post_purge,
                dep_modules,
                supervisor: false,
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
            actual_arity: n.min(255) as u8,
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
            actual_arity: n.min(255) as u8,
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
            actual_arity: n.min(255) as u8,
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
            actual_arity: n.min(255) as u8,
        }),
    }
}

fn parse_application_start_type(term: &Term) -> Result<ApplicationStartType, AppupError> {
    let a = as_atom(term).ok_or_else(|| AppupError::BadInstructionField {
        tag: "add_application",
        field: "type",
        detail: format!("expected atom, found {:?}", term_type_name(term)),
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
            actual_arity: elems.len().min(255) as u8,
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
            actual_arity: elems.len().min(255) as u8,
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
            actual_arity: elems.len().min(255) as u8,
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
        detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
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
            actual_arity: elems.len().min(255) as u8,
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
        detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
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
            actual_arity: elems.len().min(255) as u8,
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
        detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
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
            actual_arity: elems.len().min(255) as u8,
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
            actual_arity: elems.len().min(255) as u8,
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
            actual_arity: elems.len().min(255) as u8,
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
            actual_arity: elems.len().min(255) as u8,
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
            actual_arity: elems.len().min(255) as u8,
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
                detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
            })?;
            let timeout = parse_suspend_timeout(&inner[1], "suspend", "timeout")?;
            Ok(SuspendTarget::WithTimeout { module, timeout })
        }
        other => Err(AppupError::BadInstructionField {
            tag: "suspend",
            field: "target",
            detail: format!(
                "expected atom or {{Mod, Timeout}}, found {:?}",
                term_type_name(other)
            ),
        }),
    }
}

// ---------------------------------------------------------------------------
// code_change
// ---------------------------------------------------------------------------

fn parse_code_change(elems: &[Term]) -> Result<Instruction, AppupError> {
    match elems.len() {
        2 => {
            // {code_change, [{Mod, Extra}]}  -- mode defaults to up
            let targets = parse_code_change_targets(&elems[1])?;
            Ok(Instruction::CodeChange {
                mode: CodeChangeMode::Up,
                targets,
            })
        }
        3 => {
            // {code_change, Mode, [{Mod, Extra}]}
            let mode = parse_code_change_mode(&elems[1])?;
            let targets = parse_code_change_targets(&elems[2])?;
            Ok(Instruction::CodeChange { mode, targets })
        }
        n => Err(AppupError::UnsupportedInstructionShape {
            tag: "code_change".to_string(),
            expected_arities: &[2, 3],
            actual_arity: n.min(255) as u8,
        }),
    }
}

fn parse_code_change_mode(term: &Term) -> Result<CodeChangeMode, AppupError> {
    let a = as_atom(term).ok_or_else(|| AppupError::BadInstructionField {
        tag: "code_change",
        field: "mode",
        detail: format!("expected `up` or `down`, found {:?}", term_type_name(term)),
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

fn parse_code_change_targets(term: &Term) -> Result<Vec<(Atom, Term)>, AppupError> {
    let elements: &[Term] = match term {
        Term::Nil => &[],
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => {
            return Err(AppupError::BadInstructionField {
                tag: "code_change",
                field: "targets",
                detail: "expected proper list".to_string(),
            });
        }
    };
    elements
        .iter()
        .map(|entry| {
            let inner = as_tuple(entry).ok_or_else(|| AppupError::BadInstructionField {
                tag: "code_change",
                field: "target",
                detail: "each target must be a 2-tuple {Mod, Extra}".to_string(),
            })?;
            if inner.len() != 2 {
                return Err(AppupError::BadInstructionField {
                    tag: "code_change",
                    field: "target",
                    detail: format!("expected 2-tuple, got {}-tuple", inner.len()),
                });
            }
            let module = as_atom(&inner[0]).ok_or_else(|| AppupError::BadInstructionField {
                tag: "code_change",
                field: "module",
                detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
            })?;
            Ok((module, inner[1].clone()))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// sync_nodes
// ---------------------------------------------------------------------------

fn parse_sync_nodes(elems: &[Term]) -> Result<Instruction, AppupError> {
    if elems.len() != 3 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "sync_nodes".to_string(),
            expected_arities: &[3],
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let id = elems[1].clone();
    let nodes = parse_sync_nodes_source(&elems[2])?;
    Ok(Instruction::SyncNodes { id, nodes })
}

fn parse_sync_nodes_source(term: &Term) -> Result<SyncNodesSource, AppupError> {
    if matches!(term, Term::Nil) || is_proper_list(term) {
        // [Node, ...]
        let nodes = parse_atom_list(term, "sync_nodes", "nodes")?;
        return Ok(SyncNodesSource::Explicit(nodes));
    }
    if let Some(inner) = as_tuple(term)
        && inner.len() == 3
    {
        let module = as_atom(&inner[0]).ok_or_else(|| AppupError::BadInstructionField {
            tag: "sync_nodes",
            field: "mfa_module",
            detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
        })?;
        let function = as_atom(&inner[1]).ok_or_else(|| AppupError::BadInstructionField {
            tag: "sync_nodes",
            field: "mfa_function",
            detail: format!("expected atom, found {:?}", term_type_name(&inner[1])),
        })?;
        let args: Vec<Term> = match &inner[2] {
            Term::Nil => Vec::new(),
            Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
            _ => {
                return Err(AppupError::BadInstructionField {
                    tag: "sync_nodes",
                    field: "mfa_args",
                    detail: "expected proper list".to_string(),
                });
            }
        };
        return Ok(SyncNodesSource::Mfa {
            module,
            function,
            args,
        });
    }
    Err(AppupError::BadInstructionField {
        tag: "sync_nodes",
        field: "nodes",
        detail: format!(
            "expected [Node] or {{M, F, A}}, found {:?}",
            term_type_name(term)
        ),
    })
}

// ---------------------------------------------------------------------------
// apply
// ---------------------------------------------------------------------------

fn parse_apply(elems: &[Term]) -> Result<Instruction, AppupError> {
    // {apply, {M, F, A}}
    if elems.len() != 2 {
        return Err(AppupError::UnsupportedInstructionShape {
            tag: "apply".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let inner = as_tuple(&elems[1]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "apply",
        field: "mfa",
        detail: "expected 3-tuple {M, F, A}".to_string(),
    })?;
    if inner.len() != 3 {
        return Err(AppupError::BadInstructionField {
            tag: "apply",
            field: "mfa",
            detail: format!("expected 3-tuple, got {}-tuple", inner.len()),
        });
    }
    let module = as_atom(&inner[0]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "apply",
        field: "module",
        detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
    })?;
    let function = as_atom(&inner[1]).ok_or_else(|| AppupError::BadInstructionField {
        tag: "apply",
        field: "function",
        detail: format!("expected atom, found {:?}", term_type_name(&inner[1])),
    })?;
    let args: Vec<Term> = match &inner[2] {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
        _ => {
            return Err(AppupError::BadInstructionField {
                tag: "apply",
                field: "args",
                detail: "expected proper list".to_string(),
            });
        }
    };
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

fn parse_change(term: &Term, tag: &'static str) -> Result<Change, AppupError> {
    match term {
        Term::Atom(a) if a.as_str() == "soft" => Ok(Change::Soft),
        Term::Tuple(inner) if inner.len() == 2 => match &inner[0] {
            Term::Atom(a) if a.as_str() == "advanced" => Ok(Change::Advanced(inner[1].clone())),
            _ => Err(AppupError::BadInstructionField {
                tag,
                field: "change",
                detail: format!(
                    "2-tuple Change must be {{advanced, Extra}}, got tag {:?}",
                    term_type_name(&inner[0])
                ),
            }),
        },
        other => Err(AppupError::BadInstructionField {
            tag,
            field: "change",
            detail: format!(
                "expected `soft` or {{advanced, Extra}}, found {:?}",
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
        detail: format!("expected atom, found {:?}", term_type_name(term)),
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
        detail: format!("expected atom, found {:?}", term_type_name(term)),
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
        Term::SmallInteger(n) if *n > 0 => Ok(SuspendTimeout::Millis(u64::from(*n))),
        Term::SmallInteger(0) => Err(AppupError::BadInstructionField {
            tag,
            field,
            detail: "timeout must be > 0".to_string(),
        }),
        Term::Integer(n) if *n > 0 => Ok(SuspendTimeout::Millis(*n as u64)),
        Term::Integer(n) => Err(AppupError::BadInstructionField {
            tag,
            field,
            detail: format!("timeout must be > 0, got {n}"),
        }),
        Term::BigInt(big) => {
            // Per Open Q3 in the scope doc: reject bignums that overflow u64.
            if big.sign == Sign::Negative {
                return Err(AppupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout must be > 0 (negative bignum)".to_string(),
                });
            }
            // digits are little-endian base-256; u64 is 8 bytes
            if big.digits.len() > 8 {
                return Err(AppupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout bignum overflows u64".to_string(),
                });
            }
            let mut val: u64 = 0;
            for (i, &b) in big.digits.iter().enumerate() {
                val |= (b as u64) << (8 * i);
            }
            if val == 0 {
                Err(AppupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout must be > 0".to_string(),
                })
            } else {
                Ok(SuspendTimeout::Millis(val))
            }
        }
        other => Err(AppupError::BadInstructionField {
            tag,
            field,
            detail: format!(
                "expected `default`, `infinity`, or integer > 0; found {:?}",
                term_type_name(other)
            ),
        }),
    }
}

// ---------------------------------------------------------------------------
// Term shape helpers
// ---------------------------------------------------------------------------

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
        detail: format!("expected atom, found {:?}", term_type_name(&elems[idx])),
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
                        detail: format!("list element must be atom, found {:?}", term_type_name(e)),
                    })
                })
                .collect()
        }
        other => Err(AppupError::BadInstructionField {
            tag,
            field,
            detail: format!("expected list, found {:?}", term_type_name(other)),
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
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "new_fun",
        // Distribution-layer artifact: rizer_etf::decode rejects tag 82 with
        // UnknownTag when no connection state is available, so this variant
        // cannot appear in terms decoded from disk. However, Term::AtomCacheRef
        // is a public enum variant and a user can construct one manually and
        // pass it inside Change::Advanced, SyncNodes.id, Apply.args, etc. --
        // the printer's push_term fallback calls term_type_name on the result,
        // so panicking here would violate the crate's no-panic-on-user-input
        // contract (lib.rs:26). Return a descriptive string instead.
        Term::AtomCacheRef(_) => "atom_cache_ref",
    }
}
