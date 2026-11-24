//! Pretty-printer for `.appup` values.
//!
//! Emits source-level Erlang in the same shape OTP's `file:consult/1`
//! would parse back. Uses the shortest equivalent form: an
//! `UpdateInstruction` with all defaults round-trips as `{update, foo}`,
//! not as the 8-tuple with all fields spelled out.
//!
//! Contract: structural equivalence after re-parse, not byte-for-byte
//! equality with any hypothetical OTP printer.

use erly_etf::Term;
use erly_symbols::Atom;

use super::types::{
    AddApplicationInstruction, AddModuleInstruction, ApplicationStartType, Change, CodeChangeMode,
    DeleteModuleInstruction, Instruction, LoadLowInstruction, LoadModuleInstruction, ModType,
    PurgeKind, RemoveLowInstruction, SuspendTarget, SuspendTimeout, SyncNodesSource,
    UpdateInstruction, VersionMatch, VersionRegex,
};
use super::{Appup, VersionedInstructions};

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Pretty-print an [`Appup`] as source-level Erlang.
///
/// The output is a single Erlang term `{Vsn, [{UpFromVsn, Instructions}],
/// [{DownToVsn, Instructions}]}` terminated by a period, suitable for
/// writing to a `.appup` file.
pub fn print_appup(appup: &Appup) -> String {
    let mut out = String::new();
    out.push('{');
    push_version_string(&mut out, &appup.current_vsn.0);
    out.push_str(",\n [");
    push_versioned_list(&mut out, &appup.upgrades);
    out.push_str("],\n [");
    push_versioned_list(&mut out, &appup.downgrades);
    out.push_str("]}.");
    out
}

/// Pretty-print a single [`Instruction`] as a source-level Erlang term.
pub fn print_instruction(instr: &Instruction) -> String {
    let mut out = String::new();
    push_instruction(&mut out, instr);
    out
}

// ---------------------------------------------------------------------------
// Versioned instruction lists
// ---------------------------------------------------------------------------

fn push_versioned_list(out: &mut String, list: &[VersionedInstructions]) {
    let mut first = true;
    for entry in list {
        if !first {
            out.push_str(",\n  ");
        }
        first = false;
        push_versioned_entry(out, entry);
    }
}

fn push_versioned_entry(out: &mut String, entry: &VersionedInstructions) {
    out.push('{');
    push_version_match(out, &entry.from_or_to);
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

fn push_version_match(out: &mut String, vm: &VersionMatch) {
    match vm {
        VersionMatch::Exact(v) => push_version_string(out, &v.0),
        VersionMatch::Regex(r) => push_version_regex(out, r),
    }
}

fn push_version_string(out: &mut String, s: &str) {
    // Emit as an Erlang charlist string literal (double-quoted).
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

fn push_version_regex(out: &mut String, r: &VersionRegex) {
    // Emit as an Erlang binary literal `<<"...">>`.
    out.push_str("<<\"");
    for &byte in &r.0 {
        // Most regex bytes are printable ASCII. Emit non-printable or
        // tricky bytes as `\xNN`.
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            32..=126 => out.push(byte as char),
            other => {
                push_display(out, format_args!("\\x{other:02X}"));
            }
        }
    }
    out.push_str("\">>");
}

// ---------------------------------------------------------------------------
// Instructions
// ---------------------------------------------------------------------------

fn push_instruction(out: &mut String, instr: &Instruction) {
    match instr {
        Instruction::Update(u) => push_update(out, u),
        Instruction::LoadModule(l) => push_load_module(out, l),
        Instruction::AddModule(a) => push_add_module(out, a),
        Instruction::DeleteModule(d) => push_delete_module(out, d),
        Instruction::AddApplication(a) => push_add_application(out, a),
        Instruction::RemoveApplication { application } => {
            out.push_str("{remove_application, ");
            push_atom(out, application);
            out.push('}');
        }
        Instruction::RestartApplication { application } => {
            out.push_str("{restart_application, ");
            push_atom(out, application);
            out.push('}');
        }
        Instruction::Restart => out.push_str("restart"),
        Instruction::Reboot => out.push_str("reboot"),
        Instruction::LoadObjectCode {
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
        Instruction::PointOfNoReturn => out.push_str("point_of_no_return"),
        Instruction::Load(l) => push_load_low(out, l),
        Instruction::Remove(r) => push_remove_low(out, r),
        Instruction::Purge(mods) => {
            out.push_str("{purge, [");
            push_atom_list_inner(out, mods);
            out.push_str("]}");
        }
        Instruction::Suspend(targets) => push_suspend(out, targets),
        Instruction::Resume(mods) => {
            out.push_str("{resume, [");
            push_atom_list_inner(out, mods);
            out.push_str("]}");
        }
        Instruction::CodeChange { mode, targets } => push_code_change(out, *mode, targets),
        Instruction::Stop(mods) => {
            out.push_str("{stop, [");
            push_atom_list_inner(out, mods);
            out.push_str("]}");
        }
        Instruction::Start(mods) => {
            out.push_str("{start, [");
            push_atom_list_inner(out, mods);
            out.push_str("]}");
        }
        Instruction::SyncNodes { id, nodes } => push_sync_nodes(out, id, nodes),
        Instruction::Apply {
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
        Instruction::RestartNewEmulator => out.push_str("restart_new_emulator"),
        Instruction::RestartEmulator => out.push_str("restart_emulator"),
    }
}

// ---------------------------------------------------------------------------
// update -- shortest-equivalent-form emission
//
// Emit the shortest wire form that round-trips through from_term to
// an equal UpdateInstruction:
//
//   {update, Mod}                     -- all defaults, not supervisor
//   {update, Mod, supervisor}         -- supervisor flag
//   {update, Mod, Change}             -- only Change differs from default
//   {update, Mod, DepMods}            -- only dep_modules differs
//   {update, Mod, Change, DepMods}    -- Change + dep_modules differ
//   {update, Mod, Change, Pre, Post, DepMods}  -- no mod_type/timeout
//   {update, Mod, Timeout, Change, Pre, Post, DepMods}  -- has timeout
//   {update, Mod, ModType, Timeout, Change, Pre, Post, DepMods} -- explicit all
// ---------------------------------------------------------------------------

fn is_default_mod_type(mt: ModType) -> bool {
    mt == ModType::Dynamic
}
fn is_default_timeout(t: &SuspendTimeout) -> bool {
    *t == SuspendTimeout::Default
}
fn is_default_change(c: &Change) -> bool {
    *c == Change::Soft
}
fn is_default_purge(p: PurgeKind) -> bool {
    p == PurgeKind::BrutalPurge
}
fn is_default_dep(dep: &[Atom]) -> bool {
    dep.is_empty()
}

fn push_update(out: &mut String, u: &UpdateInstruction) {
    let all_default = is_default_mod_type(u.mod_type)
        && is_default_timeout(&u.timeout)
        && is_default_change(&u.change)
        && is_default_purge(u.pre_purge)
        && is_default_purge(u.post_purge)
        && is_default_dep(&u.dep_modules);

    if u.supervisor {
        // {update, Mod, supervisor}
        out.push_str("{update, ");
        push_atom(out, &u.module);
        out.push_str(", supervisor}");
        return;
    }

    if all_default {
        // {update, Mod}
        out.push_str("{update, ");
        push_atom(out, &u.module);
        out.push('}');
        return;
    }

    let has_mod_type = !is_default_mod_type(u.mod_type);
    let has_timeout = !is_default_timeout(&u.timeout);
    let has_purge = !is_default_purge(u.pre_purge) || !is_default_purge(u.post_purge);

    if has_mod_type || has_timeout {
        // Need 7 or 8-tuple form.
        out.push_str("{update, ");
        push_atom(out, &u.module);
        if has_mod_type {
            out.push_str(", ");
            push_mod_type(out, u.mod_type);
        }
        out.push_str(", ");
        push_suspend_timeout(out, &u.timeout);
        out.push_str(", ");
        push_change(out, &u.change);
        out.push_str(", ");
        push_purge_kind(out, u.pre_purge);
        out.push_str(", ");
        push_purge_kind(out, u.post_purge);
        out.push_str(", [");
        push_atom_list_inner(out, &u.dep_modules);
        out.push_str("]}");
        return;
    }

    if has_purge {
        // {update, Mod, Change, PrePurge, PostPurge, DepMods}
        out.push_str("{update, ");
        push_atom(out, &u.module);
        out.push_str(", ");
        push_change(out, &u.change);
        out.push_str(", ");
        push_purge_kind(out, u.pre_purge);
        out.push_str(", ");
        push_purge_kind(out, u.post_purge);
        out.push_str(", [");
        push_atom_list_inner(out, &u.dep_modules);
        out.push_str("]}");
        return;
    }

    // Only Change and/or DepMods differ.
    let change_default = is_default_change(&u.change);
    let dep_default = is_default_dep(&u.dep_modules);

    if !change_default && dep_default {
        // {update, Mod, Change}
        out.push_str("{update, ");
        push_atom(out, &u.module);
        out.push_str(", ");
        push_change(out, &u.change);
        out.push('}');
    } else if change_default && !dep_default {
        // {update, Mod, DepMods}
        out.push_str("{update, ");
        push_atom(out, &u.module);
        out.push_str(", [");
        push_atom_list_inner(out, &u.dep_modules);
        out.push_str("]}");
    } else {
        // {update, Mod, Change, DepMods}
        out.push_str("{update, ");
        push_atom(out, &u.module);
        out.push_str(", ");
        push_change(out, &u.change);
        out.push_str(", [");
        push_atom_list_inner(out, &u.dep_modules);
        out.push_str("]}");
    }
}

// ---------------------------------------------------------------------------
// load_module -- shortest form
// ---------------------------------------------------------------------------

fn push_load_module(out: &mut String, l: &LoadModuleInstruction) {
    let purge_default = is_default_purge(l.pre_purge) && is_default_purge(l.post_purge);
    let dep_default = is_default_dep(&l.dep_modules);

    if purge_default && dep_default {
        // {load_module, Mod}
        out.push_str("{load_module, ");
        push_atom(out, &l.module);
        out.push('}');
    } else if purge_default && !dep_default {
        // {load_module, Mod, DepMods}
        out.push_str("{load_module, ");
        push_atom(out, &l.module);
        out.push_str(", [");
        push_atom_list_inner(out, &l.dep_modules);
        out.push_str("]}");
    } else {
        // {load_module, Mod, PrePurge, PostPurge, DepMods}
        out.push_str("{load_module, ");
        push_atom(out, &l.module);
        out.push_str(", ");
        push_purge_kind(out, l.pre_purge);
        out.push_str(", ");
        push_purge_kind(out, l.post_purge);
        out.push_str(", [");
        push_atom_list_inner(out, &l.dep_modules);
        out.push_str("]}");
    }
}

// ---------------------------------------------------------------------------
// add_module / delete_module
// ---------------------------------------------------------------------------

fn push_add_module(out: &mut String, a: &AddModuleInstruction) {
    if is_default_dep(&a.dep_modules) {
        out.push_str("{add_module, ");
        push_atom(out, &a.module);
        out.push('}');
    } else {
        out.push_str("{add_module, ");
        push_atom(out, &a.module);
        out.push_str(", [");
        push_atom_list_inner(out, &a.dep_modules);
        out.push_str("]}");
    }
}

fn push_delete_module(out: &mut String, d: &DeleteModuleInstruction) {
    if is_default_dep(&d.dep_modules) {
        out.push_str("{delete_module, ");
        push_atom(out, &d.module);
        out.push('}');
    } else {
        out.push_str("{delete_module, ");
        push_atom(out, &d.module);
        out.push_str(", [");
        push_atom_list_inner(out, &d.dep_modules);
        out.push_str("]}");
    }
}

// ---------------------------------------------------------------------------
// add_application
// ---------------------------------------------------------------------------

fn push_add_application(out: &mut String, a: &AddApplicationInstruction) {
    if a.start_type == ApplicationStartType::Permanent {
        out.push_str("{add_application, ");
        push_atom(out, &a.application);
        out.push('}');
    } else {
        out.push_str("{add_application, ");
        push_atom(out, &a.application);
        out.push_str(", ");
        push_app_start_type(out, a.start_type);
        out.push('}');
    }
}

fn push_app_start_type(out: &mut String, t: ApplicationStartType) {
    let s = match t {
        ApplicationStartType::Permanent => "permanent",
        ApplicationStartType::Transient => "transient",
        ApplicationStartType::Temporary => "temporary",
        ApplicationStartType::Load => "load",
        ApplicationStartType::None => "none",
    };
    out.push_str(s);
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
// code_change
// ---------------------------------------------------------------------------

fn push_code_change(out: &mut String, mode: CodeChangeMode, targets: &[(Atom, Term)]) {
    if mode == CodeChangeMode::Up {
        // Shortest form: omit mode when it's the default `up`.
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

fn push_change(out: &mut String, change: &Change) {
    match change {
        Change::Soft => out.push_str("soft"),
        Change::Advanced(extra) => {
            out.push_str("{advanced, ");
            push_term(out, extra);
            out.push('}');
        }
    }
}

fn push_purge_kind(out: &mut String, kind: PurgeKind) {
    match kind {
        PurgeKind::BrutalPurge => out.push_str("brutal_purge"),
        PurgeKind::SoftPurge => out.push_str("soft_purge"),
    }
}

fn push_mod_type(out: &mut String, mt: ModType) {
    match mt {
        ModType::Dynamic => out.push_str("dynamic"),
        ModType::Static => out.push_str("static"),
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

/// Append an atom to `out`, quoting if necessary. Delegates to the
/// `erly_symbols::push_atom_name` helper.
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
// Generic Term printer (for `Extra` values and Apply args)
//
// Only covers the shapes that realistically appear in appup terms:
// atoms, integers, lists, tuples, binaries. We do not need a full ETF
// printer here -- just enough for round-trip equality. Map key ordering
// through ETF is non-deterministic so maps are out of scope (see scope
// doc Open Q4).
// ---------------------------------------------------------------------------

fn push_term(out: &mut String, term: &Term) {
    match term {
        Term::Atom(a) => push_atom(out, a),
        Term::SmallInteger(n) => push_display(out, n),
        Term::Integer(n) => push_display(out, n),
        Term::BigInt(big) => {
            use erly_etf::Sign;
            // `u128` holds 16 little-endian base-256 digits. Beyond that,
            // `(b as u128) << (8 * i)` for `i = 16` would shift past the
            // integer's width -- panicking in debug, silently truncating
            // in release. Emit a placeholder that fails to lex as a valid
            // Erlang term so a re-parse cannot silently materialise a
            // truncated value.
            if big.digits.len() > 16 {
                out.push_str("@@bignum_overflow@@");
            } else {
                // Reconstruct decimal from little-endian base-256 digits.
                let mut val: u128 = 0;
                for (i, &b) in big.digits.iter().enumerate() {
                    val |= (b as u128) << (8 * i);
                }
                // A `BigInt` small enough to fit an `i32`, or carrying a
                // non-canonical trailing zero digit, re-parses as
                // `SmallInteger` / `Integer` or as a shorter digit vector --
                // either way a different `Term` than the one printed. OTP's
                // encoder never emits `SMALL_BIG_EXT` in that range, so such
                // a term came from our own construction; emit the same kind
                // of unparseable placeholder used for the overflow case
                // rather than let the round trip silently narrow it.
                let reparses_as_small_or_integer = match big.sign {
                    Sign::Positive => val <= i32::MAX as u128,
                    Sign::Negative => val <= (i32::MAX as u128) + 1,
                };
                let has_noncanonical_digits = big.digits.last().copied() == Some(0);
                if reparses_as_small_or_integer || has_noncanonical_digits {
                    out.push_str("@@bignum_narrow@@");
                } else {
                    if big.sign == Sign::Negative {
                        out.push('-');
                    }
                    push_display(out, val);
                }
            }
        }
        Term::Float(f) => erly_etf::push_float_literal(out, *f),
        Term::Nil => out.push_str("[]"),
        Term::List { elements, tail } => {
            // ETF allows `LIST_EXT` with zero elements and a non-nil tail.
            // Erlang syntax requires at least one element before `|`, so
            // `[ | foo]` does not lex. Print the tail on its own instead:
            // an empty list prepended to X is X, so the rendering is exact
            // rather than a fallback. Mirrors `erly-relup`.
            if elements.is_empty() && !matches!(tail.as_ref(), Term::Nil) {
                push_term(out, tail);
            } else {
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
            // Emit as a binary literal `<<"...">>` using the same escaping
            // as version regex.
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
        // For other term shapes (Pid, Port, Ref, Export, NewFun, BitBinary,
        // Map) we emit a placeholder that does NOT lex as a valid Erlang
        // term -- `@` is not a valid token start -- so a re-parse fails
        // loud at the format boundary instead of silently materialising
        // a different `Term`. These shapes do not appear in real appups.
        other => {
            out.push_str("@@non_printable_");
            out.push_str(super::parse::term_type_name(other));
            out.push_str("@@");
        }
    }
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
