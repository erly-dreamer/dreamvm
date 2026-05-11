//! `to_term` and `encode_bytes` entry points.
//!
//! Converts a typed [`BootScript`] back into the canonical ETF term shape
//! `{script, {Name, Vsn}, Instructions}` and optionally serialises it to
//! bytes via `rizer_etf::encode_with_prefix`.
//!
//! Encoding is total: every valid [`BootScript`] produces a well-formed
//! output. The produced term is semantically equivalent to what
//! `systools_make:generate_script/4` emits; byte-level identity is not
//! guaranteed (ETF has multiple valid encodings for the same logical term).

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::types::{BootScript, Instruction, Mfa};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a [`BootScript`] as an `rizer_etf::Term`.
///
/// Produces the canonical `{script, {Name, Vsn}, Instructions}` 3-tuple.
/// The result is a valid input to `rizer_etf::encode_with_prefix`.
pub fn to_term(script: &BootScript) -> Term {
    let script_atom = atom("script");

    let id_tuple = Term::Tuple(vec![
        encode_string(&script.name),
        encode_string(&script.vsn),
    ]);

    let instructions: Vec<Term> = script.instructions.iter().map(encode_instruction).collect();
    let insts_list = list_from(instructions);

    Term::Tuple(vec![script_atom, id_tuple, insts_list])
}

/// Encode a [`BootScript`] as raw `.boot` bytes.
///
/// Equivalent to `rizer_etf::encode_with_prefix(&to_term(script))`.
pub fn encode_bytes(script: &BootScript) -> Vec<u8> {
    rizer_etf::encode_with_prefix(&to_term(script))
}

// ---------------------------------------------------------------------------
// Instruction encoder
// ---------------------------------------------------------------------------

fn encode_instruction(inst: &Instruction) -> Term {
    match inst {
        Instruction::PreLoaded(mods) => Term::Tuple(vec![atom("preLoaded"), atom_list(mods)]),
        Instruction::Progress(info) => {
            Term::Tuple(vec![atom("progress"), Term::Atom(info.clone())])
        }
        Instruction::Path(paths) => {
            let path_terms: Vec<Term> = paths.iter().map(|p| encode_string(p)).collect();
            Term::Tuple(vec![atom("path"), list_from(path_terms)])
        }
        Instruction::PrimLoad(mods) => Term::Tuple(vec![atom("primLoad"), atom_list(mods)]),
        Instruction::KernelLoadCompleted => Term::Tuple(vec![atom("kernel_load_completed")]),
        Instruction::KernelProcess { server, mfa } => Term::Tuple(vec![
            atom("kernelProcess"),
            Term::Atom(server.clone()),
            encode_mfa(mfa),
        ]),
        Instruction::Apply(mfa) => Term::Tuple(vec![atom("apply"), encode_mfa(mfa)]),
    }
}

fn encode_mfa(mfa: &Mfa) -> Term {
    Term::Tuple(vec![
        Term::Atom(mfa.module.clone()),
        Term::Atom(mfa.function.clone()),
        list_from(mfa.args.clone()),
    ])
}

// ---------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------

/// Encode a Rust `String` as an Erlang string term.
///
/// Produces a `Term::List` of `SmallInteger` / `Integer` codepoints,
/// which `extract_string` in the decoder will accept back. The empty
/// string produces `Term::Nil`.
///
/// This encoding matches what `rizer-etf`'s decoder produces for
/// `STRING_EXT` (list of SmallInteger bytes for ASCII) and for
/// `LIST_EXT` of integer codepoints for non-ASCII. The round-trip
/// property `parse_bytes(encode_bytes(s)) == Ok(s)` holds because
/// the decoder accepts both `SmallInteger` and `Integer` codepoints.
pub(crate) fn encode_string(s: &str) -> Term {
    if s.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = s
        .chars()
        .map(|c| {
            let cp = c as u32;
            if cp <= 255 {
                Term::SmallInteger(cp as u8)
            } else {
                Term::Integer(cp as i32)
            }
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("hardcoded atom names are valid"))
}

fn atom_list(atoms: &[Atom]) -> Term {
    if atoms.is_empty() {
        return Term::Nil;
    }
    list_from(atoms.iter().map(|a| Term::Atom(a.clone())).collect())
}

fn list_from(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}
