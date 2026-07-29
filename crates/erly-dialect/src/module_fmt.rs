//! Module reference rendering per dialect.

use std::fmt::{self, Write as _};

use erly_symbols::{ModuleRef, push_atom_name};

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
            match module {
                ModuleRef::Erlang(atom) => fmt_atom(f, atom.as_str()),
                ModuleRef::Elixir(parts) | ModuleRef::Gleam(parts) => {
                    let beam_atom = join_module_parts(parts.as_slice(), module_join_char(module));
                    fmt_atom(f, &beam_atom)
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
                        _ => fmt_module_parts(f, &slice[1..], '.'),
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
                    fmt_module_parts(f, parts.as_slice(), '/')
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
    let capacity = parts.iter().map(|part| part.len()).sum::<usize>()
        + parts.len().saturating_sub(1) * sep.len_utf8();
    let mut joined = String::with_capacity(capacity);
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            joined.push(sep);
        }
        joined.push_str(part);
    }
    joined
}

fn fmt_module_parts(
    f: &mut fmt::Formatter<'_>,
    parts: &[std::sync::Arc<str>],
    sep: char,
) -> fmt::Result {
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            f.write_char(sep)?;
        }
        f.write_str(part)?;
    }
    Ok(())
}

fn fmt_atom(f: &mut fmt::Formatter<'_>, atom: &str) -> fmt::Result {
    let mut rendered = String::new();
    push_atom_name(&mut rendered, atom);
    f.write_str(&rendered)
}

pub(crate) fn module_atom_string(module: &ModuleRef) -> String {
    match module {
        ModuleRef::Erlang(atom) => atom.as_str().to_owned(),
        ModuleRef::Elixir(parts) => join_module_parts(parts.as_slice(), '.'),
        ModuleRef::Gleam(parts) => join_module_parts(parts.as_slice(), '@'),
    }
}

/// The BEAM-atom join character for a given `ModuleRef` variant.
fn module_join_char(module: &ModuleRef) -> char {
    match module {
        ModuleRef::Erlang(_) => unreachable!("Erlang modules have no parts to join"),
        ModuleRef::Elixir(_) => '.',
        ModuleRef::Gleam(_) => '@',
    }
}
