//! `from_term` entry point and per-instruction parsers.
//!
//! Converts a `erly_etf::Term` (the result of OTP's `file:consult/1`
//! re-encoded as ETF) into a typed [`Relup`]. The key difference from
//! `erly_release::appup`'s parser is that script entries are **3-tuples**
//! `{Vsn, Descr, Instructions}` (not 2-tuples), and version strings
//! must be string() -- binary regex is not valid at this position.
//!
//! High-level appup instruction tags (`update`, `load_module`, etc.)
//! surface as `RelupError::HighLevelInstructionInRelup` rather than
//! `UnknownInstructionTag`, giving callers a useful diagnostic when
//! a build pipeline bypassed `systools:make_relup`.

// Mirrors crate::appup::parse::* (term-shape helpers, sub-type parsers).
// These are crate-private in erly_release::appup so we copy the relevant subset.
// erly_release::appup's surface stays narrow; a future 1.0 sweep may consolidate.

use erly_etf::{Sign, Term};
use erly_symbols::Atom;

use super::error::{RelupError, ToplevelDetail, VersionSide};
use super::types::{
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
/// Takes ownership so the parser can move the subterms it keeps rather
/// than deep-copying them: each script entry's `Descr`, `code_change`
/// extras, `sync_nodes` ids, and `sync_nodes` / `apply` argument lists
/// are all arbitrary user terms. Callers who need the input term
/// afterwards clone before calling.
///
/// Errors carry no source positions -- `.relup` terms have none.
pub fn from_term(term: Term) -> Result<Relup, RelupError> {
    let mut tuple = erly_etf::into_tuple(term, 3)
        .map_err(|got| RelupError::MalformedToplevel {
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

    let current_vsn = parse_version_string(&vsn_term).ok_or(RelupError::MalformedToplevel {
        detail: ToplevelDetail::CurrentVsnNotString,
    })?;

    let upgrades = parse_script_list(upgrades_term, VersionSide::Up)?;
    let downgrades = parse_script_list(downgrades_term, VersionSide::Down)?;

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
    // `erly_etf::decode_string` is the workspace's charlist decoder. It also
    // accepts `Term::Binary`, which is NOT valid for a relup version (unlike
    // appup, where a binary is a version regex). Reject it explicitly before
    // delegating; callers turn the `None` into `MalformedVersion`.
    if matches!(term, Term::Binary(_)) {
        return None;
    }
    erly_etf::decode_string(term).ok().map(Version)
}

// ---------------------------------------------------------------------------
// Script list
// ---------------------------------------------------------------------------

fn parse_script_list(term: Term, side: VersionSide) -> Result<Vec<VersionedScript>, RelupError> {
    let entries = erly_etf::into_list(term).map_err(|_| {
        let detail = match side {
            VersionSide::Up => ToplevelDetail::UpgradesNotList,
            VersionSide::Down => ToplevelDetail::DowngradesNotList,
        };
        RelupError::MalformedToplevel { detail }
    })?;

    entries
        .into_iter()
        .map(|entry| parse_script_entry(entry, side))
        .collect()
}

fn parse_script_entry(term: Term, side: VersionSide) -> Result<VersionedScript, RelupError> {
    let mut tuple = erly_etf::into_tuple(term, 3)
        .map_err(|got| RelupError::MalformedScriptEntry {
            side,
            detail: match got {
                erly_etf::TermDescription::Tuple(arity) => format!(
                    "entry must be a 3-tuple {{Vsn, Descr, Instructions}}, got {arity}-tuple"
                ),
                _ => "each entry must be a 3-tuple {Vsn, Descr, Instructions}".to_string(),
            },
        })?
        .into_iter();
    let vsn_term = take_next(&mut tuple);
    // Position 1 is `Descr` -- opaque, carried through unchanged, which is
    // why the entry is consumed rather than borrowed.
    let descr = take_next(&mut tuple);
    let instructions_term = take_next(&mut tuple);

    // Version at position 0 must be a string (not a binary).
    let from_or_to = match &vsn_term {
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

    // Position 2 is the instruction list.
    let instructions =
        erly_etf::into_list(instructions_term).map_err(|_| RelupError::MalformedScriptEntry {
            side,
            detail: "instruction list must be a proper list".to_string(),
        })?;
    let instructions = instructions
        .into_iter()
        .map(parse_instruction)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(VersionedScript {
        from_or_to,
        descr,
        instructions,
    })
}

// ---------------------------------------------------------------------------
// Instruction dispatch
// ---------------------------------------------------------------------------

fn parse_instruction(mut term: Term) -> Result<LowLevelInstruction, RelupError> {
    // Multi-way dispatch where only the non-empty-tuple arm consumes, so
    // no single `erly_etf::into_*` helper covers it: take the tuple's
    // elements in place and leave the other arms their borrow.
    let elems = match &mut term {
        // Bare atoms
        Term::Atom(a) => return parse_bare_atom_instruction(a),
        // Tuples: dispatch on tag
        Term::Tuple(elems) if !elems.is_empty() => std::mem::take(elems),
        Term::Tuple(_) => {
            return Err(RelupError::EtfShapeMismatch {
                expected: "non-empty tuple instruction",
                found: "empty tuple",
            });
        }
        other => {
            return Err(RelupError::EtfShapeMismatch {
                expected: "instruction (atom or tuple)",
                found: term_type_name(other),
            });
        }
    };

    let tag = as_atom(&elems[0]).ok_or_else(|| RelupError::EtfShapeMismatch {
        expected: "atom tag at tuple position 0",
        found: term_type_name(&elems[0]),
    })?;
    dispatch_tuple_instruction(tag.as_str(), elems)
}

fn parse_bare_atom_instruction(atom: &Atom) -> Result<LowLevelInstruction, RelupError> {
    match atom.as_str() {
        "restart" | "reboot" => Err(RelupError::UnsupportedInScript {
            tag: atom.as_str().to_string(),
            reason: "tag is accepted by systools_rc:check_op/1 but cannot appear in a relup \
                     script per release_handler_1:eval/2. Use restart_emulator or \
                     restart_new_emulator for script-level emulator restarts",
        }),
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

/// Dispatch on the instruction tag.
///
/// The per-instruction parsers take the element vector by value when the
/// instruction carries an arbitrary user term through into the typed value
/// (`code_change` extras, `sync_nodes`, `apply`) and by reference when
/// everything it keeps is an `Atom` or an enum. A function that only reads
/// should not demand ownership.
fn dispatch_tuple_instruction(
    tag: &str,
    elems: Vec<Term>,
) -> Result<LowLevelInstruction, RelupError> {
    if is_high_level_tag(tag) {
        return Err(RelupError::HighLevelInstructionInRelup {
            tag: tag.to_string(),
        });
    }
    match tag {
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
            expected_arities: &[2],
            actual_arity: elems.len(),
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
            expected_arities: &[2],
            actual_arity: elems.len(),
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
            expected_arities: &[2],
            actual_arity: elems.len(),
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
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let modules = parse_atom_list(&elems[1], "purge", "modules")?;
    Ok(LowLevelInstruction::Purge(modules))
}

fn parse_resume(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "resume".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let modules = parse_atom_list(&elems[1], "resume", "modules")?;
    Ok(LowLevelInstruction::Resume(modules))
}

fn parse_stop(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "stop".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    let modules = parse_atom_list(&elems[1], "stop", "modules")?;
    Ok(LowLevelInstruction::Stop(modules))
}

fn parse_start(elems: &[Term]) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "start".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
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

fn parse_code_change(elems: Vec<Term>) -> Result<LowLevelInstruction, RelupError> {
    let arity = elems.len();
    if arity != 2 && arity != 3 {
        return Err(RelupError::UnsupportedInstructionShape {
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
    Ok(LowLevelInstruction::CodeChange { mode, targets })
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

/// Parse the `[{Mod, Extra}]` target list.
///
/// Consumes the term: each `Extra` is an arbitrary user term passed
/// straight to the module's `code_change/3`, and is moved into the result.
fn parse_code_change_targets(term: Term) -> Result<Vec<(Atom, Term)>, RelupError> {
    let elements = erly_etf::into_list(term).map_err(|_| RelupError::BadInstructionField {
        tag: "code_change",
        field: "targets",
        detail: "expected proper list".to_string(),
    })?;
    elements
        .into_iter()
        .map(|entry| {
            let mut inner = erly_etf::into_tuple(entry, 2)
                .map_err(|got| RelupError::BadInstructionField {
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
            let module = as_atom(&module_term).ok_or_else(|| RelupError::BadInstructionField {
                tag: "code_change",
                field: "module",
                detail: format!("expected atom, found {:?}", term_type_name(&module_term)),
            })?;
            Ok((module, extra))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// sync_nodes
// ---------------------------------------------------------------------------

fn parse_sync_nodes(elems: Vec<Term>) -> Result<LowLevelInstruction, RelupError> {
    if elems.len() != 3 {
        return Err(RelupError::UnsupportedInstructionShape {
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
    Ok(LowLevelInstruction::SyncNodes { id, nodes })
}

fn parse_sync_nodes_source(mut term: Term) -> Result<SyncNodesSource, RelupError> {
    if is_proper_list(&term) {
        let nodes = parse_atom_list(&term, "sync_nodes", "nodes")?;
        return Ok(SyncNodesSource::Explicit(nodes));
    }
    // Only the `{M, F, A}` arm consumes, so take its elements in place
    // rather than routing the whole term through `into_tuple`.
    let inner = match &mut term {
        Term::Tuple(inner) if inner.len() == 3 => std::mem::take(inner),
        other => {
            return Err(RelupError::BadInstructionField {
                tag: "sync_nodes",
                field: "nodes",
                detail: format!(
                    "expected [Node] or {{M, F, A}}, found {:?}",
                    term_type_name(other)
                ),
            });
        }
    };
    let mut inner = inner.into_iter();
    let module_term = take_next(&mut inner);
    let function_term = take_next(&mut inner);
    let args_term = take_next(&mut inner);

    let module = as_atom(&module_term).ok_or_else(|| RelupError::BadInstructionField {
        tag: "sync_nodes",
        field: "mfa_module",
        detail: format!("expected atom, found {:?}", term_type_name(&module_term)),
    })?;
    let function = as_atom(&function_term).ok_or_else(|| RelupError::BadInstructionField {
        tag: "sync_nodes",
        field: "mfa_function",
        detail: format!("expected atom, found {:?}", term_type_name(&function_term)),
    })?;
    let args = erly_etf::into_list(args_term).map_err(|_| RelupError::BadInstructionField {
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

fn parse_apply(elems: Vec<Term>) -> Result<LowLevelInstruction, RelupError> {
    // {apply, {M, F, A}}
    if elems.len() != 2 {
        return Err(RelupError::UnsupportedInstructionShape {
            tag: "apply".to_string(),
            expected_arities: &[2],
            actual_arity: elems.len(),
        });
    }
    // `A` is an arbitrary argument list, moved out rather than copied.
    let mfa_term = take_next(&mut elems.into_iter().skip(1));
    let mut inner = erly_etf::into_tuple(mfa_term, 3)
        .map_err(|got| RelupError::BadInstructionField {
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

    let module = as_atom(&module_term).ok_or_else(|| RelupError::BadInstructionField {
        tag: "apply",
        field: "module",
        detail: format!("expected atom, found {:?}", term_type_name(&module_term)),
    })?;
    let function = as_atom(&function_term).ok_or_else(|| RelupError::BadInstructionField {
        tag: "apply",
        field: "function",
        detail: format!("expected atom, found {:?}", term_type_name(&function_term)),
    })?;
    let args = erly_etf::into_list(args_term).map_err(|_| RelupError::BadInstructionField {
        tag: "apply",
        field: "args",
        detail: "expected proper list".to_string(),
    })?;
    Ok(LowLevelInstruction::Apply {
        module,
        function,
        args,
    })
}

// ---------------------------------------------------------------------------
// Sub-type parsers (PurgeKind, SuspendTimeout)
// Mirrors crate::appup::parse::parse_purge_kind, parse_suspend_timeout.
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
                "expected `default`, `infinity`, or integer > 0; found {:?}",
                term_type_name(other)
            ),
        }),
    }
}

// ---------------------------------------------------------------------------
// Term shape helpers
// Mirrors crate::appup::parse::{as_tuple, as_atom, is_proper_list, ...}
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
    }
}
