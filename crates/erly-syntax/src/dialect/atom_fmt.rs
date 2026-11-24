//! Atom rendering per dialect.

use std::fmt;

use erly_symbols::{Atom, write_atom_name};

use crate::dialect::Dialect;

/// Render `atom` in `dialect` into `f`.
pub(crate) fn fmt_atom(f: &mut fmt::Formatter<'_>, dialect: Dialect, atom: &Atom) -> fmt::Result {
    match dialect {
        Dialect::Erlang | Dialect::Gleam => {
            // Erlang canonical quoting rules. Gleam has no widely-established
            // atom display convention; Erlang form is the v0.1 fallback per
            // ADR 0021.
            write_atom_name(f, atom.as_str())
        }
        Dialect::Elixir => {
            // `nil`, `true`, and `false` render bare -- no colon prefix.
            // Elixir's Inspect.Atom delegates to Macro.inspect_atom(:literal, atom),
            // which special-cases `is_nil(atom) or is_boolean(atom)` and returns
            // `Atom.to_string/1` directly without prepending `:`.
            // Source: elixir/lib/macro.ex:2515-2516.
            // All other atoms use the standard `:name` (or `:'name'`) form.
            match atom.as_str() {
                "nil" | "true" | "false" => f.write_str(atom.as_str()),
                _ => {
                    f.write_str(":")?;
                    write_atom_name(f, atom.as_str())
                }
            }
        }
    }
}
