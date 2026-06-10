//! `from_term` entry point and per-instruction parsers.
//!
//! Converts a `erly_etf::Term` (the result of OTP's `file:consult/1`
//! re-encoded as ETF) into a typed [`Relup`]. The key difference from
//! `erly-appup`'s parser is that script entries are **3-tuples**
//! `{Vsn, Descr, Instructions}` (not 2-tuples), and version strings
//! must be string() -- binary regex is not valid at this position.
//!
//! High-level appup instruction tags (`update`, `load_module`, etc.)
//! surface as `RelupError::HighLevelInstructionInRelup` rather than
//! `UnknownInstructionTag`, giving consumers a useful diagnostic when
//! a build pipeline bypassed `systools:make_relup`.

// Mirrors erly_appup::parse::* (term-shape helpers, sub-type parsers).
// These are crate-private in erly-appup so we copy the relevant subset.
// erly-appup's surface stays narrow; a future 1.0 sweep may consolidate.

use erly_etf::{Sign, Term};
use erly_symbols::Atom;

use crate::error::{RelupError, ToplevelDetail, VersionSide};
use crate::types::{
    CodeChangeMode, LoadLowInstruction, LowLevelInstruction, PurgeKind, Relup,
    RemoveLowInstruction, SuspendTarget, SuspendTimeout, SyncNodesSource, Version, VersionedScript,
};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Parse a `erly_etf::Term` into a typed [`Relup`].
///
/// The input must be a 3-tuple `{Vsn, [{UpFromVsn, Descr, Instructions}],
/// [{DownToVsn, Descr, Instructions}]}` as produced by OTP's `file:consult/1`
/// on a `.relup` file (typically re-encoded as ETF for offline consumption).
///
/// Errors carry no source positions -- `.relup` terms have none.
pub fn from_term(term: &Term) -> Result<Relup, RelupError> {
    let tuple = as_tuple(term).ok_or(RelupError::MalformedToplevel {
        detail: ToplevelDetail::NotATuple,
    })?;

    if tuple.len() != 3 {
        return Err(RelupError::MalformedToplevel {
            detail: ToplevelDetail::BadArity {
                actual_arity: tuple.len().min(255) as u8,
            },
        });
    }

    let current_vsn = parse_version_string(&tuple[0]).ok_or(RelupError::MalformedToplevel {
        detail: ToplevelDetail::CurrentVsnNotString,
    })?;

    let upgrades = parse_script_list(&tuple[1], VersionSide::Up)?;
    let downgrades = parse_script_list(&tuple[2], VersionSide::Down)?;

    Ok(Relup {
        current_vsn,
        upgrades,
        downgrades,
    })
}

// ---------------------------------------------------------------------------
// Version (string-only; no binary/regex)
// ---------------------------------------------------------------------------

/// Parse a term as an Erlang `string()` (charlist). Returns `None` if the
/// term cannot be decoded as a string.
///
/// Relup files do **not** use binary versions -- that is an appup-only
/// feature. A `Term::Binary` here is rejected by the caller via
/// `MalformedVersion`.
fn parse_version_string(term: &Term) -> Option<Version> {
    match term {
        // Erlang charlist: proper list of SmallInteger / Integer values.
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
        // Binary is NOT valid for relup versions (unlike appup). Callers
        // detect the binary case and produce MalformedVersion.
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Script list
// ---------------------------------------------------------------------------

fn parse_script_list(term: &Term, side: VersionSide) -> Result<Vec<VersionedScript>, RelupError> {
    match term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements
            .iter()
            .map(|entry| parse_script_entry(entry, side))
            .collect(),
        _ => {
            let detail = match side {
                VersionSide::Up => ToplevelDetail::UpgradesNotList,
                VersionSide::Down => ToplevelDetail::DowngradesNotList,
            };
            Err(RelupError::MalformedToplevel { detail })
        }
    }
}

fn parse_script_entry(term: &Term, side: VersionSide) -> Result<VersionedScript, RelupError> {
    let tuple = as_tuple(term).ok_or_else(|| RelupError::MalformedScriptEntry {
        side,
        detail: "each entry must be a 3-tuple {Vsn, Descr, Instructions}".to_string(),
    })?;

    if tuple.len() != 3 {
        return Err(RelupError::MalformedScriptEntry {
            side,
            detail: format!(
                "entry must be a 3-tuple {{Vsn, Descr, Instructions}}, got {}-tuple",
                tuple.len()
            ),
        });
    }

    // Version at position 0 must be a string (not a binary).
    let from_or_to = match &tuple[0] {
        Term::Binary(_) => {
            return Err(RelupError::MalformedVersion {
                side,
                detail: "expected string() (charlist), found binary; relup files do not use binary version patterns".to_string(),
            });
        }
        other => parse_version_string(other).ok_or_else(|| RelupError::MalformedVersion {
            side,
            detail: format!(
                "expected string() (charlist), found {:?}",
                term_type_name(other)
            ),
        })?,
    };

    // Position 1 is `Descr` -- opaque, carry through unchanged.
    let descr = tuple[1].clone();

    // Position 2 is the instruction list.
    let instructions = match &tuple[2] {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements
            .iter()
            .map(parse_instruction)
            .collect::<Result<Vec<_>, _>>()?,
        _ => {
            return Err(RelupError::MalformedScriptEntry {
                side,
                detail: "instruction list must be a proper list".to_string(),
            });
        }
    };

    Ok(VersionedScript {
        from_or_to,
        descr,
        instructions,
    })
}

// ---------------------------------------------------------------------------
// Instruction dispatch
// ---------------------------------------------------------------------------

fn parse_instruction(term: &Term) -> Result<LowLevelInstruction, RelupError> {
    match term {
        // Bare atoms
        Term::Atom(a) => parse_bare_atom_instruction(a),
        // Tuples: dispatch on tag
        Term::Tuple(elems) if !elems.is_empty() => {
            let tag = as_atom(&elems[0]).ok_or_else(|| RelupError::EtfShapeMismatch {
                expected: "atom tag at tuple position 0",
                found: term_type_name(&elems[0]),
            })?;
            dispatch_tuple_instruction(tag.as_str(), elems)
        }
        Term::Tuple(_) => Err(RelupError::EtfShapeMismatch {
            expected: "non-empty tuple instruction",
            found: "empty tuple",
        }),
        other => Err(RelupError::EtfShapeMismatch {
            expected: "instruction (atom or tuple)",
            found: term_type_name(other),
        }),
    }
}

fn parse_bare_atom_instruction(atom: &Atom) -> Result<LowLevelInstruction, RelupError> {
    match atom.as_str() {
        "point_of_no_return" => Ok(LowLevelInstruction::PointOfNoReturn),
        "restart_new_emulator" => Ok(LowLevelInstruction::RestartNewEmulator),
        "restart_emulator" => Ok(LowLevelInstruction::RestartEmulator),
        other => Err(RelupError::UnknownInstructionTag {
            tag: other.to_string(),
        }),
    }
}

/// The seven appup high-level instruction tags. Any of these appearing in
/// a relup surfaces as `HighLevelInstructionInRelup`.
fn is_high_level_tag(tag: &str) -> bool {
    matches!(
        tag,
        "update"
            | "load_module"
            | "add_module"
            | "delete_module"
            | "add_application"
            | "remove_application"
            | "restart_application"
    )
}

fn dispatch_tuple_instruction(
    tag: &str,
    elems: &[Term],
) -> Result<LowLevelInstruction, RelupError> {
    if is_high_level_tag(tag) {
        return Err(RelupError::HighLevelInstructionInRelup {
            tag: tag.to_string(),
        });
    }
    match tag {
        // `restart` and `reboot` are recognised by systools_rc:check_op/1
        // (sasl/src/systools_rc.erl:801-802) as valid action-level tags, but
        // release_handler_1:eval/2 (sasl/src/release_handler_1.erl:466-469)
        // only handles `restart_emulator` and `restart_new_emulator` via
        // script eval. `restart`/`reboot` belong at the install_release/2
        // second-arg (action) level, not in the instruction script.
        "restart" | "reboot" => Err(RelupError::UnsupportedInScript {
            tag: tag.to_string(),
            reason: "tag is a valid action-level instruction (install_release/2 second arg, \
                     accepted by systools_rc:check_op/1) but cannot appear in a relup script \
                     per release_handler_1:eval/2 -- use restart_emulator or \
                     restart_new_emulator for script-level emulator restarts",
        }),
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
        other => Err(RelupError::UnknownInstructionTag {
            tag: other.to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// load_object_code
// ---------------------------------------------------------------------------

fn parse_load_object_code(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    // {load_object_code, {App, Vsn, [Mod]}}
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "load_object_code".to_string(),
            expected_arity: 2,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let inner = as_tuple(&elems[1]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "load_object_code",
        field: "arg",
        detail: "expected 3-tuple {App, Vsn, [Mod]}".to_string(),
    })?;
    if inner.len() != 3 {
        return Err(RelupError::BadInstructionField {
            tag: "load_object_code",
            field: "arg",
            detail: format!(
                "expected 3-tuple {{App, Vsn, [Mod]}}, got {}-tuple",
                inner.len()
            ),
        });
    }
    let application = as_atom(&inner[0]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "load_object_code",
        field: "application",
        detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
    })?;
    let vsn = parse_version_string(&inner[1]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "load_object_code",
        field: "vsn",
        detail: "expected string()".to_string(),
    })?;
    let modules = parse_atom_list(&inner[2], "load_object_code", "modules")?;
    Ok(LowLevelInstruction::LoadObjectCode {
        application,
        vsn,
        modules,
    })
}

// ---------------------------------------------------------------------------
// load / remove (low-level)
// ---------------------------------------------------------------------------

fn parse_load_low(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    // {load, {Mod, PrePurge, PostPurge}}
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "load".to_string(),
            expected_arity: 2,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let inner = as_tuple(&elems[1]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "load",
        field: "arg",
        detail: "expected 3-tuple {Mod, PrePurge, PostPurge}".to_string(),
    })?;
    if inner.len() != 3 {
        return Err(RelupError::BadInstructionField {
            tag: "load",
            field: "arg",
            detail: format!("expected 3-tuple, got {}-tuple", inner.len()),
        });
    }
    let module = as_atom(&inner[0]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "load",
        field: "module",
        detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
    })?;
    let pre_purge = parse_purge_kind(&inner[1], "load", "pre_purge")?;
    let post_purge = parse_purge_kind(&inner[2], "load", "post_purge")?;
    Ok(LowLevelInstruction::Load(LoadLowInstruction {
        module,
        pre_purge,
        post_purge,
    }))
}

fn parse_remove_low(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    // {remove, {Mod, PrePurge, PostPurge}}
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "remove".to_string(),
            expected_arity: 2,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let inner = as_tuple(&elems[1]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "remove",
        field: "arg",
        detail: "expected 3-tuple {Mod, PrePurge, PostPurge}".to_string(),
    })?;
    if inner.len() != 3 {
        return Err(RelupError::BadInstructionField {
            tag: "remove",
            field: "arg",
            detail: format!("expected 3-tuple, got {}-tuple", inner.len()),
        });
    }
    let module = as_atom(&inner[0]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "remove",
        field: "module",
        detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
    })?;
    let pre_purge = parse_purge_kind(&inner[1], "remove", "pre_purge")?;
    let post_purge = parse_purge_kind(&inner[2], "remove", "post_purge")?;
    Ok(LowLevelInstruction::Remove(RemoveLowInstruction {
        module,
        pre_purge,
        post_purge,
    }))
}

// ---------------------------------------------------------------------------
// purge / resume / stop / start
// ---------------------------------------------------------------------------

fn parse_purge(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "purge".to_string(),
            expected_arity: 2,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let modules = parse_atom_list(&elems[1], "purge", "modules")?;
    Ok(LowLevelInstruction::Purge(modules))
}

fn parse_resume(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "resume".to_string(),
            expected_arity: 2,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let modules = parse_atom_list(&elems[1], "resume", "modules")?;
    Ok(LowLevelInstruction::Resume(modules))
}

fn parse_stop(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "stop".to_string(),
            expected_arity: 2,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let modules = parse_atom_list(&elems[1], "stop", "modules")?;
    Ok(LowLevelInstruction::Stop(modules))
}

fn parse_start(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "start".to_string(),
            expected_arity: 2,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let modules = parse_atom_list(&elems[1], "start", "modules")?;
    Ok(LowLevelInstruction::Start(modules))
}

// ---------------------------------------------------------------------------
// suspend
// ---------------------------------------------------------------------------

fn parse_suspend(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "suspend".to_string(),
            expected_arity: 2,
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
            return Err(RelupError::BadInstructionField {
                tag: "suspend",
                field: "targets",
                detail: "expected proper list".to_string(),
            });
        }
    };
    Ok(LowLevelInstruction::Suspend(targets))
}

fn parse_suspend_target(term: &Term) -> Result<SuspendTarget, RelupError> {
    match term {
        Term::Atom(atom) => Ok(SuspendTarget::Module(atom.clone())),
        Term::Tuple(inner) if inner.len() == 2 => {
            let module = as_atom(&inner[0]).ok_or_else(|| RelupError::BadInstructionField {
                tag: "suspend",
                field: "module",
                detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
            })?;
            let timeout = parse_suspend_timeout(&inner[1], "suspend", "timeout")?;
            Ok(SuspendTarget::WithTimeout { module, timeout })
        }
        other => Err(RelupError::BadInstructionField {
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

fn parse_code_change(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    match elems.len() {
        2 => {
            // {code_change, [{Mod, Extra}]}  -- mode defaults to up
            let targets = parse_code_change_targets(&elems[1])?;
            Ok(LowLevelInstruction::CodeChange {
                mode: CodeChangeMode::Up,
                targets,
            })
        }
        3 => {
            // {code_change, Mode, [{Mod, Extra}]}
            let mode = parse_code_change_mode(&elems[1])?;
            let targets = parse_code_change_targets(&elems[2])?;
            Ok(LowLevelInstruction::CodeChange { mode, targets })
        }
        n => Err(RelupError::UnsupportedInstructionShape {
            tag: "code_change".to_string(),
            expected_arity: 2,
            actual_arity: n.min(255) as u8,
        }),
    }
}

fn parse_code_change_mode(term: &Term) -> Result<CodeChangeMode, RelupError> {
    let a = as_atom(term).ok_or_else(|| RelupError::BadInstructionField {
        tag: "code_change",
        field: "mode",
        detail: format!("expected `up` or `down`, found {:?}", term_type_name(term)),
    })?;
    match a.as_str() {
        "up" => Ok(CodeChangeMode::Up),
        "down" => Ok(CodeChangeMode::Down),
        other => Err(RelupError::BadInstructionField {
            tag: "code_change",
            field: "mode",
            detail: format!(
                "code_change mode atom must be `up` or `down`; got {other:?}. \
                 OTP's systools rejects non-`up`/`down` modes at build time via \
                 `systools_rc:check_mode/1` (lib/sasl/src/systools_rc.erl lines 908-910); \
                 erly rejects them here at parse time to surface the same class \
                 of typos in hand-crafted relups."
            ),
        }),
    }
}

fn parse_code_change_targets(term: &Term) -> Result<Vec<(Atom, Term)>, RelupError> {
    let elements: &[Term] = match term {
        Term::Nil => &[],
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => {
            return Err(RelupError::BadInstructionField {
                tag: "code_change",
                field: "targets",
                detail: "expected proper list".to_string(),
            });
        }
    };
    elements
        .iter()
        .map(|entry| {
            let inner = as_tuple(entry).ok_or_else(|| RelupError::BadInstructionField {
                tag: "code_change",
                field: "target",
                detail: "each target must be a 2-tuple {Mod, Extra}".to_string(),
            })?;
            if inner.len() != 2 {
                return Err(RelupError::BadInstructionField {
                    tag: "code_change",
                    field: "target",
                    detail: format!("expected 2-tuple, got {}-tuple", inner.len()),
                });
            }
            let module = as_atom(&inner[0]).ok_or_else(|| RelupError::BadInstructionField {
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

fn parse_sync_nodes(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 3 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "sync_nodes".to_string(),
            expected_arity: 3,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let id = elems[1].clone();
    let nodes = parse_sync_nodes_source(&elems[2])?;
    Ok(LowLevelInstruction::SyncNodes { id, nodes })
}

fn parse_sync_nodes_source(term: &Term) -> Result<SyncNodesSource, RelupError> {
    if matches!(term, Term::Nil) || is_proper_list(term) {
        let nodes = parse_atom_list(term, "sync_nodes", "nodes")?;
        return Ok(SyncNodesSource::Explicit(nodes));
    }
    if let Some(inner) = as_tuple(term)
        && inner.len() == 3
    {
        let module = as_atom(&inner[0]).ok_or_else(|| RelupError::BadInstructionField {
            tag: "sync_nodes",
            field: "mfa_module",
            detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
        })?;
        let function = as_atom(&inner[1]).ok_or_else(|| RelupError::BadInstructionField {
            tag: "sync_nodes",
            field: "mfa_function",
            detail: format!("expected atom, found {:?}", term_type_name(&inner[1])),
        })?;
        let args: Vec<Term> = match &inner[2] {
            Term::Nil => Vec::new(),
            Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
            _ => {
                return Err(RelupError::BadInstructionField {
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
    Err(RelupError::BadInstructionField {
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

fn parse_apply(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    // {apply, {M, F, A}}
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "apply".to_string(),
            expected_arity: 2,
            actual_arity: elems.len().min(255) as u8,
        });
    }
    let inner = as_tuple(&elems[1]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "apply",
        field: "mfa",
        detail: "expected 3-tuple {M, F, A}".to_string(),
    })?;
    if inner.len() != 3 {
        return Err(RelupError::BadInstructionField {
            tag: "apply",
            field: "mfa",
            detail: format!("expected 3-tuple, got {}-tuple", inner.len()),
        });
    }
    let module = as_atom(&inner[0]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "apply",
        field: "module",
        detail: format!("expected atom, found {:?}", term_type_name(&inner[0])),
    })?;
    let function = as_atom(&inner[1]).ok_or_else(|| RelupError::BadInstructionField {
        tag: "apply",
        field: "function",
        detail: format!("expected atom, found {:?}", term_type_name(&inner[1])),
    })?;
    let args: Vec<Term> = match &inner[2] {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
        _ => {
            return Err(RelupError::BadInstructionField {
                tag: "apply",
                field: "args",
                detail: "expected proper list".to_string(),
            });
        }
    };
    Ok(LowLevelInstruction::Apply {
        module,
        function,
        args,
    })
}

// ---------------------------------------------------------------------------
// Sub-type parsers (PurgeKind, SuspendTimeout)
// Mirrors erly_appup::parse::parse_purge_kind, parse_suspend_timeout.
// ---------------------------------------------------------------------------

fn parse_purge_kind(
    term: &Term,
    tag: &'static str,
    field: &'static str,
) -> Result<PurgeKind, RelupError> {
    let a = as_atom(term).ok_or_else(|| RelupError::BadInstructionField {
        tag,
        field,
        detail: format!("expected atom, found {:?}", term_type_name(term)),
    })?;
    match a.as_str() {
        "brutal_purge" => Ok(PurgeKind::BrutalPurge),
        "soft_purge" => Ok(PurgeKind::SoftPurge),
        other => Err(RelupError::BadInstructionField {
            tag,
            field,
            detail: format!("expected `brutal_purge` or `soft_purge`, found {other:?}"),
        }),
    }
}

fn parse_suspend_timeout(
    term: &Term,
    tag: &'static str,
    field: &'static str,
) -> Result<SuspendTimeout, RelupError> {
    match term {
        Term::Atom(a) => match a.as_str() {
            "default" => Ok(SuspendTimeout::Default),
            "infinity" => Ok(SuspendTimeout::Infinity),
            other => Err(RelupError::BadInstructionField {
                tag,
                field,
                detail: format!(
                    "expected `default`, `infinity`, or integer > 0; found atom {other:?}"
                ),
            }),
        },
        Term::SmallInteger(n) => std::num::NonZeroU64::new(u64::from(*n))
            .map(SuspendTimeout::Millis)
            .ok_or_else(|| RelupError::BadInstructionField {
                tag,
                field,
                detail: "timeout must be > 0".to_string(),
            }),
        Term::Integer(n) => u64::try_from(*n)
            .ok()
            .and_then(std::num::NonZeroU64::new)
            .map(SuspendTimeout::Millis)
            .ok_or_else(|| RelupError::BadInstructionField {
                tag,
                field,
                detail: format!("timeout must be > 0, got {n}"),
            }),
        Term::BigInt(big) => {
            if big.sign == Sign::Negative {
                return Err(RelupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout must be > 0 (negative bignum)".to_string(),
                });
            }
            if big.digits.len() > 8 {
                return Err(RelupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout bignum overflows u64".to_string(),
                });
            }
            let mut val: u64 = 0;
            for (i, &b) in big.digits.iter().enumerate() {
                val |= (b as u64) << (8 * i);
            }
            std::num::NonZeroU64::new(val)
                .map(SuspendTimeout::Millis)
                .ok_or_else(|| RelupError::BadInstructionField {
                    tag,
                    field,
                    detail: "timeout must be > 0".to_string(),
                })
        }
        other => Err(RelupError::BadInstructionField {
            tag,
            field,
            detail: format!(
                "expected `default`, `infinity`, or integer >= 0; found {:?}",
                term_type_name(other)
            ),
        }),
    }
}

// ---------------------------------------------------------------------------
// Term shape helpers
// Mirrors erly_appup::parse::{as_tuple, as_atom, is_proper_list, ...}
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

fn is_proper_list(term: &Term) -> bool {
    match term {
        Term::Nil => true,
        Term::List { tail, .. } => matches!(tail.as_ref(), Term::Nil),
        _ => false,
    }
}

fn parse_atom_list(
    term: &Term,
    tag: &'static str,
    field: &'static str,
) -> Result<Vec<Atom>, RelupError> {
    match term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(RelupError::BadInstructionField {
                    tag,
                    field,
                    detail: "expected proper list".to_string(),
                });
            }
            elements
                .iter()
                .map(|e| {
                    as_atom(e).ok_or_else(|| RelupError::BadInstructionField {
                        tag,
                        field,
                        detail: format!("list element must be atom, found {:?}", term_type_name(e)),
                    })
                })
                .collect()
        }
        other => Err(RelupError::BadInstructionField {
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
        Term::NativeRecord(_) => "native_record",
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "new_fun",
        // Distribution-layer artifact: erly_etf::decode rejects tag 82 with
        // UnknownTag, so this variant cannot appear in terms read from disk.
        // Returning a static string instead of unreachable!() keeps the
        // function panic-free for manually constructed Term values.
        Term::AtomCacheRef(_) => "atom_cache_ref",
    }
}
