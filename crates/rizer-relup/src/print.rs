//! Pretty-printer for `.relup` values.
//!
//! Emits source-level Erlang -- the same shape OTP's `file:consult/1`
//! would parse back. Mirrors `rizer-appup`'s print.rs structure.
//!
//! For `code_change`, emits the shortest equivalent form: the 2-tuple form
//! (mode omitted) when mode is the default `up`, the 3-tuple form otherwise.
//!
//! Contract: structural equivalence after re-parse, not byte-for-byte
//! equality with any hypothetical OTP printer.

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::types::{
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
pub fn print_relup(relup: &Relup) -> String {
    let mut out = String::new();
    out.push('{');
    push_version_string(&mut out, &relup.current_vsn.0);
    out.push_str(",\n [");
    push_script_list(&mut out, &relup.upgrades);
    out.push_str("],\n [");
    push_script_list(&mut out, &relup.downgrades);
    out.push_str("]}.");
    out
}

/// Pretty-print a single [`LowLevelInstruction`] as a source-level Erlang term.
pub fn print_low_level_instruction(instr: &LowLevelInstruction) -> String {
    let mut out = String::new();
    push_instruction(&mut out, instr);
    out
}

// ---------------------------------------------------------------------------
// Script lists
// ---------------------------------------------------------------------------

fn push_script_list(out: &mut String, list: &[VersionedScript]) {
    let mut first = true;
    for entry in list {
        if !first {
            out.push_str(",\n  ");
        }
        first = false;
        push_script_entry(out, entry);
    }
}

fn push_script_entry(out: &mut String, entry: &VersionedScript) {
    out.push('{');
    push_version_string(out, &entry.from_or_to.0);
    out.push_str(", ");
    push_term(out, &entry.descr);
    out.push_str(", [");
    let mut first = true;
    for instr in &entry.instructions {
        if !first {
            out.push_str(",\n    ");
        }
        first = false;
        push_instruction(out, instr);
    }
    out.push_str("]}");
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

fn push_instruction(out: &mut String, instr: &LowLevelInstruction) {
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
        LowLevelInstruction::CodeChange { mode, targets } => push_code_change(out, *mode, targets),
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
        LowLevelInstruction::SyncNodes { id, nodes } => push_sync_nodes(out, id, nodes),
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
            push_term_list_inner(out, args);
            out.push_str("]}}");
        }
        LowLevelInstruction::RestartNewEmulator => out.push_str("restart_new_emulator"),
        LowLevelInstruction::RestartEmulator => out.push_str("restart_emulator"),
    }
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

fn push_code_change(out: &mut String, mode: CodeChangeMode, targets: &[(Atom, Term)]) {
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
        push_term(out, extra);
        out.push('}');
    }
    out.push_str("]}");
}

// ---------------------------------------------------------------------------
// sync_nodes
// ---------------------------------------------------------------------------

fn push_sync_nodes(out: &mut String, id: &Term, nodes: &SyncNodesSource) {
    out.push_str("{sync_nodes, ");
    push_term(out, id);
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
            push_term_list_inner(out, args);
            out.push_str("]}");
        }
    }
    out.push('}');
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
        SuspendTimeout::Millis(ms) => out.push_str(&ms.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Atom printing
// ---------------------------------------------------------------------------

fn push_atom(out: &mut String, atom: &Atom) {
    let s = atom.as_str();
    if s.is_empty() || !is_bare_atom(s) {
        out.push('\'');
        for c in s.chars() {
            match c {
                '\'' => out.push_str("\\'"),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                other => out.push(other),
            }
        }
        out.push('\'');
    } else {
        out.push_str(s);
    }
}

fn is_bare_atom(s: &str) -> bool {
    if is_reserved(s) {
        return false;
    }
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@')
}

fn is_reserved(s: &str) -> bool {
    matches!(
        s,
        "after"
            | "and"
            | "andalso"
            | "band"
            | "begin"
            | "bnot"
            | "bor"
            | "bsl"
            | "bsr"
            | "bxor"
            | "case"
            | "catch"
            | "cond"
            | "div"
            | "end"
            | "fun"
            | "if"
            | "let"
            | "maybe"
            | "not"
            | "of"
            | "or"
            | "orelse"
            | "receive"
            | "rem"
            | "try"
            | "when"
    )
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

fn push_term_list_inner(out: &mut String, terms: &[Term]) {
    let mut first = true;
    for term in terms {
        if !first {
            out.push_str(", ");
        }
        first = false;
        push_term(out, term);
    }
}

// ---------------------------------------------------------------------------
// Generic Term printer (for `Descr`, `Extra` values, Apply args)
//
// Covers the shapes that realistically appear in relup terms.
// Mirrors rizer_appup::print::push_term.
// ---------------------------------------------------------------------------

fn push_term(out: &mut String, term: &Term) {
    match term {
        Term::Atom(a) => push_atom(out, a),
        Term::SmallInteger(n) => out.push_str(&n.to_string()),
        Term::Integer(n) => out.push_str(&n.to_string()),
        Term::BigInt(big) => {
            use rizer_etf::Sign;
            if big.sign == Sign::Negative {
                out.push('-');
            }
            let mut val: u128 = 0;
            for (i, &b) in big.digits.iter().enumerate() {
                val |= (b as u128) << (8 * i);
            }
            out.push_str(&val.to_string());
        }
        Term::Float(f) => out.push_str(&f.value().to_string()),
        Term::Nil => out.push_str("[]"),
        Term::List { elements, tail } => {
            out.push('[');
            let mut first = true;
            for elem in elements {
                if !first {
                    out.push_str(", ");
                }
                first = false;
                push_term(out, elem);
            }
            if !matches!(tail.as_ref(), Term::Nil) {
                out.push_str(" | ");
                push_term(out, tail);
            }
            out.push(']');
        }
        Term::Tuple(elems) => {
            out.push('{');
            let mut first = true;
            for elem in elems {
                if !first {
                    out.push_str(", ");
                }
                first = false;
                push_term(out, elem);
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
                    other => out.push_str(&format!("\\x{other:02X}")),
                }
            }
            out.push_str("\">>");
        }
        other => {
            out.push_str("<non-printable:");
            out.push_str(crate::parse::term_type_name(other));
            out.push('>');
        }
    }
}
