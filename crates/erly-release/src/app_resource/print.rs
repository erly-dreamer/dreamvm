//! Pretty-printer for `.app` resource values.
//!
//! Emits source-level Erlang, the same shape OTP's `file:consult/1` would
//! parse back. The output is a single period-terminated Erlang term suitable
//! for writing to a `.app` or `.app.src` file.
//!
//! Contract: structural equivalence after re-parse (`from_source_bytes`
//! on the output equals the input `App`), not byte-for-byte reproduction
//! of any OTP-generated file.

use erly_etf::Term;
use erly_symbols::Atom;

use super::types::{App, MaxLimit, ModCallback, StartPhase, Vsn};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Pretty-print an [`App`] as source-level Erlang.
///
/// The output is a single Erlang term
/// `{application, Name, [Properties]}` terminated by a period, suitable
/// for writing to a `.app` or `.app.src` file.
///
/// Rendering is total: every valid `App` produces well-formed output.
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

/// Names of typed `App` fields. Keys that match are filtered out of
/// `App.other` at render time so a caller that places a reserved key
/// into `other` does not produce a render with two entries for the same
/// key. The typed field is the source of truth.
fn is_reserved_key(name: &str) -> bool {
    matches!(
        name,
        "description"
            | "id"
            | "vsn"
            | "modules"
            | "registered"
            | "applications"
            | "optional_applications"
            | "env"
            | "mod"
            | "start_phases"
            | "included_applications"
            | "maxP"
            | "maxT"
            | "runtime_dependencies"
    )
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

// ---------------------------------------------------------------------------
// Generic Term printer
//
// Covers the shapes that realistically appear in .app property values:
// atoms, integers, lists, tuples, binaries. For term shapes that cannot
// appear in a well-formed .app file (Pid, Port, Ref, Export, NewFun, Map,
// BitBinary), emits a placeholder that does NOT lex as a valid Erlang
// term; a re-parse of the rendered output surfaces a typed parse error
// rather than silently round-tripping to a different `Term`.
// ---------------------------------------------------------------------------

fn push_term(out: &mut String, term: &Term) {
    match term {
        Term::Atom(a) => push_atom(out, a),
        Term::SmallInteger(n) => push_display(out, n),
        Term::Integer(n) => push_display(out, n),
        Term::BigInt(big) => {
            use erly_etf::Sign;
            // `u128` holds 16 little-endian base-256 digits. Beyond that,
            // `(b as u128) << (8 * i)` would shift past the integer's
            // width -- panicking in debug, silently truncating in release.
            // Emit a genuinely-invalid placeholder so a re-parse cannot
            // succeed; the `@` token is not a valid Erlang term start.
            if big.digits.len() > 16 {
                out.push_str("@@bignum_overflow@@");
            } else {
                let mut val: u128 = 0;
                for (i, &b) in big.digits.iter().enumerate() {
                    val |= (b as u128) << (8 * i);
                }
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
            // rather than a fallback.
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
            // For term shapes that cannot appear in a well-formed `.app`
            // file (Pid, Port, Ref, Export, NewFun, Map, BitBinary) emit
            // a placeholder that does not lex as a valid Erlang term --
            // `@` is not a valid token start, so a re-parse fails loud
            // instead of silently round-tripping to a different `Term`.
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
