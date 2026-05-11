//! Module reference rendering per dialect.

use std::fmt;

use rizer_symbols::{ModuleRef, push_atom_name};

use crate::Dialect;

/// Render `module` in `dialect` into `f`.
pub(crate) fn fmt_module(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    module: &ModuleRef,
) -> fmt::Result {
    match dialect {
        Dialect::Erlang => {
            // BEAM atom verbatim in all cases -- no transformation.
            match module {
                ModuleRef::Erlang(atom) => {
                    // Erlang modules are already the BEAM atom; use the raw
                    // string (no source quoting for module display).
                    f.write_str(atom.as_str())
                }
                ModuleRef::Elixir(parts) | ModuleRef::Gleam(parts) => {
                    // Reconstruct the BEAM atom form and display it.
                    let joined = join_module_parts(parts.as_slice(), module_join_char(module));
                    f.write_str(&joined)
                }
            }
        }
        Dialect::Elixir => {
            match module {
                ModuleRef::Erlang(atom) => {
                    // Erlang modules displayed as Elixir atoms: `:lists`.
                    // Use atom quoting for correctness; bare Erlang module
                    // names are lowercase and safe, but be defensive.
                    f.write_str(":")?;
                    let mut s = String::new();
                    push_atom_name(&mut s, atom.as_str());
                    f.write_str(&s)
                }
                ModuleRef::Elixir(parts) => {
                    // Strip the `"Elixir"` prefix and join with `.`.
                    // Parts always start with `"Elixir"` per ModuleRef invariant.
                    // `["Elixir"]` -> `"Elixir"` (the bare `Elixir` module).
                    // `["Elixir", "Foo", "Bar"]` -> `"Foo.Bar"`.
                    let slice = parts.as_slice();
                    if slice.len() == 1 {
                        // Bare `Elixir` module: display as `Elixir`.
                        f.write_str("Elixir")
                    } else {
                        // Skip the first part (`"Elixir"`) and join the rest.
                        let joined: Vec<&str> = slice[1..].iter().map(|p| p.as_ref()).collect();
                        f.write_str(&joined.join("."))
                    }
                }
                ModuleRef::Gleam(parts) => {
                    // Gleam modules have no Elixir alias; display as Elixir
                    // atom with quoting: `:"mod@sub"`.
                    let beam_atom = join_module_parts(parts.as_slice(), '@');
                    f.write_str(":")?;
                    let mut s = String::new();
                    push_atom_name(&mut s, &beam_atom);
                    f.write_str(&s)
                }
            }
        }
        Dialect::Gleam => {
            match module {
                ModuleRef::Gleam(parts) => {
                    // Gleam source-ish: join parts with `/`.
                    // `["mod", "sub"]` -> `mod/sub`.
                    let joined: Vec<&str> = parts.as_slice().iter().map(|p| p.as_ref()).collect();
                    f.write_str(&joined.join("/"))
                }
                ModuleRef::Erlang(atom) => {
                    // Erlang modules: bare atom (Erlang-form fallback per
                    // ADR 0021 v0.1).
                    f.write_str(atom.as_str())
                }
                ModuleRef::Elixir(parts) => {
                    // Elixir modules: BEAM atom verbatim (Erlang-form fallback
                    // per ADR 0021 v0.1 -- no Gleam mapping).
                    let joined = join_module_parts(parts.as_slice(), '.');
                    f.write_str(&joined)
                }
            }
        }
    }
}

/// Join module parts with the given separator character.
fn join_module_parts(parts: &[std::sync::Arc<str>], sep: char) -> String {
    parts
        .iter()
        .map(|p| p.as_ref())
        .collect::<Vec<&str>>()
        .join(&sep.to_string())
}

/// The BEAM-atom join character for a given `ModuleRef` variant.
fn module_join_char(module: &ModuleRef) -> char {
    match module {
        ModuleRef::Erlang(_) => unreachable!("Erlang modules have no parts to join"),
        ModuleRef::Elixir(_) => '.',
        ModuleRef::Gleam(_) => '@',
    }
}
