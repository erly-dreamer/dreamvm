//! FunctionRef rendering per dialect.

use std::fmt;

use erly_symbols::{FunctionRef, ModuleRef, write_atom_name};

use crate::dialect::{Dialect, atom_fmt, module_fmt};

/// Render `func` in `dialect` into `f`.
pub(crate) fn fmt_function(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    func: &FunctionRef,
) -> fmt::Result {
    match dialect {
        Dialect::Erlang => {
            // Canonical OTP MFA form: `module:name/arity` with canonical atom
            // quoting. This is byte-equal to `dialect.mfa` for equivalent
            // inputs and consistent with the OTP shell's quoting convention.
            //
            // The module string is derived directly from the `ModuleRef` parts
            // rather than via `to_atom()`, because `to_atom()` returns
            // `Err(AtomError::TooLong)` for very long Elixir / Gleam module
            // names (> 255 chars). Joining parts directly is always valid and
            // produces the same BEAM atom string for well-formed modules.
            module_fmt::fmt_module(f, dialect, func.module())?;
            f.write_str(":")?;
            write_atom_name(f, func.name().as_str())?;
            write!(f, "/{}", func.arity())
        }
        Dialect::Elixir => {
            // Elixir MFA convention: `Module.function/arity` (dot, not colon).
            // This matches Elixir's qualified-call capture syntax and how iex
            // shows MFAs for Elixir modules. The name uses Elixir's
            // remote-call spelling (`atom_fmt::write_elixir_function_name`);
            // the Erlang writer's octal escapes re-parse in Elixir as
            // different bytes.
            module_fmt::fmt_module(f, dialect, func.module())?;
            f.write_str(".")?;
            atom_fmt::write_elixir_function_name(f, func.name().as_str())?;
            write!(f, "/{}", func.arity())
        }
        Dialect::Gleam => {
            // Gleam module rendering:
            // - Gleam modules: `mod/sub.function/arity` (Gleam source-ish
            //   with arity for unambiguous output -- per ADR 0021 scope note).
            // - Non-Gleam modules: Erlang-form fallback `module:name/arity`.
            // Function name is canonical-quoted in both branches.
            match func.module() {
                ModuleRef::Gleam(_) => {
                    // mod/sub.function/arity
                    module_fmt::fmt_module(f, dialect, func.module())?;
                    f.write_str(".")?;
                }
                _ => {
                    // Erlang-form fallback.
                    module_fmt::fmt_module(f, Dialect::Erlang, func.module())?;
                    f.write_str(":")?;
                }
            }
            write_atom_name(f, func.name().as_str())?;
            write!(f, "/{}", func.arity())
        }
    }
}
