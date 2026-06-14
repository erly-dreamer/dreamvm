//! Mfa rendering per dialect.
//!
//! `Mfa` carries only an `Atom` for the module field -- no source-language
//! tag. At format time we classify the module atom via `ModuleRef::from_atom`
//! and then follow the same per-variant rendering rules as `function_fmt`.

use std::fmt;

use erly_symbols::{Atom, Mfa, ModuleRef, push_atom_name};

use crate::{Dialect, module_fmt};

/// Render `mfa` in `dialect` into `f`.
///
/// The module atom is classified via `ModuleRef::from_atom` at format time
/// so the per-variant rendering rules mirror those of `fmt_function`.
pub(crate) fn fmt_mfa(f: &mut fmt::Formatter<'_>, dialect: Dialect, mfa: &Mfa) -> fmt::Result {
    let module_ref = ModuleRef::from_atom(&mfa.module);
    match dialect {
        Dialect::Erlang => {
            // Canonical OTP MFA form: `module:function/arity`.
            // Byte-equal to `format!("{}", mfa)` (Mfa::Display).
            fmt_erlang_mfa(f, &mfa.module, &mfa.function, mfa.arity)
        }
        Dialect::Elixir => {
            // Elixir MFA convention: `Module.function/arity` (dot, not colon).
            // Module classification mirrors `function_fmt` / `module_fmt`.
            module_fmt::fmt_module(f, dialect, &module_ref)?;
            write!(f, ".")?;
            fmt_function_name(f, dialect, &mfa.function)?;
            write!(f, "/{}", mfa.arity)
        }
        Dialect::Gleam => {
            // Gleam module rendering mirrors `function_fmt`:
            // - Gleam modules: `mod/sub.function/arity`
            // - Non-Gleam modules: Erlang-form fallback `module:function/arity`
            match &module_ref {
                ModuleRef::Gleam(_) => {
                    module_fmt::fmt_module(f, dialect, &module_ref)?;
                    write!(f, ".")?;
                    fmt_function_name(f, dialect, &mfa.function)?;
                    write!(f, "/{}", mfa.arity)
                }
                _ => {
                    // Erlang-form fallback.
                    module_fmt::fmt_module(f, Dialect::Erlang, &module_ref)?;
                    write!(f, ":")?;
                    fmt_function_name(f, Dialect::Erlang, &mfa.function)?;
                    write!(f, "/{}", mfa.arity)
                }
            }
        }
    }
}

/// Erlang-canonical MFA rendering: `module:function/arity` with
/// `push_atom_name` quoting on both atoms. Byte-equal to `Mfa::Display`.
fn fmt_erlang_mfa(
    f: &mut fmt::Formatter<'_>,
    module: &Atom,
    function: &Atom,
    arity: u32,
) -> fmt::Result {
    let mut s = String::new();
    push_atom_name(&mut s, module.as_str());
    s.push(':');
    push_atom_name(&mut s, function.as_str());
    write!(f, "{}/{}", s, arity)
}

/// Render the function-name atom for the given dialect.
///
/// All dialects use `push_atom_name` for the bare-or-quoted decision.
/// Elixir differs only by not adding the standalone atom `:` prefix in
/// MFA context; the name is part of `Module.name/arity`.
fn fmt_function_name(f: &mut fmt::Formatter<'_>, _dialect: Dialect, name: &Atom) -> fmt::Result {
    let mut s = String::new();
    push_atom_name(&mut s, name.as_str());
    f.write_str(&s)
}
