//! Pretty-printer for `.relup` values.
//!
//! Emits source-level Erlang -- the same shape OTP's `file:consult/1`
//! would parse back. Mirrors `erly_release::appup`'s print.rs structure.
//!
//! For `code_change`, emits the shortest equivalent form: the 2-tuple form
//! (mode omitted) when mode is the default `up`, the 3-tuple form otherwise.
//!
//! Contract: structural equivalence after re-parse for terms composed of
//! atoms, integers, floats, lists, tuples, and binaries. Exotic `Term`
//! variants (Pid, Port, Reference, Map, BitBinary, Export, NewFun) have no
//! source-level Erlang literal form; attempting to print them surfaces a
//! [`super::PrintError`].

use erly_etf::Term;
use erly_symbols::Atom;

use super::error::PrintError;
use super::types::{
    CodeChangeMode, LoadLowInstruction, LowLevelInstruction, PurgeKind, Relup,
    RemoveLowInstruction, SuspendTarget, SuspendTimeout, SyncNodesSource, VersionedScript,
};

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Pretty-print a [`Relup`] as source-level Erlang.
///
/// The output is a single Erlang term
/// `{Vsn, [{UpFromVsn, Descr, Instructions}], [{DownToVsn, Descr, Instructions}]}`
/// terminated by a period, suitable for writing to a `.relup` file.
///
/// Returns [`PrintError`] if any [`Term`] field (such as `Descr` or a
/// `code_change` extra) contains a variant without a source-level Erlang
/// literal form (e.g. Pid, Port, Reference, Map, BitBinary, Export, NewFun).
pub fn print_relup(relup: &Relup) -> Result<String, PrintError> {
    let mut out = String::new();
    out.push('{');
    push_version_string(&mut out, &relup.current_vsn.0);
    out.push_str(",\n [");
    push_script_list(&mut out, &relup.upgrades)?;
    out.push_str("],\n [");
    push_script_list(&mut out, &relup.downgrades)?;
    out.push_str("]}.");
    Ok(out)
}

/// Pretty-print a single [`LowLevelInstruction`] as a source-level Erlang term.
///
/// Returns [`PrintError`] if any [`Term`] within the instruction (such as
/// a `code_change` extra or `sync_nodes` id) contains a variant without a
/// source-level Erlang literal form.
pub fn print_low_level_instruction(instr: &LowLevelInstruction) -> Result<String, PrintError> {
    let mut out = String::new();
    push_instruction(&mut out, instr)?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Script lists
// ---------------------------------------------------------------------------

fn push_script_list(out: &mut String, list: &[VersionedScript]) -> Result<(), PrintError> {
    let mut first = true;
    for entry in list {
        if !first {
            out.push_str(",\n  ");
        }
        first = false;
        push_script_entry(out, entry)?;
    }
    Ok(())
}

fn push_script_entry(out: &mut String, entry: &VersionedScript) -> Result<(), PrintError> {
    out.push('{');
    push_version_string(out, &entry.from_or_to.0);
    out.push_str(", ");
    push_term(out, &entry.descr)?;
    out.push_str(", [");
    let mut first = true;
    for instr in &entry.instructions {
        if !first {
            out.push_str(",\n    ");
        }
        first = false;
        push_instruction(out, instr)?;
    }
    out.push_str("]}");
    Ok(())
}

fn push_version_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
}

// ---------------------------------------------------------------------------
// Instructions
// ---------------------------------------------------------------------------

fn push_instruction(out: &mut String, instr: &LowLevelInstruction) -> Result<(), PrintError> {
    match instr {
        LowLevelInstruction::LoadObjectCode {
            application,
            vsn,
            modules,
        } => {
            out.push_str("{load_object_code, {");
            push_atom(out, application);
            out.push_str(", ");
            push_version_string(out, &vsn.0);
            out.push_str(", [");
            push_atom_list_inner(out, modules);
            out.push_str("]}}");
        }
        LowLevelInstruction::PointOfNoReturn => out.push_str("point_of_no_return"),
        LowLevelInstruction::Load(l) => push_load_low(out, l),
        LowLevelInstruction::Remove(r) => push_remove_low(out, r),
        LowLevelInstruction::Purge(mods) => {
            out.push_str("{purge, [");
            push_atom_list_inner(out, mods);
            out.push_str("]}");
        }
        LowLevelInstruction::Suspend(targets) => push_suspend(out, targets),
        LowLevelInstruction::Resume(mods) => {
            out.push_str("{resume, [");
            push_atom_list_inner(out, mods);
            out.push_str("]}");
        }
        LowLevelInstruction::CodeChange { mode, targets } => {
            push_code_change(out, *mode, targets)?;
        }
        LowLevelInstruction::Stop(mods) => {
            out.push_str("{stop, [");
            push_atom_list_inner(out, mods);
            out.push_str("]}");
        }
        LowLevelInstruction::Start(mods) => {
            out.push_str("{start, [");
            push_atom_list_inner(out, mods);
            out.push_str("]}");
        }
        LowLevelInstruction::SyncNodes { id, nodes } => push_sync_nodes(out, id, nodes)?,
        LowLevelInstruction::Apply {
            module,
            function,
            args,
        } => {
            out.push_str("{apply, {");
            push_atom(out, module);
            out.push_str(", ");
            push_atom(out, function);
            out.push_str(", [");
            push_term_list_inner(out, args)?;
            out.push_str("]}}");
        }
        LowLevelInstruction::RestartNewEmulator => out.push_str("restart_new_emulator"),
        LowLevelInstruction::RestartEmulator => out.push_str("restart_emulator"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Low-level load / remove
// ---------------------------------------------------------------------------

fn push_load_low(out: &mut String, l: &LoadLowInstruction) {
    out.push_str("{load, {");
    push_atom(out, &l.module);
    out.push_str(", ");
    push_purge_kind(out, l.pre_purge);
    out.push_str(", ");
    push_purge_kind(out, l.post_purge);
    out.push_str("}}");
}

fn push_remove_low(out: &mut String, r: &RemoveLowInstruction) {
    out.push_str("{remove, {");
    push_atom(out, &r.module);
    out.push_str(", ");
    push_purge_kind(out, r.pre_purge);
    out.push_str(", ");
    push_purge_kind(out, r.post_purge);
    out.push_str("}}");
}

// ---------------------------------------------------------------------------
// suspend
// ---------------------------------------------------------------------------

fn push_suspend(out: &mut String, targets: &[SuspendTarget]) {
    out.push_str("{suspend, [");
    let mut first = true;
    for target in targets {
        if !first {
            out.push_str(", ");
        }
        first = false;
        match target {
            SuspendTarget::Module(m) => push_atom(out, m),
            SuspendTarget::WithTimeout { module, timeout } => {
                out.push('{');
                push_atom(out, module);
                out.push_str(", ");
                push_suspend_timeout(out, timeout);
                out.push('}');
            }
        }
    }
    out.push_str("]}");
}

// ---------------------------------------------------------------------------
// code_change -- shortest-equivalent-form emission
// ---------------------------------------------------------------------------

fn push_code_change(
    out: &mut String,
    mode: CodeChangeMode,
    targets: &[(Atom, Term)],
) -> Result<(), PrintError> {
    if mode == CodeChangeMode::Up {
        // Shortest form: omit mode when it is the default `up`.
        out.push_str("{code_change, [");
    } else {
        out.push_str("{code_change, down, [");
    }
    let mut first = true;
    for (module, extra) in targets {
        if !first {
            out.push_str(", ");
        }
        first = false;
        out.push('{');
        push_atom(out, module);
        out.push_str(", ");
        push_term(out, extra)?;
        out.push('}');
    }
    out.push_str("]}");
    Ok(())
}

// ---------------------------------------------------------------------------
// sync_nodes
// ---------------------------------------------------------------------------

fn push_sync_nodes(out: &mut String, id: &Term, nodes: &SyncNodesSource) -> Result<(), PrintError> {
    out.push_str("{sync_nodes, ");
    push_term(out, id)?;
    out.push_str(", ");
    match nodes {
        SyncNodesSource::Explicit(list) => {
            out.push('[');
            push_atom_list_inner(out, list);
            out.push(']');
        }
        SyncNodesSource::Mfa {
            module,
            function,
            args,
        } => {
            out.push('{');
            push_atom(out, module);
            out.push_str(", ");
            push_atom(out, function);
            out.push_str(", [");
            push_term_list_inner(out, args)?;
            out.push_str("]}");
        }
    }
    out.push('}');
    Ok(())
}

// ---------------------------------------------------------------------------
// Sub-type printers
// ---------------------------------------------------------------------------

fn push_purge_kind(out: &mut String, kind: PurgeKind) {
    match kind {
        PurgeKind::BrutalPurge => out.push_str("brutal_purge"),
        PurgeKind::SoftPurge => out.push_str("soft_purge"),
    }
}

fn push_suspend_timeout(out: &mut String, t: &SuspendTimeout) {
    match t {
        SuspendTimeout::Default => out.push_str("default"),
        SuspendTimeout::Infinity => out.push_str("infinity"),
        SuspendTimeout::Millis(ms) => push_display(out, ms.get()),
    }
}

// ---------------------------------------------------------------------------
// Atom printing
// ---------------------------------------------------------------------------

/// Append an atom to `out`, quoting if necessary. Delegates to
/// `erly_symbols::push_atom_name`.
fn push_atom(out: &mut String, atom: &Atom) {
    erly_symbols::push_atom_name(out, atom.as_str());
}

// ---------------------------------------------------------------------------
// Atom list helpers
// ---------------------------------------------------------------------------

fn push_atom_list_inner(out: &mut String, atoms: &[Atom]) {
    let mut first = true;
    for atom in atoms {
        if !first {
            out.push_str(", ");
        }
        first = false;
        push_atom(out, atom);
    }
}

fn push_term_list_inner(out: &mut String, terms: &[Term]) -> Result<(), PrintError> {
    let mut first = true;
    for term in terms {
        if !first {
            out.push_str(", ");
        }
        first = false;
        push_term(out, term)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Generic Term printer (for `Descr`, `Extra` values, Apply args)
//
// Covers the shapes that realistically appear in relup terms.
// Mirrors crate::appup::print::push_term.
// ---------------------------------------------------------------------------

fn push_term(out: &mut String, term: &Term) -> Result<(), PrintError> {
    match term {
        Term::Atom(a) => push_atom(out, a),
        Term::SmallInteger(n) => push_display(out, n),
        Term::Integer(n) => push_display(out, n),
        Term::BigInt(big) => {
            use erly_etf::Sign;
            // `u128` holds 16 little-endian base-256 digits. Beyond that,
            // `(b as u128) << (8 * i)` for `i >= 16` wraps to zero in
            // release -- silently truncating the high-order digits.
            // Return Err rather than emit a wrong decimal value.
            if big.digits.len() > 16 {
                return Err(PrintError {
                    type_name: "bigint_overflow",
                });
            }
            let mut val: u128 = 0;
            for (i, &b) in big.digits.iter().enumerate() {
                val |= (b as u128) << (8 * i);
            }
            // A `BigInt` small enough to fit an `i32`, or carrying a
            // non-canonical trailing zero digit, re-parses as
            // `SmallInteger` / `Integer` or as a shorter digit vector --
            // either way a different `Term` than the one printed. OTP's
            // encoder never emits `SMALL_BIG_EXT` in that range, so such a
            // term came from our own construction; fail loud rather than
            // let the round trip silently narrow it.
            let reparses_as_small_or_integer = match big.sign {
                Sign::Positive => val <= i32::MAX as u128,
                Sign::Negative => val <= (i32::MAX as u128) + 1,
            };
            let has_noncanonical_digits = big.digits.last().copied() == Some(0);
            if reparses_as_small_or_integer || has_noncanonical_digits {
                return Err(PrintError {
                    type_name: "bigint_narrow",
                });
            }
            if big.sign == Sign::Negative {
                out.push('-');
            }
            push_display(out, val);
        }
        Term::Float(f) => erly_etf::push_float_literal(out, *f),
        Term::Nil => out.push_str("[]"),
        Term::List { elements, tail } => {
            // ETF allows LIST_EXT with zero elements and a non-nil tail.
            // Erlang syntax requires at least one element before `|`, so
            // `[ | foo]` is invalid. When the element list is empty and
            // the tail is non-nil, emit just the tail directly (an empty
            // list prepended to X is X).
            if elements.is_empty() && !matches!(tail.as_ref(), Term::Nil) {
                push_term(out, tail)?;
            } else {
                out.push('[');
                let mut first = true;
                for elem in elements {
                    if !first {
                        out.push_str(", ");
                    }
                    first = false;
                    push_term(out, elem)?;
                }
                if !matches!(tail.as_ref(), Term::Nil) {
                    out.push_str(" | ");
                    push_term(out, tail)?;
                }
                out.push(']');
            }
        }
        Term::Tuple(elems) => {
            out.push('{');
            let mut first = true;
            for elem in elems {
                if !first {
                    out.push_str(", ");
                }
                first = false;
                push_term(out, elem)?;
            }
            out.push('}');
        }
        Term::Binary(bytes) => {
            out.push_str("<<\"");
            for &byte in bytes {
                match byte {
                    b'"' => out.push_str("\\\""),
                    b'\\' => out.push_str("\\\\"),
                    b'\n' => out.push_str("\\n"),
                    b'\r' => out.push_str("\\r"),
                    b'\t' => out.push_str("\\t"),
                    32..=126 => out.push(byte as char),
                    other => push_display(out, format_args!("\\x{other:02X}")),
                }
            }
            out.push_str("\">>");
        }
        other => {
            return Err(PrintError {
                type_name: super::parse::term_type_name(other),
            });
        }
    }
    Ok(())
}

/// Append `value`'s `Display` rendering directly to `out`.
///
/// `out.push_str(&value.to_string())` would allocate a throwaway `String`
/// for every number; `write!` formats straight into the destination buffer.
/// Writing to a `String` cannot fail.
fn push_display(out: &mut String, value: impl std::fmt::Display) {
    use std::fmt::Write;
    write!(out, "{value}").expect("writing to a String is infallible");
}
