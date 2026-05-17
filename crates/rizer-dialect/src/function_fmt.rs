//! FunctionRef rendering per dialect.

use std::fmt;

use rizer_symbols::{FunctionRef, ModuleRef, push_atom_name};

use crate::{Dialect, module_fmt};

/// Render `func` in `dialect` into `f`.
pub(crate) fn fmt_function(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    func: &FunctionRef,
) -> fmt::Result {
    match dialect {
        Dialect::Erlang => {
            // Canonical OTP MFA form: `module:name/arity` with `push_atom_name`
            // quoting on both atoms -- byte-equal to `dialect.mfa` for equivalent
            // inputs and consistent with the OTP shell's quoting convention.
            let module_atom = func.module().to_atom();
            let module_str = match &module_atom {
                Ok(a) => a.as_str().to_owned(),
                Err(_) => {
                    // to_atom() only fails for ModuleRef variants whose atom
                    // representation is unambiguous; this path is unreachable in
                    // practice for well-formed ModuleRef values.
                    return Err(fmt::Error);
                }
            };
            let mut s = String::new();
            push_atom_name(&mut s, &module_str);
            s.push(':');
            push_atom_name(&mut s, func.name().as_str());
            write!(f, "{}/{}", s, func.arity())
        }
        Dialect::Elixir => {
            // Elixir MFA convention: `Module.function/arity` (dot, not colon).
            // This matches Elixir's qualified-call capture syntax and how iex
            // shows MFAs for Elixir modules. Function name is canonical-quoted
            // via `push_atom_name` to match the Erlang path's quoting contract.
            module_fmt::fmt_module(f, dialect, func.module())?;
            let mut s = String::new();
            push_atom_name(&mut s, func.name().as_str());
            write!(f, ".{}/{}", s, func.arity())
        }
        Dialect::Gleam => {
            // Gleam module rendering:
            // - Gleam modules: `mod/sub.function/arity` (Gleam source-ish
            //   with arity for unambiguous output -- per ADR 0021 scope note).
            // - Non-Gleam modules: Erlang-form fallback `module:name/arity`.
            // Function name is canonical-quoted in both branches.
            let mut s = String::new();
            push_atom_name(&mut s, func.name().as_str());
            match func.module() {
                ModuleRef::Gleam(_) => {
                    // mod/sub.function/arity
                    module_fmt::fmt_module(f, dialect, func.module())?;
                    write!(f, ".{}/{}", s, func.arity())
                }
                _ => {
                    // Erlang-form fallback.
                    module_fmt::fmt_module(f, Dialect::Erlang, func.module())?;
                    write!(f, ":{}/{}", s, func.arity())
                }
            }
        }
    }
}
