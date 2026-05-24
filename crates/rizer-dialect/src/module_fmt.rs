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
            // BEAM atom form, canonical-quoted as an Erlang atom. Dotted Elixir
            // module atoms (`Elixir.Foo.Bar`) tokenise as a variable in
            // `erl_scan:scan_variable` (uppercase first byte), so the unquoted
            // form is not a valid Erlang atom; routing through `push_atom_name`
            // produces the correct `'Elixir.Foo.Bar'` form. The Erlang-atom
            // arm is routed through the same helper so atoms requiring quoting
            // (`'odd module'`, `'1.2.3'`) render correctly.
            let beam_atom = match module {
                ModuleRef::Erlang(atom) => atom.as_str().to_owned(),
                ModuleRef::Elixir(parts) | ModuleRef::Gleam(parts) => {
                    join_module_parts(parts.as_slice(), module_join_char(module))
                }
            };
            let mut s = String::new();
            push_atom_name(&mut s, &beam_atom);
            f.write_str(&s)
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
                    // `["Elixir"]`          -> `"Elixir"` (the bare `Elixir` module).
                    // `["Elixir", "Elixir"]` -> `"Elixir.Elixir"` (the reserved
                    //   child module; must not collapse to `"Elixir"` as that
                    //   conflates two distinct BEAM atoms per
                    //   elixir_module.erl:364-366).
                    // `["Elixir", "Foo", "Bar"]` -> `"Foo.Bar"`.
                    let slice = parts.as_slice();
                    match slice {
                        [_only] => f.write_str("Elixir"),
                        [_, second] if second.as_ref() == "Elixir" => f.write_str("Elixir.Elixir"),
                        _ => {
                            let joined: Vec<&str> = slice[1..].iter().map(|p| p.as_ref()).collect();
                            f.write_str(&joined.join("."))
                        }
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
                    // Erlang modules: canonical-quoted BEAM atom (Erlang-form
                    // fallback per ADR 0021 v0.1).
                    let mut s = String::new();
                    push_atom_name(&mut s, atom.as_str());
                    f.write_str(&s)
                }
                ModuleRef::Elixir(parts) => {
                    // Elixir modules: canonical-quoted BEAM atom (Erlang-form
                    // fallback per ADR 0021 v0.1 -- no Gleam mapping). Routed
                    // through `push_atom_name` because dotted Elixir atoms
                    // tokenise as a variable unquoted.
                    let beam_atom = join_module_parts(parts.as_slice(), '.');
                    let mut s = String::new();
                    push_atom_name(&mut s, &beam_atom);
                    f.write_str(&s)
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
