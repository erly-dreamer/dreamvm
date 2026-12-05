//! `from_term` and `parse_bytes` entry points.
//!
//! Converts an `erly_etf::Term` (the `{script, {Name, Vsn}, Instructions}`
//! 3-tuple written by `systools_make:generate_script/4` via `term_to_binary/1`)
//! into a typed [`BootScript`].

use erly_etf::{Term, describe_term};
use erly_symbols::Atom;

use super::error::BootScriptError;
use super::types::{ApplyMfa, BootScript, Instruction};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Decode an `erly_etf::Term` into a typed [`BootScript`].
///
/// The input must be the top-level term from a `.boot` file:
/// `{script, {Name, Vsn}, Instructions}` as produced by
/// `systools_make:generate_script/4` via `term_to_binary/1`.
pub fn from_term(mut term: Term) -> Result<BootScript, BootScriptError> {
    // Top-level must be a 3-tuple.
    let elems = match &mut term {
        Term::Tuple(elems) if elems.len() == 3 => std::mem::take(elems),
        other => {
            return Err(BootScriptError::NotScriptTuple {
                got: describe_term(other),
            });
        }
    };

    let mut it = elems.into_iter();
    let tag = it.next().unwrap();
    let id_term = it.next().unwrap();
    let insts_term = it.next().unwrap();

    // First element: atom `script`.
    match &tag {
        Term::Atom(a) if a.as_str() == "script" => {}
        other => {
            return Err(BootScriptError::NotScriptTuple {
                got: describe_term(other),
            });
        }
    }

    // Second element: `{Name, Vsn}` 2-tuple of strings.
    let (name, vsn) = decode_identifier(id_term)?;

    // Third element: proper list of instructions.
    let inst_items = erly_etf::into_list(insts_term)
        .map_err(|got| BootScriptError::InstructionsNotList { got })?;

    let instructions = inst_items
        .into_iter()
        .map(decode_instruction)
        .collect::<Result<Vec<Instruction>, BootScriptError>>()?;

    Ok(BootScript {
        name,
        vsn,
        instructions,
    })
}

/// Decode raw `.boot` bytes into a typed [`BootScript`].
///
/// Composes [`erly_etf::decode_with_prefix`] with [`from_term`].
/// ETF decode failures surface as [`BootScriptError::DecodeBytes`];
/// structural errors surface as the other variants.
pub fn parse_bytes(bytes: &[u8]) -> Result<BootScript, BootScriptError> {
    let term = erly_etf::decode_with_prefix(bytes).map_err(BootScriptError::DecodeBytes)?;
    from_term(term)
}

// ---------------------------------------------------------------------------
// Identifier decoder
// ---------------------------------------------------------------------------

fn decode_identifier(mut term: Term) -> Result<(String, String), BootScriptError> {
    let elems = match &mut term {
        Term::Tuple(elems) if elems.len() == 2 => std::mem::take(elems),
        _ => {
            return Err(BootScriptError::BadIdentifier {
                detail: "expected a 2-tuple {Name, Vsn}",
                got: erly_etf::describe_term(&term),
            });
        }
    };

    let mut it = elems.into_iter();
    let name_term = it.next().unwrap();
    let vsn_term = it.next().unwrap();

    let name =
        erly_etf::decode_string(&name_term).map_err(|got| BootScriptError::BadIdentifier {
            detail: "Name slot is not a string (expected list-of-codepoints or binary)",
            got,
        })?;

    let vsn = erly_etf::decode_string(&vsn_term).map_err(|got| BootScriptError::BadIdentifier {
        detail: "Vsn slot is not a string (expected list-of-codepoints or binary)",
        got,
    })?;

    Ok((name, vsn))
}

// ---------------------------------------------------------------------------
// Instruction decoder
// ---------------------------------------------------------------------------

fn decode_instruction(mut term: Term) -> Result<Instruction, BootScriptError> {
    // Every instruction is a tagged tuple `{Tag, ...}` except
    // `{kernel_load_completed}` which is a 1-tuple.
    let elems = match &mut term {
        Term::Tuple(elems) if !elems.is_empty() => std::mem::take(elems),
        other => {
            return Err(BootScriptError::InstructionShape {
                tag: "<instruction>",
                field: "instruction",
                got: describe_term(other),
            });
        }
    };

    let tag_atom = match &elems[0] {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(BootScriptError::InstructionShape {
                tag: "<instruction>",
                field: "tag",
                got: describe_term(other),
            });
        }
    };

    match tag_atom.as_str() {
        "preLoaded" => decode_pre_loaded(elems),
        "progress" => decode_progress(elems),
        "path" => decode_path(elems),
        "primLoad" => decode_prim_load(elems),
        "kernel_load_completed" => decode_kernel_load_completed(elems),
        "kernelProcess" => decode_kernel_process(elems),
        "apply" => decode_apply(elems),
        _ => Err(BootScriptError::UnknownInstruction { tag: tag_atom }),
    }
}

fn decode_pre_loaded(elems: Vec<Term>) -> Result<Instruction, BootScriptError> {
    if elems.len() != 2 {
        return Err(BootScriptError::InstructionShape {
            tag: "preLoaded",
            field: "payload",
            got: describe_term(&Term::Tuple(elems)),
        });
    }
    let mods = decode_atom_list(elems.into_iter().nth(1).unwrap(), "preLoaded")?;
    Ok(Instruction::PreLoaded(mods))
}

fn decode_progress(elems: Vec<Term>) -> Result<Instruction, BootScriptError> {
    if elems.len() != 2 {
        return Err(BootScriptError::InstructionShape {
            tag: "progress",
            field: "payload",
            got: describe_term(&Term::Tuple(elems)),
        });
    }
    // `Info` in `{progress, Info}` is untyped in OTP's grammar --
    // `init:get_status/0` types `ProvidedStatus` as `term()`.
    let info = elems.into_iter().nth(1).unwrap();
    Ok(Instruction::Progress(info))
}

fn decode_path(elems: Vec<Term>) -> Result<Instruction, BootScriptError> {
    if elems.len() != 2 {
        return Err(BootScriptError::InstructionShape {
            tag: "path",
            field: "payload",
            got: describe_term(&Term::Tuple(elems)),
        });
    }
    let payload = elems.into_iter().nth(1).unwrap();
    let items = erly_etf::into_list(payload).map_err(|got| BootScriptError::InstructionShape {
        tag: "path",
        field: "payload",
        got,
    })?;

    let paths = items
        .into_iter()
        .map(|item| match &item {
            // OTP's `init:fix_path/2` accepts atom path entries and
            // converts them with `atom_to_list/1` (erts `init.erl`),
            // so a boot producer may hand us an atom where a string is
            // conventional. Normalize to the string form at this
            // boundary, exactly as OTP does.
            Term::Atom(a) => Ok(a.as_str().to_owned()),
            other => {
                erly_etf::decode_string(other).map_err(|got| BootScriptError::InstructionShape {
                    tag: "path",
                    field: "entry",
                    got,
                })
            }
        })
        .collect::<Result<Vec<String>, BootScriptError>>()?;

    Ok(Instruction::Path(paths))
}

fn decode_prim_load(elems: Vec<Term>) -> Result<Instruction, BootScriptError> {
    if elems.len() != 2 {
        return Err(BootScriptError::InstructionShape {
            tag: "primLoad",
            field: "payload",
            got: describe_term(&Term::Tuple(elems)),
        });
    }
    let mods = decode_atom_list(elems.into_iter().nth(1).unwrap(), "primLoad")?;
    Ok(Instruction::PrimLoad(mods))
}

fn decode_kernel_load_completed(elems: Vec<Term>) -> Result<Instruction, BootScriptError> {
    if elems.len() != 1 {
        return Err(BootScriptError::InstructionShape {
            tag: "kernel_load_completed",
            field: "payload",
            got: describe_term(&Term::Tuple(elems)),
        });
    }
    Ok(Instruction::KernelLoadCompleted)
}

fn decode_kernel_process(elems: Vec<Term>) -> Result<Instruction, BootScriptError> {
    // Shape: `{kernelProcess, Server, {Mod, Fun, Args}}`
    if elems.len() != 3 {
        return Err(BootScriptError::InstructionShape {
            tag: "kernelProcess",
            field: "payload",
            got: describe_term(&Term::Tuple(elems)),
        });
    }
    let mut it = elems.into_iter().skip(1);
    let server_term = it.next().unwrap();
    let mfa_term = it.next().unwrap();

    let server = match &server_term {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(BootScriptError::InstructionShape {
                tag: "kernelProcess",
                field: "server",
                got: describe_term(other),
            });
        }
    };

    let mfa = decode_mfa(mfa_term, "kernelProcess")?;

    Ok(Instruction::KernelProcess { server, mfa })
}

fn decode_apply(elems: Vec<Term>) -> Result<Instruction, BootScriptError> {
    // Shape: `{apply, {Mod, Fun, Args}}`
    if elems.len() != 2 {
        return Err(BootScriptError::InstructionShape {
            tag: "apply",
            field: "payload",
            got: describe_term(&Term::Tuple(elems)),
        });
    }
    let mfa_term = elems.into_iter().nth(1).unwrap();
    let mfa = decode_mfa(mfa_term, "apply")?;
    Ok(Instruction::Apply(mfa))
}

// ---------------------------------------------------------------------------
// MFA decoder
// ---------------------------------------------------------------------------

fn decode_mfa(mut term: Term, ctx: &'static str) -> Result<ApplyMfa, BootScriptError> {
    let elems = match &mut term {
        Term::Tuple(elems) if elems.len() == 3 => std::mem::take(elems),
        other => {
            return Err(BootScriptError::InstructionShape {
                tag: ctx,
                field: "mfa",
                got: describe_term(other),
            });
        }
    };

    let mut it = elems.into_iter();
    let m_term = it.next().unwrap();
    let f_term = it.next().unwrap();
    let a_term = it.next().unwrap();

    let module = match &m_term {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(BootScriptError::InstructionShape {
                tag: ctx,
                field: "mfa module",
                got: describe_term(other),
            });
        }
    };

    let function = match &f_term {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(BootScriptError::InstructionShape {
                tag: ctx,
                field: "mfa function",
                got: describe_term(other),
            });
        }
    };

    let args = erly_etf::into_list(a_term).map_err(|got| BootScriptError::InstructionShape {
        tag: ctx,
        field: "mfa args",
        got,
    })?;

    Ok(ApplyMfa {
        module,
        function,
        args,
    })
}

// ---------------------------------------------------------------------------
// Atom-list decoder
// ---------------------------------------------------------------------------

fn decode_atom_list(term: Term, ctx: &'static str) -> Result<Vec<Atom>, BootScriptError> {
    let items = erly_etf::into_list(term).map_err(|got| BootScriptError::InstructionShape {
        tag: ctx,
        field: "payload",
        got,
    })?;

    items
        .into_iter()
        .map(|item| match &item {
            Term::Atom(a) => Ok(a.clone()),
            other => Err(BootScriptError::InstructionShape {
                tag: ctx,
                field: "entry",
                got: describe_term(other),
            }),
        })
        .collect()
}
