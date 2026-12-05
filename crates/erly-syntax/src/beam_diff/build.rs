//! Construct a [`crate::beam_diff::CompiledModule`] from a borrowed
//! [`erly_beam::ParsedBeam`].
//!
//! Pulls the chunks the diff cares about (`ExpT`, `ImpT`, `Attr`,
//! `CInf`, `Dbgi`), decodes each, normalises the proplist-shaped
//! chunks into `Vec<(Atom, Term)>`, and parses absform out of
//! `Dbgi::Erlang` when present. Stripped binaries surface as
//! `abstract_form: None`.

use std::collections::BTreeSet;

use crate::erl_ast::{Anno, parse_forms};
use erly_beam::{DebugInfo, ParsedBeam};
use erly_etf::{Term, decode_string, describe_term};
use erly_symbols::{Atom, ModuleRef};

use crate::beam_diff::error::BeamDiffError;
use crate::beam_diff::types::CompiledModule;

/// See [`crate::beam_diff::from_parsed_beam`] for the public-surface contract.
pub(crate) fn from_parsed_beam(parsed: &ParsedBeam<'_>) -> Result<CompiledModule, BeamDiffError> {
    // The first atom-table entry is the module atom by BEAM
    // convention; AtU8 indices are 1-based and `atoms[0]` is the
    // module reference. A populated atom table is expected for any
    // valid BEAM `erly-beam` accepts; the empty case is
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
    let compiler_version = extract_compile_info_string(&compile_info, "version")?;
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
        compiler_version,
        source,
        abstract_form,
    })
}

/// Extract the set of declared behaviour modules from a decoded `Attr`
/// proplist, validating each `behaviour` / `behavior` entry's value
/// shape.
///
/// OTP's compiler emits behaviour attribute values as either a single
/// `Term::Atom(M)` or a proper list `[M]` of atoms, where `[]`
/// (`Term::Nil`) is the empty list. Anything else is wire-shape drift
/// and fails loud with a typed error.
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
            Term::Nil => {}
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
/// `version` or `source`).
///
/// Returns `Ok(None)` when the key is absent from the proplist (some
/// BEAMs legitimately do not carry these keys). When present, the
/// value must be a charlist: `Term::Nil` or a proper `Term::List` of
/// non-negative integer codepoints that round-trip through
/// `char::from_u32`. Any other shape is a build-time error, keeping
/// "key absent" and "key present but malformed" distinguishable in the
/// diff output.
///
/// Duplicate entries under the same key are all validated; the first
/// value's decoded form is returned.
///
/// The charlist walk itself is `erly_etf::decode_string`. That helper
/// also accepts `Term::Binary`, which this function does not: OTP
/// encodes these keys as `string()`, and silently equating `"1.2.3"`
/// with `<<"1.2.3">>` would hide a real difference between two BEAMs.
/// The binary shape is screened out before the helper runs.
fn extract_compile_info_string(
    compile_info: &[(Atom, Term)],
    key: &'static str,
) -> Result<Option<String>, BeamDiffError> {
    let mut first: Option<String> = None;
    for (k, v) in compile_info {
        if k.as_str() != key {
            continue;
        }
        let malformed = || BeamDiffError::MalformedCompileInfoString {
            key,
            got: describe_term(v),
        };
        if matches!(v, Term::Binary(_)) {
            return Err(malformed());
        }
        let decoded = decode_string(v).map_err(|_| malformed())?;
        if first.is_none() {
            first = Some(decoded);
        }
    }
    Ok(first)
}

/// Decode an OTP proplist `Term` into `Vec<(Atom, Term)>`.
///
/// OTP's `Attr` and `CInf` chunks are encoded as proper lists of
/// `{atom(), Value}` 2-tuples (sometimes the value is itself a list
/// of forms; we keep it as a single `Term`). Reference:
/// `lib/stdlib/src/beam_lib.erl::attributes/1` (line 1173,
/// including the `keysort/2` that this crate deliberately does
/// not perform) and `lib/compiler/src/compile.erl` for how OTP
/// itself emits these.
///
/// Non-conforming inputs fail loud with [`BeamDiffError::MalformedProplist`]:
/// decoders at a format boundary do not coerce unexpected shapes.
pub(crate) fn decode_proplist(
    mut term: Term,
    chunk: &'static str,
) -> Result<Vec<(Atom, Term)>, BeamDiffError> {
    let elements = match &mut term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => {
            // Improper lists are not a shape OTP's compiler emits for
            // these chunks; surface as malformed rather than silently
            // dropping the tail.
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(BeamDiffError::MalformedProplist {
                    chunk,
                    got: describe_term(tail),
                });
            }
            std::mem::take(elements)
        }
        other => {
            return Err(BeamDiffError::MalformedProplist {
                chunk,
                got: describe_term(other),
            });
        }
    };

    let mut out: Vec<(Atom, Term)> = Vec::with_capacity(elements.len());
    for mut elem in elements {
        let parts = match &mut elem {
            Term::Tuple(parts) if parts.len() == 2 => std::mem::take(parts),
            _ => {
                return Err(BeamDiffError::MalformedProplist {
                    chunk,
                    got: describe_term(&elem),
                });
            }
        };
        let mut iter = parts.into_iter();
        let key_term = iter.next().expect("len == 2 above");
        let key = match &key_term {
            Term::Atom(a) => a.clone(),
            other => {
                return Err(BeamDiffError::MalformedProplist {
                    chunk,
                    got: describe_term(other),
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
    use erly_etf::TermDescription;
    use erly_symbols::Atom;

    #[test]
    fn decode_proplist_accepts_nil() {
        let v = decode_proplist(Term::Nil, "Attr").unwrap();
        assert!(v.is_empty());
    }

    #[test]
    fn decode_proplist_accepts_well_formed_list() {
        let term = Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(Atom::known("vsn")),
                Term::SmallInteger(1),
            ])],
            tail: Box::new(Term::Nil),
        };
        let v = decode_proplist(term, "Attr").unwrap();
        assert_eq!(v, vec![(Atom::known("vsn"), Term::SmallInteger(1),)]);
    }

    #[test]
    fn decode_proplist_rejects_non_list_container() {
        // Previously a bare tuple was treated as a one-element proplist.
        // That coerced a non-list container into a proplist view; now we
        // fail loud with a typed error carrying the term shape.
        let term = Term::Tuple(vec![Term::Atom(Atom::known("vsn")), Term::SmallInteger(1)]);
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
                Term::Atom(Atom::known("vsn")),
                Term::SmallInteger(1),
            ])],
            tail: Box::new(Term::Atom(Atom::known("oops"))),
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
            Atom::known("behaviour"),
            Term::Atom(Atom::known("gen_server")),
        )];
        let set = extract_behaviours(&attrs).unwrap();
        assert!(set.contains(&Atom::known("gen_server")));
    }

    #[test]
    fn extract_behaviours_accepts_atom_list() {
        let attrs = vec![(
            Atom::known("behaviour"),
            Term::List {
                elements: vec![Term::Atom(Atom::known("gen_server"))],
                tail: Box::new(Term::Nil),
            },
        )];
        let set = extract_behaviours(&attrs).unwrap();
        assert!(set.contains(&Atom::known("gen_server")));
    }

    #[test]
    fn extract_behaviours_collapses_alternative_spelling() {
        // Each spelling contributes its own module and one entry repeats,
        // so ignoring either spelling loses a module and the set semantics
        // stay visible.
        let attrs = vec![
            (
                Atom::known("behaviour"),
                Term::Atom(Atom::known("gen_server")),
            ),
            (
                Atom::known("behavior"),
                Term::Atom(Atom::known("supervisor")),
            ),
            (
                Atom::known("behaviour"),
                Term::Atom(Atom::known("gen_server")),
            ),
        ];
        let set = extract_behaviours(&attrs).unwrap();
        assert_eq!(set.len(), 2);
        assert!(set.contains(&Atom::known("gen_server")));
        assert!(set.contains(&Atom::known("supervisor")));
    }

    #[test]
    fn extract_behaviours_rejects_non_atom_non_list_value() {
        // Previously: silently dropped at diff time via `_ => {}` arm
        // in behaviours_from_attributes. Now typed at build time.
        let attrs = vec![(Atom::known("behaviour"), Term::SmallInteger(42))];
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
            Atom::known("behaviour"),
            Term::List {
                elements: vec![
                    Term::Atom(Atom::known("gen_server")),
                    Term::SmallInteger(99),
                ],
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
            Atom::known("behaviour"),
            Term::List {
                elements: vec![Term::Atom(Atom::known("gen_server"))],
                tail: Box::new(Term::Atom(Atom::known("oops"))),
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
        let attrs = vec![(Atom::known("vsn"), Term::SmallInteger(1))];
        let set = extract_behaviours(&attrs).unwrap();
        assert!(set.is_empty());
    }

    // ---- extract_compile_info_string ----------------------------------

    fn charlist_term(s: &str) -> Term {
        // OTP charlists are lists of full Unicode scalars: code points
        // above 255 are plain integers, never truncated (the non-ASCII
        // extraction test constructs the same shape directly).
        let elements: Vec<Term> = s
            .chars()
            .map(|c| match u8::try_from(u32::from(c)) {
                Ok(byte) => Term::SmallInteger(byte),
                Err(_) => Term::Integer(i32::try_from(u32::from(c)).expect("scalar fits i32")),
            })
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
    fn charlist_term_encodes_non_ascii_scalars_whole() {
        // The helper must not replace scalars outside u8 with 0: OTP
        // charlists carry full code points as plain integers. The
        // second scalar (U+00E9) fits u8; the third (U+03BB, 955) does
        // not, so narrowing to u8 would zero it and fail this test.
        let term = charlist_term("caf\u{e9}\u{03bb}");
        let Term::List { elements, tail } = &term else {
            panic!("expected a proper list term");
        };
        assert!(matches!(tail.as_ref(), Term::Nil));
        let scalars: Vec<i64> = elements
            .iter()
            .map(|el| match el {
                Term::SmallInteger(b) => i64::from(*b),
                Term::Integer(i) => i64::from(*i),
                other => panic!("unexpected charlist element: {other:?}"),
            })
            .collect();
        assert_eq!(scalars, vec![99, 97, 102, 233, 955]);
    }

    #[test]
    fn extract_compile_info_string_absent_key_is_none() {
        let info = vec![(Atom::known("source"), Term::SmallInteger(1))];
        let v = extract_compile_info_string(&info, "version").unwrap();
        assert_eq!(v, None);
    }

    #[test]
    fn extract_compile_info_string_decodes_charlist() {
        // The value carries a scalar above U+00FF (U+03BB, 955) so a
        // u8-narrowing regression in the decode would substitute 0 and
        // fail the equality.
        let info = vec![(Atom::known("version"), charlist_term("8.5\u{03bb}"))];
        let v = extract_compile_info_string(&info, "version").unwrap();
        assert_eq!(v.as_deref(), Some("8.5\u{03bb}"));
    }

    #[test]
    fn extract_compile_info_string_decodes_nil_as_empty() {
        let info = vec![(Atom::known("source"), Term::Nil)];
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
        let info = vec![(Atom::known("version"), Term::SmallInteger(8))];
        let err = extract_compile_info_string(&info, "version").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedCompileInfoString {
                key: "version",
                got: TermDescription::Integer(8),
            }
        ));
    }

    #[test]
    fn extract_compile_info_string_rejects_binary_string() {
        // `erly_etf::decode_string` accepts a UTF-8 binary as a string;
        // this call site deliberately does not. OTP encodes `version` and
        // `source` as `string()`, so accepting `<<"8.5">>` would make it
        // compare equal to `"8.5"` and hide a real difference between two
        // BEAMs.
        let info = vec![(Atom::known("version"), Term::Binary(b"8.5".to_vec()))];
        let err = extract_compile_info_string(&info, "version").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedCompileInfoString { key: "version", .. }
        ));
    }

    #[test]
    fn extract_compile_info_string_decodes_non_ascii_codepoints() {
        // OTP stores `source` as a list of code points, not UTF-8 bytes:
        // `/tmp/caf\u{e9}.erl` puts the single integer 233 in the
        // charlist (verified with `beam_lib:chunks(File, [compile_info])`
        // on OTP 29).
        let path = "/tmp/caf\u{e9}.erl";
        let info = vec![(
            Atom::known("source"),
            Term::List {
                elements: path
                    .chars()
                    .map(|c| Term::Integer(u32::from(c) as i32))
                    .collect(),
                tail: Box::new(Term::Nil),
            },
        )];
        let v = extract_compile_info_string(&info, "source").unwrap();
        assert_eq!(v.as_deref(), Some(path));
    }

    #[test]
    fn extract_compile_info_string_rejects_charlist_with_non_int_element() {
        let info = vec![(
            Atom::known("source"),
            Term::List {
                elements: vec![Term::Atom(Atom::known("x"))],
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
            (Atom::known("version"), charlist_term("8.4")),
            (Atom::known("version"), charlist_term("8.5")),
        ];
        let v = extract_compile_info_string(&info, "version").unwrap();
        assert_eq!(v.as_deref(), Some("8.4"));
    }

    #[test]
    fn extract_compile_info_string_validates_all_occurrences() {
        // Duplicate entry where the second is malformed -- still fails
        // loud rather than passing because the first decoded.
        let info = vec![
            (Atom::known("version"), charlist_term("8.5")),
            (Atom::known("version"), Term::SmallInteger(99)),
        ];
        let err = extract_compile_info_string(&info, "version").unwrap_err();
        assert!(matches!(
            err,
            BeamDiffError::MalformedCompileInfoString {
                key: "version",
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
                Term::Atom(Atom::known("value")),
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

#[cfg(test)]
mod behaviour_value_tests {
    use super::*;

    #[test]
    fn empty_behaviour_list_is_accepted() {
        // `[]` is `Term::Nil`, a proper list with no elements, not
        // wire-shape drift.
        let attrs = vec![(Atom::known("behaviour"), Term::Nil)];
        let got = extract_behaviours(&attrs).expect("empty behaviour list decodes");
        assert!(got.is_empty());
    }

    #[test]
    fn non_list_non_atom_behaviour_value_still_fails() {
        let attrs = vec![(Atom::known("behaviour"), Term::SmallInteger(7))];
        assert!(matches!(
            extract_behaviours(&attrs),
            Err(BeamDiffError::MalformedBehaviour { .. })
        ));
    }
}
