//! Module reference rendering per dialect.

use std::fmt::{self, Write as _};

use erly_symbols::{ModuleRef, write_atom_name, write_joined_atom_name};

use crate::dialect::Dialect;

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
            // form is not a valid Erlang atom; the canonical atom writer
            // produces the correct `'Elixir.Foo.Bar'` form. The Erlang-atom
            // arm is routed through the same helper so atoms requiring quoting
            // (`'odd module'`, `'1.2.3'`) render correctly.
            match module {
                ModuleRef::Erlang(atom) => write_atom_name(f, atom.as_str()),
                ModuleRef::Elixir(parts) | ModuleRef::Gleam(parts) => {
                    write_joined_atom_name(f, parts.as_slice(), module_join_char(module))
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
                    write_atom_name(f, atom.as_str())
                }
                ModuleRef::Elixir(parts) => {
                    // Strip the leading `"Elixir"` and join with `.`, but keep
                    // the reserved `Elixir.Elixir...` prefix verbatim, exactly
                    // as Elixir's `Macro.inspect_atom` alias classification
                    // does (macro.ex: `Elixir.Elixir` and `"Elixir.Elixir." <> _
                    // render whole; `"Elixir." <> rest` renders `rest`):
                    // `["Elixir"]`                 -> `Elixir` (the bare module).
                    // `["Elixir", "Elixir"]`       -> `Elixir.Elixir` (reserved
                    //   child module; must not collapse to `"Elixir"` as that
                    //   conflates two distinct BEAM atoms per
                    //   elixir_module.erl:364-366).
                    // `["Elixir", "Elixir", "Foo"]` -> `Elixir.Elixir.Foo`
                    //   (reserved nested alias, prefix preserved).
                    // `["Elixir", "Foo", "Bar"]`   -> `Foo.Bar`.
                    let slice = parts.as_slice();
                    match slice {
                        // `["Elixir"]` is the bare module. An empty slice
                        // (outside the construction invariant) renders the
                        // bare prefix too, rather than indexing past the end.
                        [] => f.write_str("Elixir"),
                        [_only] => f.write_str("Elixir"),
                        [_, second, ..] if second.as_ref() == "Elixir" => {
                            // The reserved prefix stays: render the whole
                            // atom verbatim.
                            fmt_module_parts(f, slice, '.')
                        }
                        _ => fmt_module_parts(f, &slice[1..], '.'),
                    }
                }
                ModuleRef::Gleam(parts) => {
                    // Gleam modules have no Elixir alias; display as Elixir
                    // atom with quoting: `:"mod@sub"`.
                    f.write_str(":")?;
                    write_joined_atom_name(f, parts.as_slice(), '@')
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
                    write_atom_name(f, atom.as_str())
                }
                ModuleRef::Elixir(parts) => {
                    // Elixir modules: canonical-quoted BEAM atom (Erlang-form
                    // fallback per ADR 0021 v0.1 -- no Gleam mapping). Routed
                    // through the canonical atom writer because dotted Elixir
                    // atoms tokenise as a variable unquoted.
                    write_joined_atom_name(f, parts.as_slice(), '.')
                }
            }
        }
    }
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

/// The BEAM-atom join character for a given `ModuleRef` variant.
fn module_join_char(module: &ModuleRef) -> char {
    match module {
        ModuleRef::Erlang(_) => unreachable!("Erlang modules have no parts to join"),
        ModuleRef::Elixir(_) => '.',
        ModuleRef::Gleam(_) => '@',
    }
}
