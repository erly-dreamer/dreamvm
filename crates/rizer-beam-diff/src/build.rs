//! Construct a [`crate::CompiledModule`] from a borrowed
//! [`rizer_beam_format::ParsedBeam`].
//!
//! Pulls the chunks the diff cares about (`ExpT`, `ImpT`, `Attr`,
//! `CInf`, `Dbgi`), decodes each, normalises the proplist-shaped
//! chunks into `Vec<(Atom, Term)>`, and parses absform out of
//! `Dbgi::Erlang` when present. Stripped binaries surface as
//! `abstract_form: None`.

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_erl_ast::{Anno, parse_forms};
use rizer_etf::{Term, describe_term};
use rizer_symbols::{Atom, ModuleRef};

use crate::error::BeamDiffError;
use crate::types::CompiledModule;

/// See [`crate::from_parsed_beam`] for the public-surface contract.
pub(crate) fn from_parsed_beam(parsed: &ParsedBeam<'_>) -> Result<CompiledModule, BeamDiffError> {
    // The first atom-table entry is the module atom by BEAM
    // convention; AtU8 indices are 1-based and `atoms[0]` is the
    // module reference. A populated atom table is expected for any
    // valid BEAM `rizer-beam-format` accepts; the empty case is
    // representable but rare (typed instead of panicked).
    let atoms = parsed.atoms();
    let module_atom = match atoms.first() {
        Some(a) => a.clone(),
        None => {
            return Err(BeamDiffError::MissingModuleAtom {
                anno: Box::new(Anno::default()),
            });
        }
    };
    let module = ModuleRef::from_atom(&module_atom);

    let exports = parsed.exports()?;
    let imports = parsed.imports()?;

    let attributes = match parsed.attributes() {
        Some(r) => decode_proplist(r?, "Attr")?,
        None => Vec::new(),
    };
    let compile_info = match parsed.compile_info() {
        Some(r) => decode_proplist(r?, "CInf")?,
        None => Vec::new(),
    };

    // Dbgi: only the Erlang variant carries a parseable absform.
    // Stripped binaries (`Empty`), encrypted, Elixir, and other
    // backends all degrade to `abstract_form: None`. The diff then
    // simply skips its absform side.
    let abstract_form = match parsed.dbgi() {
        Some(r) => match r? {
            DebugInfo::Erlang { abstract_code, .. } => {
                let module = parse_forms(abstract_code)?;
                Some(module.forms)
            }
            DebugInfo::Elixir { .. }
            | DebugInfo::Other { .. }
            | DebugInfo::Encrypted { .. }
            | DebugInfo::Empty => None,
        },
        None => None,
    };

    Ok(CompiledModule {
        module,
        exports,
        imports,
        attributes,
        compile_info,
        abstract_form,
    })
}

/// Decode an OTP proplist `Term` into `Vec<(Atom, Term)>`.
///
/// OTP's `Attr` and `CInf` chunks are encoded as proper lists of
/// `{atom(), Value}` 2-tuples (sometimes the value is itself a list
/// of forms; we keep it as a single `Term`). Reference:
/// `lib/stdlib/src/beam_lib.erl::beam_a/2` and
/// `lib/compiler/src/compile.erl` for how OTP itself emits these.
///
/// Non-conforming inputs fail loud with [`BeamDiffError::MalformedProplist`]:
/// per `docs/stewardship/resilience.md`, decoders at a format boundary do
/// not coerce. The previous lenient behaviour (silent fallback for non-list
/// containers, improper-list tail drop, non-2-tuple skip, non-atom-key
/// skip) hid wire-shape drift -- consumers saw a partially-decoded
/// proplist with no signal that anything was missing.
pub(crate) fn decode_proplist(
    term: Term,
    chunk: &'static str,
) -> Result<Vec<(Atom, Term)>, BeamDiffError> {
    let elements = match term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => {
            // Improper lists are not a shape OTP's compiler emits for
            // these chunks; surface as malformed rather than silently
            // dropping the tail.
            if !matches!(*tail, Term::Nil) {
                return Err(BeamDiffError::MalformedProplist {
                    chunk,
                    got: describe_term(&tail),
                });
            }
            elements
        }
        other => {
            return Err(BeamDiffError::MalformedProplist {
                chunk,
                got: describe_term(&other),
            });
        }
    };

    let mut out: Vec<(Atom, Term)> = Vec::with_capacity(elements.len());
    for elem in elements {
        let parts = match elem {
            Term::Tuple(parts) if parts.len() == 2 => parts,
            other => {
                return Err(BeamDiffError::MalformedProplist {
                    chunk,
                    got: describe_term(&other),
                });
            }
        };
        let mut iter = parts.into_iter();
        let key_term = iter.next().expect("len == 2 above");
        let key = match key_term {
            Term::Atom(a) => a,
            other => {
                return Err(BeamDiffError::MalformedProplist {
                    chunk,
                    got: describe_term(&other),
                });
            }
        };
        let value = iter.next().expect("len == 2 above");
        out.push((key, value));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_etf::TermDescription;
    use rizer_symbols::Atom;

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    #[test]
    fn decode_proplist_accepts_nil() {
        let v = decode_proplist(Term::Nil, "Attr").unwrap();
        assert!(v.is_empty());
    }

    #[test]
    fn decode_proplist_accepts_well_formed_list() {
        let term = Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(known_atom("vsn")),
                Term::SmallInteger(1),
            ])],
            tail: Box::new(Term::Nil),
        };
        let v = decode_proplist(term, "Attr").unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0.as_str(), "vsn");
    }

    #[test]
    fn decode_proplist_rejects_non_list_container() {
        // Previously a bare tuple was treated as a one-element proplist.
        // That coerced a non-list container into a proplist view; now we
        // fail loud with a typed error carrying the term shape.
        let term = Term::Tuple(vec![Term::Atom(known_atom("vsn")), Term::SmallInteger(1)]);
        let err = decode_proplist(term, "Attr").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedProplist {
                chunk: "Attr",
                got: TermDescription::Tuple(2),
            }
        ));
    }

    #[test]
    fn decode_proplist_rejects_improper_list_tail() {
        // The dangling tail used to be silently dropped.
        let term = Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(known_atom("vsn")),
                Term::SmallInteger(1),
            ])],
            tail: Box::new(Term::Atom(known_atom("oops"))),
        };
        let err = decode_proplist(term, "CInf").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedProplist {
                chunk: "CInf",
                got: TermDescription::Atom(_),
            }
        ));
    }

    #[test]
    fn decode_proplist_rejects_non_two_tuple_entry() {
        // Previously skipped via `_ => continue` -- now typed error.
        let term = Term::List {
            elements: vec![Term::SmallInteger(7)],
            tail: Box::new(Term::Nil),
        };
        let err = decode_proplist(term, "Attr").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedProplist {
                chunk: "Attr",
                got: TermDescription::Integer(7),
            }
        ));
    }

    #[test]
    fn decode_proplist_rejects_non_atom_key() {
        // Previously the entry was silently dropped on non-atom key.
        let term = Term::List {
            elements: vec![Term::Tuple(vec![
                Term::SmallInteger(99),
                Term::Atom(known_atom("value")),
            ])],
            tail: Box::new(Term::Nil),
        };
        let err = decode_proplist(term, "Attr").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedProplist {
                chunk: "Attr",
                got: TermDescription::Integer(99),
            }
        ));
    }
}
