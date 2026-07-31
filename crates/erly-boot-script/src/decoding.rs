//! `from_term` and `parse_bytes` entry points.
//!
//! Converts an `erly_etf::Term` (the `{script, {Name, Vsn}, Instructions}`
//! 3-tuple written by `systools_make:generate_script/4` via `term_to_binary/1`)
//! into a typed [`BootScript`].

use erly_etf::{Term, describe_term};
use erly_symbols::Atom;

use crate::error::BootScriptError;
use crate::types::{ApplyMfa, BootScript, Instruction};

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
    let inst_items =
        as_proper_list(insts_term).map_err(|got| BootScriptError::InstructionsNotList { got })?;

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

    let name = extract_string(&name_term).ok_or_else(|| BootScriptError::BadIdentifier {
        detail: "Name slot is not a string (expected list-of-codepoints or binary)",
        got: erly_etf::describe_term(&name_term),
    })?;

    let vsn = extract_string(&vsn_term).ok_or_else(|| BootScriptError::BadIdentifier {
        detail: "Vsn slot is not a string (expected list-of-codepoints or binary)",
        got: erly_etf::describe_term(&vsn_term),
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
                got: describe_term(other),
            });
        }
    };

    let tag_atom = match &elems[0] {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(BootScriptError::InstructionShape {
                tag: "<instruction>",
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
            got: describe_term(&Term::Tuple(elems)),
        });
    }
    let payload = elems.into_iter().nth(1).unwrap();
    let items = as_proper_list(payload)
        .map_err(|got| BootScriptError::InstructionShape { tag: "path", got })?;

    let paths = items
        .into_iter()
        .map(|item| {
            extract_string(&item).ok_or_else(|| BootScriptError::InstructionShape {
                tag: "path",
                got: describe_term(&item),
            })
        })
        .collect::<Result<Vec<String>, BootScriptError>>()?;

    Ok(Instruction::Path(paths))
}

fn decode_prim_load(elems: Vec<Term>) -> Result<Instruction, BootScriptError> {
    if elems.len() != 2 {
        return Err(BootScriptError::InstructionShape {
            tag: "primLoad",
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
                got: describe_term(other),
            });
        }
    };

    let function = match &f_term {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(BootScriptError::InstructionShape {
                tag: ctx,
                got: describe_term(other),
            });
        }
    };

    let args = as_proper_list(a_term)
        .map_err(|got| BootScriptError::InstructionShape { tag: ctx, got })?;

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
    let items =
        as_proper_list(term).map_err(|got| BootScriptError::InstructionShape { tag: ctx, got })?;

    items
        .into_iter()
        .map(|item| match &item {
            Term::Atom(a) => Ok(a.clone()),
            other => Err(BootScriptError::InstructionShape {
                tag: ctx,
                got: describe_term(other),
            }),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------

/// Consume a `Term` as a proper list, returning the elements.
///
/// Returns `Err(TermDescription)` for improper lists and non-list terms.
pub(crate) fn as_proper_list(mut term: Term) -> Result<Vec<Term>, erly_etf::TermDescription> {
    if let Term::List { tail, .. } = &term
        && !matches!(tail.as_ref(), Term::Nil)
    {
        return Err(describe_term(&term));
    }

    match &mut term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, .. } => Ok(std::mem::take(elements)),
        other => Err(describe_term(other)),
    }
}

/// Decode an Erlang string from a `Term`.
///
/// OTP's ETF decoder normalises `STRING_EXT` (tag 107) to a
/// `LIST_EXT` of `SmallInteger` byte values (see `erly-etf`'s
/// `Term::List` doc comment). So "string" extraction must handle:
///
/// - `Term::Nil`: the empty string.
/// - `Term::List { elements, tail: Nil }` where each element is
///   `SmallInteger(b)` (ASCII byte) or `Integer(cp)` (Unicode codepoint).
/// - `Term::Binary(bytes)`: UTF-8 encoded binary; `systools` does not
///   emit binaries for name/vsn slots but the shape is accepted for
///   robustness.
///
/// Codepoints that are not valid Unicode scalar values (> U+10FFFF or
/// surrogate range U+D800..=U+DFFF) return `None`.
pub(crate) fn extract_string(term: &Term) -> Option<String> {
    match term {
        Term::Nil => Some(String::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            elements
                .iter()
                .map(|e| match e {
                    Term::SmallInteger(b) => char::from_u32(u32::from(*b)),
                    Term::Integer(i) if *i >= 0 => char::from_u32(*i as u32),
                    _ => None,
                })
                .collect()
        }
        Term::Binary(bytes) => std::str::from_utf8(bytes).ok().map(str::to_owned),
        _ => None,
    }
}
