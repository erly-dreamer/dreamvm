//! Parse the `-deprecated(...)` module attribute.
//!
//! The Attr chunk is an ETF list of `{Key, Value}` tuples. We extract
//! entries where Key == `deprecated` and expand the value into a flat
//! set of `(function, arity)` pairs.
//!
//! Shapes understood (per OTP xref_base.erl:916-966):
//!
//!   `module`              -- all exports deprecated
//!   `[Spec, ...]`         -- a list of deprecation specs:
//!     `{F, A}`            -- deprecate F/A forever (DF flag 4)
//!     `{F, A, Tier}`      -- same but with tier next_version | next_major_release |
//!                            eventually | "string"
//!     `{'_', '_'}`        -- all exports deprecated
//!     `{F, '_'}`          -- all exports with function name F deprecated
//!                            (per xref_base.erl::depr_fa lines 948-955)
//!     `module`            -- all exports deprecated (legal inside list per OTP)
//!
//! v0.1 ignores the tier; all deprecated specs collapse into the same
//! `deprecated_functions` set (see scope doc Deferred section).
//!
//! Unrecognised spec entries are collected in a `bad` accumulator and
//! silently dropped -- matching OTP's `xref_base.erl::depr` lines 925-934
//! Bad accumulator behaviour. A single bad spec does not discard valid
//! deprecation data for the module.

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::error::XrefError;

/// Result of parsing a deprecated attribute value.
///
/// `good` contains recognised `(function, arity)` pairs; `bad` contains
/// human-readable descriptions of unrecognised specs that were silently
/// dropped (matching OTP's Bad accumulator in `xref_base.erl::depr`).
type DeprecatedParseResult = Result<(Vec<(Atom, u32)>, Vec<String>), XrefError>;

/// Expand the deprecated attribute value into `(good, bad)` pairs.
///
/// `exports` is the full set of exports for the module (needed when the
/// spec says "all exports deprecated"). The good list may contain
/// duplicates -- callers dedup as needed. The bad list contains
/// `(module, detail)` pairs for every unrecognised spec; callers decide
/// whether to surface them.
///
/// Only returns `Err(XrefError::BadDeprecatedAttribute)` when the
/// top-level structure itself is unrecognisable (e.g. the value is not
/// an atom, list, or nil). Individual unrecognised specs inside a list
/// are collected in the `bad` return value instead.
pub(crate) fn parse_deprecated(
    module: &Atom,
    value: &Term,
    exports: &[(Atom, u32)],
) -> DeprecatedParseResult {
    match value {
        // `module` atom -- all exports deprecated.
        Term::Atom(a) if a.as_str() == "module" => Ok((exports.to_vec(), Vec::new())),

        // A list of deprecation specs.
        Term::List { elements, tail } => {
            // Proper list tail must be Nil.
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(XrefError::BadDeprecatedAttribute {
                    module: module.clone(),
                    detail: format!("expected proper list, got improper tail: {tail:?}"),
                });
            }
            let mut good = Vec::new();
            let mut bad = Vec::new();
            for elem in elements {
                match parse_deprecated_spec(module, elem, exports) {
                    Ok(pairs) => good.extend(pairs),
                    Err(XrefError::BadDeprecatedAttribute { detail, .. }) => bad.push(detail),
                    Err(e) => return Err(e),
                }
            }
            Ok((good, bad))
        }

        // An empty list Nil is a valid (empty) deprecated value.
        Term::Nil => Ok((Vec::new(), Vec::new())),

        other => Err(XrefError::BadDeprecatedAttribute {
            module: module.clone(),
            detail: format!("unrecognised -deprecated value shape: {other:?}"),
        }),
    }
}

/// Parse one deprecation spec from the list.
fn parse_deprecated_spec(
    module: &Atom,
    spec: &Term,
    exports: &[(Atom, u32)],
) -> Result<Vec<(Atom, u32)>, XrefError> {
    match spec {
        // `module` atom inside a list -- all exports deprecated.
        Term::Atom(a) if a.as_str() == "module" => Ok(exports.to_vec()),

        Term::Tuple(elems) => {
            if elems.len() < 2 {
                return Err(XrefError::BadDeprecatedAttribute {
                    module: module.clone(),
                    detail: format!(
                        "deprecation spec tuple has {} element(s), expected 2 or 3: {spec:?}",
                        elems.len()
                    ),
                });
            }
            if elems.len() > 3 {
                return Err(XrefError::BadDeprecatedAttribute {
                    module: module.clone(),
                    detail: format!(
                        "deprecation spec tuple has {} elements, expected 2 or 3: {spec:?}",
                        elems.len()
                    ),
                });
            }

            // Position 0 is the function name or '_'.
            // Position 1 is the arity or '_'.
            // Position 2 (optional) is the tier atom/string -- v0.1 ignores it.

            let f = &elems[0];
            let a = &elems[1];

            // Wildcard handling per xref_base.erl::depr_fa lines 948-955.
            let f_is_wildcard = matches!(f, Term::Atom(at) if at.as_str() == "_");
            let a_is_wildcard = matches!(a, Term::Atom(at) if at.as_str() == "_");

            if f_is_wildcard && a_is_wildcard {
                // {'_', '_'} -- all exports deprecated.
                return Ok(exports.to_vec());
            }
            if a_is_wildcard {
                // {F, '_'} -- all exports with function name F deprecated.
                // xref_base.erl::depr_fa filters exports whose name matches F.
                let f_atom = match f {
                    Term::Atom(at) => at.as_str(),
                    _ => {
                        return Err(XrefError::BadDeprecatedAttribute {
                            module: module.clone(),
                            detail: format!(
                                "deprecation spec {spec:?}: F must be an atom when A is '_'"
                            ),
                        });
                    }
                };
                return Ok(exports
                    .iter()
                    .filter(|(name, _)| name.as_str() == f_atom)
                    .cloned()
                    .collect());
            }
            if f_is_wildcard {
                // {'_', A} where A is not '_' -- OTP xref_base.erl::depr_fa
                // falls through to undefined for this shape; treat as bad.
                return Err(XrefError::BadDeprecatedAttribute {
                    module: module.clone(),
                    detail: format!(
                        "deprecation spec {spec:?}: {{'_', A}} with concrete A is not supported by OTP xref"
                    ),
                });
            }

            // {F, A} or {F, A, Tier} -- explicit function name and arity.
            let func_atom = match f {
                Term::Atom(at) => at.clone(),
                other => {
                    return Err(XrefError::BadDeprecatedAttribute {
                        module: module.clone(),
                        detail: format!("deprecation spec function name is not an atom: {other:?}"),
                    });
                }
            };

            let arity_u32 = match a {
                Term::SmallInteger(n) => *n as u32,
                Term::Integer(n) if *n >= 0 => *n as u32,
                other => {
                    return Err(XrefError::BadDeprecatedAttribute {
                        module: module.clone(),
                        detail: format!(
                            "deprecation spec arity is not a non-negative integer: {other:?}"
                        ),
                    });
                }
            };

            // Tier at position 2 is intentionally ignored for v0.1.
            Ok(vec![(func_atom, arity_u32)])
        }

        other => Err(XrefError::BadDeprecatedAttribute {
            module: module.clone(),
            detail: format!("unrecognised deprecation spec shape: {other:?}"),
        }),
    }
}

/// Extract all deprecated `(function, arity)` pairs from a parsed-beam's
/// Attr chunk.
///
/// The Attr chunk is an ETF list of `{Key, Value}` tuples. Only tuples
/// where `Key == deprecated` are processed. The result is flattened and
/// deduped by the caller.
///
/// Unrecognised individual spec entries are silently dropped (matching
/// OTP's `xref_base.erl::depr` Bad-accumulator behaviour). Only a
/// fundamentally malformed top-level structure (non-list Attr body, or
/// a deprecated value that is neither atom, list, nor nil) returns `Err`.
pub(crate) fn deprecated_from_attr(
    module: &Atom,
    attr_term: &Term,
    exports: &[(Atom, u32)],
) -> Result<Vec<(Atom, u32)>, XrefError> {
    let entries = match attr_term {
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(XrefError::BadDeprecatedAttribute {
                    module: module.clone(),
                    detail: format!(
                        "Attr chunk is an improper list (tail: {:?}); expected a proper list of {{Key, Value}} pairs",
                        tail
                    ),
                });
            }
            elements.as_slice()
        }
        Term::Nil => return Ok(Vec::new()),
        other => {
            return Err(XrefError::BadDeprecatedAttribute {
                module: module.clone(),
                detail: format!("Attr chunk top-level term is not a list: {:?}", other),
            });
        }
    };

    let mut result = Vec::new();
    for entry in entries {
        if let Term::Tuple(kv) = entry
            && kv.len() == 2
            && let Term::Atom(key) = &kv[0]
            && key.as_str() == "deprecated"
        {
            let (good, _bad) = parse_deprecated(module, &kv[1], exports)?;
            result.extend(good);
        }
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// Internal unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_etf::Term;
    use rizer_symbols::Atom;

    fn a(s: &str) -> Atom {
        s.parse().unwrap()
    }
    fn at(s: &str) -> Term {
        Term::Atom(a(s))
    }
    fn sint(n: u8) -> Term {
        Term::SmallInteger(n)
    }
    fn proper_list(elems: Vec<Term>) -> Term {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
    fn t2(x: Term, y: Term) -> Term {
        Term::Tuple(vec![x, y])
    }
    fn t3(x: Term, y: Term, z: Term) -> Term {
        Term::Tuple(vec![x, y, z])
    }

    // sample exports list used in wildcard tests
    fn sample_exports() -> Vec<(Atom, u32)> {
        vec![(a("run"), 0), (a("legacy"), 0)]
    }

    #[test]
    fn parse_deprecated_simple_fa_pair() {
        let val = proper_list(vec![t2(at("f"), sint(0))]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert_eq!(good, vec![(a("f"), 0)]);
        assert!(bad.is_empty());
    }

    #[test]
    fn parse_deprecated_fa_with_tier_eventually() {
        let val = proper_list(vec![t3(at("f"), sint(0), at("eventually"))]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert_eq!(good, vec![(a("f"), 0)]);
        assert!(bad.is_empty());
    }

    #[test]
    fn parse_deprecated_fa_with_tier_next_version() {
        let val = proper_list(vec![t3(at("f"), sint(0), at("next_version"))]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert_eq!(good, vec![(a("f"), 0)]);
        assert!(bad.is_empty());
    }

    #[test]
    fn parse_deprecated_module_atom_expands_all_exports() {
        let exports = sample_exports();
        let val = at("module");
        let (good, bad) = parse_deprecated(&a("mod"), &val, &exports).unwrap();
        assert_eq!(good, exports);
        assert!(bad.is_empty());
    }

    #[test]
    fn parse_deprecated_wildcard_tuple_expands_all_exports() {
        let exports = sample_exports();
        let val = proper_list(vec![t2(at("_"), at("_"))]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &exports).unwrap();
        assert_eq!(good, exports);
        assert!(bad.is_empty());
    }

    #[test]
    fn parse_deprecated_module_inside_list_expands_all_exports() {
        let exports = sample_exports();
        let val = proper_list(vec![at("module")]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &exports).unwrap();
        assert_eq!(good, exports);
        assert!(bad.is_empty());
    }

    #[test]
    fn parse_deprecated_empty_list() {
        let val = Term::Nil;
        let (good, bad) = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert!(good.is_empty());
        assert!(bad.is_empty());
    }

    #[test]
    fn parse_deprecated_malformed_bad_atom_value() {
        // A bare non-"module" atom is malformed at the top level -- still an Err.
        let val = at("not_module");
        let err = parse_deprecated(&a("mod"), &val, &[]).unwrap_err();
        assert!(matches!(
            err,
            crate::error::XrefError::BadDeprecatedAttribute { .. }
        ));
    }

    // {F, '_'}: arity-wildcard -- matches all exports for function F.
    // OTP xref_base.erl::depr_fa lines 948-955.
    #[test]
    fn parse_deprecated_arity_wildcard_f_underscore() {
        let exports = vec![
            (a("f"), 0u32),
            (a("f"), 1u32),
            (a("f"), 2u32),
            (a("g"), 0u32),
        ];
        let val = proper_list(vec![t2(at("f"), at("_"))]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &exports).unwrap();
        let mut good_sorted = good.clone();
        good_sorted.sort();
        assert_eq!(
            good_sorted,
            vec![(a("f"), 0), (a("f"), 1), (a("f"), 2)],
            "expected f/0, f/1, f/2; got {good:?}"
        );
        assert!(bad.is_empty());
    }

    // {'_', A} with concrete A is not supported by OTP -- collected as bad, not an Err.
    #[test]
    fn parse_deprecated_wildcard_f_concrete_a_is_bad() {
        let val = proper_list(vec![t2(at("_"), sint(0))]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert!(good.is_empty(), "expected no good entries; got {good:?}");
        assert_eq!(bad.len(), 1, "expected one bad entry; got {bad:?}");
    }

    // One bad spec inside a list does not discard the good ones.
    #[test]
    fn parse_deprecated_collect_bad_continues_with_good() {
        let val = proper_list(vec![
            t2(at("f"), sint(0)),              // good: f/0
            Term::Tuple(vec![at("bad_spec")]), // bad: 1-tuple
            t2(at("g"), sint(1)),              // good: g/1
        ]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert_eq!(good, vec![(a("f"), 0), (a("g"), 1)]);
        assert_eq!(bad.len(), 1, "expected one bad entry; got {bad:?}");
    }

    #[test]
    fn parse_deprecated_malformed_1_tuple() {
        // 1-tuple is bad at the spec level; collected as bad, not top-level Err.
        let val = proper_list(vec![Term::Tuple(vec![at("f")])]);
        let (good, bad) = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert!(good.is_empty());
        assert_eq!(bad.len(), 1);
    }

    // ---------------------------------------------------------------------------
    // deprecated_from_attr -- malformed Attr top-level shapes
    // ---------------------------------------------------------------------------

    fn improper_list(elems: Vec<Term>, tail: Term) -> Term {
        Term::List {
            elements: elems,
            tail: Box::new(tail),
        }
    }

    // A well-formed Attr looks like: [{deprecated, Value}, {vsn, ...}]
    fn attr_with_deprecated(value: Term) -> Term {
        proper_list(vec![t2(at("deprecated"), value)])
    }

    #[test]
    fn deprecated_from_attr_non_list_top_level_errors() {
        // An integer at the top level of Attr is malformed; must error.
        let attr = Term::SmallInteger(42);
        let err = deprecated_from_attr(&a("mod"), &attr, &[]).unwrap_err();
        assert!(
            matches!(err, crate::error::XrefError::BadDeprecatedAttribute { .. }),
            "expected BadDeprecatedAttribute, got {err:?}"
        );
    }

    #[test]
    fn deprecated_from_attr_tuple_top_level_errors() {
        // A bare tuple is not a valid Attr list; must error.
        let attr = t2(at("deprecated"), at("module"));
        let err = deprecated_from_attr(&a("mod"), &attr, &[]).unwrap_err();
        assert!(
            matches!(err, crate::error::XrefError::BadDeprecatedAttribute { .. }),
            "expected BadDeprecatedAttribute, got {err:?}"
        );
    }

    #[test]
    fn deprecated_from_attr_improper_list_top_level_errors() {
        // An improper list as the Attr body is malformed; must error.
        let attr = improper_list(vec![t2(at("deprecated"), at("module"))], at("tail"));
        let err = deprecated_from_attr(&a("mod"), &attr, &[]).unwrap_err();
        assert!(
            matches!(err, crate::error::XrefError::BadDeprecatedAttribute { .. }),
            "expected BadDeprecatedAttribute, got {err:?}"
        );
    }

    #[test]
    fn deprecated_from_attr_nil_is_empty() {
        // Empty Attr list is valid.
        let attr = Term::Nil;
        let result = deprecated_from_attr(&a("mod"), &attr, &[]).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn deprecated_from_attr_extracts_deprecated_key() {
        // Normal case: [{deprecated, [{f, 0}]}, {vsn, ...}].
        let exports = vec![(a("f"), 0u32)];
        let attr = attr_with_deprecated(proper_list(vec![t2(at("f"), sint(0))]));
        let result = deprecated_from_attr(&a("mod"), &attr, &exports).unwrap();
        assert_eq!(result, vec![(a("f"), 0)]);
    }

    #[test]
    fn deprecated_from_attr_non_deprecated_keys_ignored() {
        // A well-formed Attr with no deprecated key yields empty.
        let attr = proper_list(vec![t2(at("vsn"), sint(1))]);
        let result = deprecated_from_attr(&a("mod"), &attr, &[]).unwrap();
        assert!(result.is_empty());
    }

    // One valid spec and one unrecognised spec in the same -deprecated list:
    // the valid one is processed and the unrecognised one is silently dropped.
    // Matches OTP xref_base.erl::depr Bad-accumulator behaviour (lines 925-934).
    #[test]
    fn deprecated_from_attr_collect_bad_continues_good() {
        let exports = vec![(a("f"), 0u32), (a("g"), 1u32)];
        let bad_spec = Term::Tuple(vec![at("oops")]); // 1-tuple: unrecognised
        let val = proper_list(vec![t2(at("f"), sint(0)), bad_spec]);
        let attr = attr_with_deprecated(val);
        let result = deprecated_from_attr(&a("mod"), &attr, &exports).unwrap();
        // f/0 is included; the 1-tuple is silently dropped.
        assert_eq!(result, vec![(a("f"), 0)]);
    }
}
