//! Construct a [`crate::CompiledModule`] from a borrowed
//! [`rizer_beam_format::ParsedBeam`].
//!
//! Pulls the chunks the diff cares about (`ExpT`, `ImpT`, `Attr`,
//! `CInf`, `Dbgi`), decodes each, normalises the proplist-shaped
//! chunks into `Vec<(Atom, Term)>`, and parses absform out of
//! `Dbgi::Erlang` when present. Stripped binaries surface as
//! `abstract_form: None`.

use std::collections::BTreeSet;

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

    let behaviours = extract_behaviours(&attributes)?;
    let otp_release = extract_compile_info_string(&compile_info, "otp_release")?;
    let source = extract_compile_info_string(&compile_info, "source")?;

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
        behaviours,
        otp_release,
        source,
        abstract_form,
    })
}

/// Extract the set of declared behaviour modules from a decoded `Attr`
/// proplist, validating each `behaviour` / `behavior` entry's value
/// shape.
///
/// OTP's compiler emits behaviour attribute values as either a single
/// `Term::Atom(M)` or a proper list `[M]` of atoms. Per
/// `docs/stewardship/resilience.md`, decoders at a format boundary fail
/// loud on unexpected shapes; the previous behaviour (silently dropping
/// non-conforming values at diff time) hid wire-shape drift.
fn extract_behaviours(attributes: &[(Atom, Term)]) -> Result<BTreeSet<Atom>, BeamDiffError> {
    let mut out = BTreeSet::new();
    for (k, v) in attributes {
        let name = k.as_str();
        if name != "behaviour" && name != "behavior" {
            continue;
        }
        match v {
            Term::Atom(a) => {
                out.insert(a.clone());
            }
            Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                for e in elements {
                    match e {
                        Term::Atom(a) => {
                            out.insert(a.clone());
                        }
                        other => {
                            return Err(BeamDiffError::MalformedBehaviour {
                                got: describe_term(other),
                            });
                        }
                    }
                }
            }
            other => {
                return Err(BeamDiffError::MalformedBehaviour {
                    got: describe_term(other),
                });
            }
        }
    }
    Ok(out)
}

/// Extract a charlist-encoded compile-info string for `key` (currently
/// `otp_release` or `source`).
///
/// Returns `Ok(None)` when the key is absent from the proplist (some
/// BEAMs legitimately do not carry these keys). When present, the
/// value must be a charlist: `Term::Nil` or a proper `Term::List` of
/// non-negative integer codepoints that round-trip through
/// `char::from_u32`. Any other shape is a build-time error rather than
/// silently routed into the `other` catch-all -- the two cases
/// ("absent" vs. "present but malformed") were previously
/// indistinguishable.
///
/// Duplicate entries under the same key (not currently emitted by OTP)
/// are all validated; the first value's decoded form is returned.
fn extract_compile_info_string(
    compile_info: &[(Atom, Term)],
    key: &'static str,
) -> Result<Option<String>, BeamDiffError> {
    let mut first: Option<String> = None;
    for (k, v) in compile_info {
        if k.as_str() != key {
            continue;
        }
        let decoded =
            decode_charlist(v).ok_or_else(|| BeamDiffError::MalformedCompileInfoString {
                key,
                got: describe_term(v),
            })?;
        if first.is_none() {
            first = Some(decoded);
        }
    }
    Ok(first)
}

/// Decode an Erlang charlist `Term` into a `String`, or `None` when the
/// term is not a charlist.
///
/// `None` here is a *shape* check, not a tolerated absence -- callers
/// turn it into a typed error. OTP encodes string-valued compile-info
/// keys as charlists; binary-form strings (`<<"OTP-28">>`) are not the
/// canonical shape and would, if they ever appear, want a typed
/// difference rather than a silent fallback.
fn decode_charlist(t: &Term) -> Option<String> {
    let elements = match t {
        Term::Nil => return Some(String::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements,
        _ => return None,
    };
    let mut out = String::with_capacity(elements.len());
    for elem in elements {
        let codepoint: u32 = match elem {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => *n as u32,
            _ => return None,
        };
        out.push(char::from_u32(codepoint)?);
    }
    Some(out)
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

    // ---- extract_behaviours -------------------------------------------

    #[test]
    fn extract_behaviours_accepts_single_atom() {
        let attrs = vec![(
            known_atom("behaviour"),
            Term::Atom(known_atom("gen_server")),
        )];
        let set = extract_behaviours(&attrs).unwrap();
        assert!(set.contains(&known_atom("gen_server")));
    }

    #[test]
    fn extract_behaviours_accepts_atom_list() {
        let attrs = vec![(
            known_atom("behaviour"),
            Term::List {
                elements: vec![Term::Atom(known_atom("gen_server"))],
                tail: Box::new(Term::Nil),
            },
        )];
        let set = extract_behaviours(&attrs).unwrap();
        assert!(set.contains(&known_atom("gen_server")));
    }

    #[test]
    fn extract_behaviours_collapses_alternative_spelling() {
        let attrs = vec![
            (
                known_atom("behaviour"),
                Term::Atom(known_atom("supervisor")),
            ),
            (known_atom("behavior"), Term::Atom(known_atom("supervisor"))),
        ];
        let set = extract_behaviours(&attrs).unwrap();
        assert_eq!(set.len(), 1);
        assert!(set.contains(&known_atom("supervisor")));
    }

    #[test]
    fn extract_behaviours_rejects_non_atom_non_list_value() {
        // Previously: silently dropped at diff time via `_ => {}` arm
        // in behaviours_from_attributes. Now typed at build time.
        let attrs = vec![(known_atom("behaviour"), Term::SmallInteger(42))];
        let err = extract_behaviours(&attrs).unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedBehaviour {
                got: TermDescription::Integer(42),
            }
        ));
    }

    #[test]
    fn extract_behaviours_rejects_list_with_non_atom_element() {
        // A list containing a non-atom element used to be silently
        // filtered to "only the atoms"; the non-atom was lost. Now the
        // whole entry fails loud.
        let attrs = vec![(
            known_atom("behaviour"),
            Term::List {
                elements: vec![Term::Atom(known_atom("gen_server")), Term::SmallInteger(99)],
                tail: Box::new(Term::Nil),
            },
        )];
        let err = extract_behaviours(&attrs).unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedBehaviour {
                got: TermDescription::Integer(99),
            }
        ));
    }

    #[test]
    fn extract_behaviours_rejects_improper_list() {
        let attrs = vec![(
            known_atom("behaviour"),
            Term::List {
                elements: vec![Term::Atom(known_atom("gen_server"))],
                tail: Box::new(Term::Atom(known_atom("oops"))),
            },
        )];
        let err = extract_behaviours(&attrs).unwrap_err();
        // Improper list tail does not match the matches!(**tail, Term::Nil)
        // guard, so the outer Term::List arm falls through to the
        // catch-all `other =>` which describes the whole list shape.
        assert!(matches!(
            err,
            BeamDiffError::MalformedBehaviour {
                got: TermDescription::List { length: 1 },
            }
        ));
    }

    #[test]
    fn extract_behaviours_skips_unrelated_keys() {
        let attrs = vec![(known_atom("vsn"), Term::SmallInteger(1))];
        let set = extract_behaviours(&attrs).unwrap();
        assert!(set.is_empty());
    }

    // ---- extract_compile_info_string ----------------------------------

    fn charlist_term(s: &str) -> Term {
        let elements: Vec<Term> = s
            .chars()
            .map(|c| Term::SmallInteger(u8::try_from(u32::from(c)).unwrap_or(0)))
            .collect();
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }

    #[test]
    fn extract_compile_info_string_absent_key_is_none() {
        let info = vec![(known_atom("version"), Term::SmallInteger(1))];
        let v = extract_compile_info_string(&info, "otp_release").unwrap();
        assert_eq!(v, None);
    }

    #[test]
    fn extract_compile_info_string_decodes_charlist() {
        let info = vec![(known_atom("otp_release"), charlist_term("28"))];
        let v = extract_compile_info_string(&info, "otp_release").unwrap();
        assert_eq!(v.as_deref(), Some("28"));
    }

    #[test]
    fn extract_compile_info_string_decodes_nil_as_empty() {
        let info = vec![(known_atom("source"), Term::Nil)];
        let v = extract_compile_info_string(&info, "source").unwrap();
        assert_eq!(v.as_deref(), Some(""));
    }

    #[test]
    fn extract_compile_info_string_rejects_non_charlist_present_key() {
        // Previously: the `None` from charlist_to_string at diff time
        // silently routed the entry into `other`, indistinguishable
        // from any other key whose values just happen to differ. Now
        // a malformed value at a present key is a typed build-time
        // error.
        let info = vec![(known_atom("otp_release"), Term::SmallInteger(28))];
        let err = extract_compile_info_string(&info, "otp_release").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedCompileInfoString {
                key: "otp_release",
                got: TermDescription::Integer(28),
            }
        ));
    }

    #[test]
    fn extract_compile_info_string_rejects_charlist_with_non_int_element() {
        let info = vec![(
            known_atom("source"),
            Term::List {
                elements: vec![Term::Atom(known_atom("x"))],
                tail: Box::new(Term::Nil),
            },
        )];
        let err = extract_compile_info_string(&info, "source").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedCompileInfoString { key: "source", .. }
        ));
    }

    #[test]
    fn extract_compile_info_string_returns_first_occurrence() {
        let info = vec![
            (known_atom("otp_release"), charlist_term("27")),
            (known_atom("otp_release"), charlist_term("28")),
        ];
        let v = extract_compile_info_string(&info, "otp_release").unwrap();
        assert_eq!(v.as_deref(), Some("27"));
    }

    #[test]
    fn extract_compile_info_string_validates_all_occurrences() {
        // Duplicate entry where the second is malformed -- still fails
        // loud rather than passing because the first decoded.
        let info = vec![
            (known_atom("otp_release"), charlist_term("28")),
            (known_atom("otp_release"), Term::SmallInteger(99)),
        ];
        let err = extract_compile_info_string(&info, "otp_release").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedCompileInfoString {
                key: "otp_release",
                got: TermDescription::Integer(99),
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
