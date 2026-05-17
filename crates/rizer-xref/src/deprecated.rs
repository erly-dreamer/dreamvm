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
//!     `module`            -- all exports deprecated (legal inside list per OTP)
//!
//! v0.1 ignores the tier; all deprecated specs collapse into the same
//! `deprecated_functions` set (see scope doc Deferred section).

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::error::XrefError;

/// Expand the deprecated attribute value into `(function, arity)` pairs.
///
/// `exports` is the full set of exports for the module (needed when the
/// spec says "all exports deprecated"). The list is returned with possible
/// duplicates -- callers dedup as needed.
///
/// Returns `Err(XrefError::BadDeprecatedAttribute)` if any spec has an
/// unrecognised shape.
pub(crate) fn parse_deprecated(
    module: &Atom,
    value: &Term,
    exports: &[(Atom, u32)],
) -> Result<Vec<(Atom, u32)>, XrefError> {
    match value {
        // `module` atom -- all exports deprecated.
        Term::Atom(a) if a.as_str() == "module" => Ok(exports.to_vec()),

        // A list of deprecation specs.
        Term::List { elements, tail } => {
            // Proper list tail must be Nil.
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(XrefError::BadDeprecatedAttribute {
                    module: module.clone(),
                    detail: format!("expected proper list, got improper tail: {tail:?}"),
                });
            }
            let mut result = Vec::new();
            for elem in elements {
                let pairs = parse_deprecated_spec(module, elem, exports)?;
                result.extend(pairs);
            }
            Ok(result)
        }

        // An empty list Nil is a valid (empty) deprecated value.
        Term::Nil => Ok(Vec::new()),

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

            // {'_', '_'} -- all exports deprecated.
            let f_is_wildcard = matches!(f, Term::Atom(at) if at.as_str() == "_");
            let a_is_wildcard = matches!(a, Term::Atom(at) if at.as_str() == "_");

            if f_is_wildcard && a_is_wildcard {
                return Ok(exports.to_vec());
            }
            if f_is_wildcard || a_is_wildcard {
                // Mixed wildcard -- OTP xref does not support this shape.
                return Err(XrefError::BadDeprecatedAttribute {
                    module: module.clone(),
                    detail: format!(
                        "mixed wildcard in deprecation spec (only {{\\_, \\_}} is valid): {spec:?}"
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
/// Returns `Err` if any deprecated entry has an unrecognised shape.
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
            let pairs = parse_deprecated(module, &kv[1], exports)?;
            result.extend(pairs);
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
        let result = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert_eq!(result, vec![(a("f"), 0)]);
    }

    #[test]
    fn parse_deprecated_fa_with_tier_eventually() {
        let val = proper_list(vec![t3(at("f"), sint(0), at("eventually"))]);
        let result = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert_eq!(result, vec![(a("f"), 0)]);
    }

    #[test]
    fn parse_deprecated_fa_with_tier_next_version() {
        let val = proper_list(vec![t3(at("f"), sint(0), at("next_version"))]);
        let result = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert_eq!(result, vec![(a("f"), 0)]);
    }

    #[test]
    fn parse_deprecated_module_atom_expands_all_exports() {
        let exports = sample_exports();
        let val = at("module");
        let result = parse_deprecated(&a("mod"), &val, &exports).unwrap();
        assert_eq!(result, exports);
    }

    #[test]
    fn parse_deprecated_wildcard_tuple_expands_all_exports() {
        let exports = sample_exports();
        let val = proper_list(vec![t2(at("_"), at("_"))]);
        let result = parse_deprecated(&a("mod"), &val, &exports).unwrap();
        assert_eq!(result, exports);
    }

    #[test]
    fn parse_deprecated_module_inside_list_expands_all_exports() {
        let exports = sample_exports();
        let val = proper_list(vec![at("module")]);
        let result = parse_deprecated(&a("mod"), &val, &exports).unwrap();
        assert_eq!(result, exports);
    }

    #[test]
    fn parse_deprecated_empty_list() {
        let val = Term::Nil;
        let result = parse_deprecated(&a("mod"), &val, &[]).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn parse_deprecated_malformed_bad_atom_value() {
        let val = at("not_module");
        let err = parse_deprecated(&a("mod"), &val, &[]).unwrap_err();
        assert!(matches!(
            err,
            crate::error::XrefError::BadDeprecatedAttribute { .. }
        ));
    }

    #[test]
    fn parse_deprecated_malformed_mixed_wildcard() {
        let val = proper_list(vec![t2(at("_"), sint(0))]);
        let err = parse_deprecated(&a("mod"), &val, &[]).unwrap_err();
        assert!(matches!(
            err,
            crate::error::XrefError::BadDeprecatedAttribute { .. }
        ));
    }

    #[test]
    fn parse_deprecated_malformed_1_tuple() {
        let val = proper_list(vec![Term::Tuple(vec![at("f")])]);
        let err = parse_deprecated(&a("mod"), &val, &[]).unwrap_err();
        assert!(matches!(
            err,
            crate::error::XrefError::BadDeprecatedAttribute { .. }
        ));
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
}
