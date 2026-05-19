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
            //
            // The module string is derived directly from the `ModuleRef` parts
            // rather than via `to_atom()`, because `to_atom()` returns
            // `Err(AtomError::TooLong)` for very long Elixir / Gleam module
            // names (> 255 chars). Joining parts directly is always valid and
            // produces the same BEAM atom string for well-formed modules.
            let module_str = module_atom_str(func.module());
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

/// Derive the BEAM atom string for a `ModuleRef` without calling `to_atom()`.
///
/// `to_atom()` enforces OTP's 255-character atom cap and returns an error for
/// very long Elixir / Gleam modules. For display purposes we want the BEAM atom
/// string regardless of length, so we join parts directly. The result is the
/// same string `to_atom()` would produce for well-formed inputs.
fn module_atom_str(module: &ModuleRef) -> String {
    match module {
        ModuleRef::Erlang(atom) => atom.as_str().to_owned(),
        ModuleRef::Elixir(parts) => parts
            .as_slice()
            .iter()
            .map(|p| p.as_ref())
            .collect::<Vec<&str>>()
            .join("."),
        ModuleRef::Gleam(parts) => parts
            .as_slice()
            .iter()
            .map(|p| p.as_ref())
            .collect::<Vec<&str>>()
            .join("@"),
    }
}
