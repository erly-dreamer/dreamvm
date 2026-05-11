//! Atom rendering per dialect.

use std::fmt;

use rizer_symbols::{Atom, push_atom_name};

use crate::Dialect;

/// Render `atom` in `dialect` into `f`.
pub(crate) fn fmt_atom(f: &mut fmt::Formatter<'_>, dialect: Dialect, atom: &Atom) -> fmt::Result {
    match dialect {
        Dialect::Erlang | Dialect::Gleam => {
            // Erlang canonical quoting rules. Gleam has no widely-established
            // atom display convention; Erlang form is the v0.1 fallback per
            // ADR 0021.
            let mut s = String::new();
            push_atom_name(&mut s, atom.as_str());
            f.write_str(&s)
        }
        Dialect::Elixir => {
            // Elixir atoms are always colon-prefixed. The bare name uses the
            // same quoting logic: `:foo`, `:'Foo'`, `:'hello world'`.
            f.write_str(":")?;
            let mut s = String::new();
            push_atom_name(&mut s, atom.as_str());
            f.write_str(&s)
        }
    }
}
