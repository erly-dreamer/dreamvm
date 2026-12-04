//! Pretty-printer for `.app` resource values.
//!
//! Emits source-level Erlang, the same shape OTP's `file:consult/1` would
//! parse back. The output is a single period-terminated Erlang term suitable
//! for writing to a `.app` or `.app.src` file.
//!
//! Contract: for an [`App`] parsed from `.app` source (or re-parsed from
//! this renderer's own output), rendering and re-parsing with
//! `from_source_bytes` reproduces the value. This is structural equivalence,
//! not byte-for-byte reproduction of any OTP-generated file. Manually
//! constructed values get the same normalization and validation as parse:
//! reserved keys misplaced into `other` are dropped in favour of their
//! typed fields, and a directive-shaped `Vsn` value (a `VcsTagged` head of
//! `cmd` or `file`) re-parses as its typed counterpart instead of itself,
//! so constructed values that no parse could produce are not promised to
//! round-trip. Runtime-only payloads render as `@@...@@` invalid-syntax
//! placeholders so they fail loudly instead of silently changing value.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::source_text::push_term;

use super::types::{App, MaxLimit, ModCallback, StartPhase, Vsn, is_reserved_key};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Pretty-print an [`App`] as source-level Erlang.
///
/// The output is a single Erlang term
/// `{application, Name, [Properties]}` terminated by a period, suitable
/// for writing to a `.app` or `.app.src` file.
///
/// Application values read from source can be rendered and parsed again.
/// A runtime-only payload or noncanonical bignum is marked as invalid syntax.
/// Atom quoting follows `erly_symbols::push_atom_name`. Strings
/// (description, vsn, runtime_dependencies) render as charlist string
/// literals (`"text"`).
pub fn render(app: &App) -> String {
    let mut out = String::new();
    out.push_str("{application, ");
    push_atom(&mut out, &app.name);
    out.push_str(",\n [\n");

    let mut first = true;

    macro_rules! sep {
        () => {
            if !first {
                out.push_str(",\n");
            }
            first = false;
        };
    }

    if let Some(desc) = &app.description {
        sep!();
        out.push_str("  {description, ");
        push_string(&mut out, desc);
        out.push('}');
    }

    if let Some(id) = &app.id {
        sep!();
        out.push_str("  {id, ");
        push_string(&mut out, id);
        out.push('}');
    }

    if let Some(vsn) = &app.vsn {
        sep!();
        out.push_str("  {vsn, ");
        push_vsn(&mut out, vsn);
        out.push('}');
    }

    sep!();
    out.push_str("  {modules, [");
    push_atom_list_inner(&mut out, &app.modules);
    out.push_str("]}");

    sep!();
    out.push_str("  {registered, [");
    push_atom_list_inner(&mut out, &app.registered);
    out.push_str("]}");

    sep!();
    out.push_str("  {applications, [");
    push_atom_list_inner(&mut out, &app.applications);
    out.push_str("]}");

    if !app.optional_applications.is_empty() {
        sep!();
        out.push_str("  {optional_applications, [");
        push_atom_list_inner(&mut out, &app.optional_applications);
        out.push_str("]}");
    }

    sep!();
    out.push_str("  {env, [");
    push_proplist_inner(&mut out, &app.env);
    out.push_str("]}");

    if let Some(cb) = &app.mod_callback {
        sep!();
        push_mod_callback(&mut out, cb);
    }

    if let Some(phases) = &app.start_phases {
        sep!();
        push_start_phases(&mut out, phases);
    }

    if !app.included_applications.is_empty() {
        sep!();
        out.push_str("  {included_applications, [");
        push_atom_list_inner(&mut out, &app.included_applications);
        out.push_str("]}");
    }

    if let Some(limit) = app.max_p {
        sep!();
        out.push_str("  {maxP, ");
        push_max_limit(&mut out, limit);
        out.push('}');
    }

    if let Some(limit) = app.max_t {
        sep!();
        out.push_str("  {maxT, ");
        push_max_limit(&mut out, limit);
        out.push('}');
    }

    if !app.runtime_dependencies.is_empty() {
        sep!();
        out.push_str("  {runtime_dependencies, [");
        push_string_list_inner(&mut out, &app.runtime_dependencies);
        out.push_str("]}");
    }

    // Filter reserved keys out of `App.other`. A caller that places a
    // typed-field key (e.g. `applications`) into `other` would otherwise
    // produce a render with two entries for the same key, breaking the
    // re-parse round-trip. The typed field is the source of truth; any
    // duplicate carried in `other` is silently dropped at render time.
    for (key, val) in &app.other {
        if is_reserved_key(key.as_str()) {
            continue;
        }
        sep!();
        out.push_str("  {");
        push_atom(&mut out, key);
        out.push_str(", ");
        push_term(&mut out, val);
        out.push('}');
    }

    out.push_str("\n ]}.");
    out
}

// ---------------------------------------------------------------------------
// Property renderers
// ---------------------------------------------------------------------------

fn push_mod_callback(out: &mut String, cb: &ModCallback) {
    out.push_str("  {mod, {");
    push_atom(out, &cb.module);
    out.push_str(", ");
    push_term(out, &cb.args);
    out.push_str("}}");
}

fn push_start_phases(out: &mut String, phases: &[StartPhase]) {
    out.push_str("  {start_phases, [");
    let mut first = true;
    for phase in phases {
        if !first {
            out.push_str(", ");
        }
        first = false;
        out.push('{');
        push_atom(out, &phase.phase);
        out.push_str(", ");
        push_term(out, &phase.args);
        out.push('}');
    }
    out.push_str("]}");
}

fn push_proplist_inner(out: &mut String, pairs: &[(Atom, Term)]) {
    let mut first = true;
    for (k, v) in pairs {
        if !first {
            out.push_str(", ");
        }
        first = false;
        out.push('{');
        push_atom(out, k);
        out.push_str(", ");
        push_term(out, v);
        out.push('}');
    }
}

fn push_max_limit(out: &mut String, limit: MaxLimit) {
    match limit {
        MaxLimit::Infinity => out.push_str("infinity"),
        MaxLimit::Limit(n) => push_display(out, n),
    }
}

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

fn push_string_list_inner(out: &mut String, strings: &[String]) {
    let mut first = true;
    for s in strings {
        if !first {
            out.push_str(", ");
        }
        first = false;
        push_string(out, s);
    }
}

// ---------------------------------------------------------------------------
// Atom printing
// ---------------------------------------------------------------------------

fn push_vsn(out: &mut String, vsn: &Vsn) {
    match vsn {
        Vsn::Literal(s) => push_string(out, s),
        Vsn::Vcs(a) => push_atom(out, a),
        Vsn::Cmd(s) => {
            out.push_str("{cmd, ");
            push_string(out, s);
            out.push('}');
        }
        Vsn::File(s) => {
            out.push_str("{file, ");
            push_string(out, s);
            out.push('}');
        }
        Vsn::VcsTagged { vcs, args } => {
            out.push('{');
            push_atom(out, vcs);
            out.push_str(", ");
            push_term(out, args);
            out.push('}');
        }
    }
}

fn push_atom(out: &mut String, atom: &Atom) {
    erly_symbols::push_atom_name(out, atom.as_str());
}

// ---------------------------------------------------------------------------
// String (charlist) printing
// ---------------------------------------------------------------------------

/// Emit `s` as an Erlang double-quoted string literal (charlist).
fn push_string(out: &mut String, s: &str) {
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

/// Append `value`'s `Display` rendering directly to `out`.
///
/// `out.push_str(&value.to_string())` would allocate a throwaway `String`
/// for every number; `write!` formats straight into the destination buffer.
/// Writing to a `String` cannot fail.
fn push_display(out: &mut String, value: impl std::fmt::Display) {
    use std::fmt::Write;
    write!(out, "{value}").expect("writing to a String is infallible");
}
