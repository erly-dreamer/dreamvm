//! Mfa rendering per dialect.
//!
//! `Mfa` carries only an `Atom` for the module field -- no source-language
//! tag. At format time we classify the borrowed module atom text and follow
//! the same per-variant rendering rules as `function_fmt`.

use std::fmt;

use erly_symbols::{Atom, Mfa, write_atom_name};

use crate::dialect::{Dialect, atom_fmt};

/// Render `mfa` in `dialect` into `f`.
///
/// The borrowed module atom is classified at format time so the per-variant
/// rendering rules mirror those of `fmt_function`.
pub(crate) fn fmt_mfa(f: &mut fmt::Formatter<'_>, dialect: Dialect, mfa: &Mfa) -> fmt::Result {
    match dialect {
        Dialect::Erlang => {
            // Canonical OTP MFA form: `module:function/arity`.
            // Byte-equal to `format!("{}", mfa)` (Mfa::Display).
            fmt_erlang_mfa(f, &mfa.module, &mfa.function, mfa.arity)
        }
        Dialect::Elixir => {
            // Elixir MFA convention: `Module.function/arity` (dot, not colon).
            fmt_elixir_module_atom(f, mfa.module.as_str())?;
            write!(f, ".")?;
            atom_fmt::write_elixir_function_name(f, mfa.function.as_str())?;
            write!(f, "/{}", mfa.arity)
        }
        Dialect::Gleam => {
            // Gleam module rendering mirrors `function_fmt`:
            // - Gleam modules: `mod/sub.function/arity`
            // - Non-Gleam modules: Erlang-form fallback `module:function/arity`
            // Classification mirrors `ModuleRef::from_atom` precedence:
            // an `Elixir.`-prefixed atom (or bare `Elixir`) is Elixir even
            // when it also contains `@`, so it takes the Erlang-form
            // fallback rather than the Gleam split.
            let module_str = mfa.module.as_str();
            let is_gleam_atom = module_str != "Elixir"
                && !module_str.starts_with("Elixir.")
                && module_str.contains('@');
            if is_gleam_atom {
                fmt_gleam_module_atom(f, module_str)?;
                write!(f, ".")?;
                fmt_function_name(f, &mfa.function)?;
                write!(f, "/{}", mfa.arity)
            } else {
                // Erlang-form fallback.
                write_atom_name(f, module_str)?;
                write!(f, ":")?;
                fmt_function_name(f, &mfa.function)?;
                write!(f, "/{}", mfa.arity)
            }
        }
    }
}

/// Erlang-canonical MFA rendering: `module:function/arity` with
/// canonical atom quoting on both atoms. Byte-equal to `Mfa::Display`.
fn fmt_erlang_mfa(
    f: &mut fmt::Formatter<'_>,
    module: &Atom,
    function: &Atom,
    arity: u32,
) -> fmt::Result {
    write_atom_name(f, module.as_str())?;
    f.write_str(":")?;
    write_atom_name(f, function.as_str())?;
    write!(f, "/{}", arity)
}

/// Render the function-name atom for the given dialect.
///
/// All dialects use the canonical atom writer for the bare-or-quoted decision.
/// Elixir differs only by not adding the standalone atom `:` prefix in
/// MFA context; the name is part of `Module.name/arity`.
fn fmt_function_name(f: &mut fmt::Formatter<'_>, name: &Atom) -> fmt::Result {
    write_atom_name(f, name.as_str())
}

fn fmt_elixir_module_atom(f: &mut fmt::Formatter<'_>, module: &str) -> fmt::Result {
    // Same alias classification as `module_fmt`'s `ModuleRef::Elixir`
    // arm: `Elixir` renders bare, the reserved `Elixir.Elixir...`
    // prefix stays verbatim, and everything else under the `Elixir.`
    // prefix drops the prefix.
    if module == "Elixir" {
        f.write_str("Elixir")
    } else if let Some(rest) = module.strip_prefix("Elixir.") {
        if rest == "Elixir" || rest.starts_with("Elixir.") {
            f.write_str(module)
        } else {
            f.write_str(rest)
        }
    } else {
        f.write_str(":")?;
        write_atom_name(f, module)
    }
}

fn fmt_gleam_module_atom(f: &mut fmt::Formatter<'_>, module: &str) -> fmt::Result {
    for (index, part) in module.split('@').enumerate() {
        if index != 0 {
            f.write_str("/")?;
        }
        f.write_str(part)?;
    }
    Ok(())
}
