//! FunctionRef rendering per dialect.

use std::fmt;

use rizer_symbols::{FunctionRef, ModuleRef};

use crate::{Dialect, module_fmt};

/// Render `func` in `dialect` into `f`.
pub(crate) fn fmt_function(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    func: &FunctionRef,
) -> fmt::Result {
    match dialect {
        Dialect::Erlang => {
            // Canonical OTP MFA form: `module:name/arity`.
            module_fmt::fmt_module(f, dialect, func.module())?;
            write!(f, ":{}/{}", func.name(), func.arity())
        }
        Dialect::Elixir => {
            // Elixir MFA convention: `Module.function/arity` (dot, not colon).
            // This matches Elixir's qualified-call capture syntax and how iex
            // shows MFAs for Elixir modules.
            module_fmt::fmt_module(f, dialect, func.module())?;
            write!(f, ".{}/{}", func.name(), func.arity())
        }
        Dialect::Gleam => {
            // Gleam module rendering:
            // - Gleam modules: `mod/sub.function/arity` (Gleam source-ish
            //   with arity for unambiguous output -- per ADR 0021 scope note).
            // - Non-Gleam modules: Erlang-form fallback `module:name/arity`.
            match func.module() {
                ModuleRef::Gleam(_) => {
                    // mod/sub.function/arity
                    module_fmt::fmt_module(f, dialect, func.module())?;
                    write!(f, ".{}/{}", func.name(), func.arity())
                }
                _ => {
                    // Erlang-form fallback.
                    module_fmt::fmt_module(f, Dialect::Erlang, func.module())?;
                    write!(f, ":{}/{}", func.name(), func.arity())
                }
            }
        }
    }
}
