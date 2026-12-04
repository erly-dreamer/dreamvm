//! Callback-surface extraction: walks `-callback` forms and the
//! `-optional_callbacks` wild attribute.

use crate::erl_ast::{Form, FunRef, Module, SpecTarget};
use erly_etf::{BigInt, Sign, Term};

use crate::behaviours::types::{CallbackDecl, CallbackSurface};

/// Extract the callback surface declared by `behaviour_module`.
///
/// Walks `Form::Spec { target: SpecTarget::Callback, .. }` entries for
/// the declared callbacks, and `Form::WildAttribute { name: "optional_callbacks", .. }`
/// for the optional set. Multiple `-optional_callbacks` declarations are merged.
/// A malformed `-optional_callbacks` list (any element not a `{Atom, NonNegInt}`
/// 2-tuple, or the value itself not a list) is dropped wholesale, mirroring
/// OTP's `erl_lint:optional_callbacks/3` (`% ignore others`).
pub(crate) fn extract(behaviour_module: &Module) -> CallbackSurface {
    let mut callbacks: Vec<CallbackDecl> = Vec::new();
    let mut optional: Vec<FunRef> = Vec::new();

    for form in &behaviour_module.forms {
        match form {
            Form::Spec {
                target: SpecTarget::Callback,
                name,
                arity,
                clauses,
                ..
            } => {
                callbacks.push(CallbackDecl {
                    name: name.clone(),
                    arity: *arity,
                    clauses: clauses.clone(),
                });
            }
            Form::WildAttribute { name, value, .. } if name.as_str() == "optional_callbacks" => {
                decode_optional_callbacks(value, &mut optional);
            }
            _ => {}
        }
    }

    CallbackSurface {
        behaviour: behaviour_module.name.clone(),
        callbacks,
        optional,
    }
}

/// Decode the value term from `-optional_callbacks([Name/Arity, ...])`.
///
/// The value is a Nil-terminated sequence of `{Atom, Integer}` 2-tuples in
/// the canonical fun-reference shape used by OTP. The public extraction
/// entry point accepts caller-owned modules, so a proper list spelled
/// across several cons segments is traversed; any non-Nil tail is improper
/// and the whole value is dropped, mirroring
/// `erl_lint:optional_callbacks/3` (`% ignore others`).
///
/// If any element fails to decode, the entire list is dropped (nothing
/// appended to `out`).
fn decode_optional_callbacks(value: &Term, out: &mut Vec<FunRef>) {
    let mut elements = Vec::new();
    let mut current = value;
    loop {
        match current {
            Term::List {
                elements: seg,
                tail,
            } => {
                elements.extend(seg.iter());
                current = tail;
            }
            Term::Nil => break,
            _ => return, // improper tail: not a proper list; drop wholesale
        }
    }

    // Atomic decode: short-circuits to None on first bad element; only
    // append to `out` if every element decoded successfully.
    if let Some(decoded) = elements
        .into_iter()
        .map(decode_fun_ref_tuple)
        .collect::<Option<Vec<FunRef>>>()
    {
        out.extend(decoded);
    }
}

/// Decode a `{Atom, Integer}` 2-tuple into a `FunRef`.
///
/// Returns `None` for any shape that doesn't match the expected pattern.
fn decode_fun_ref_tuple(term: &Term) -> Option<FunRef> {
    let Term::Tuple(elems) = term else {
        return None;
    };
    if elems.len() != 2 {
        return None;
    }
    let Term::Atom(name) = &elems[0] else {
        return None;
    };
    let arity = match &elems[1] {
        Term::SmallInteger(n) => u32::from(*n),
        Term::Integer(n) if *n >= 0 => *n as u32,
        Term::BigInt(big) => bigint_arity(big)?,
        _ => return None,
    };
    Some(FunRef {
        name: name.clone(),
        arity,
    })
}

/// The value of a `BigInt` as `u32` when it is a non-negative integer
/// that fits.
///
/// The value decides, not the stored width: high zero digits are
/// ignored, and a negative zero reads as zero. `None` for a genuinely
/// negative value or one above `u32::MAX`.
fn bigint_arity(b: &BigInt) -> Option<u32> {
    let significant = b.digits.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
    let digits = &b.digits[..significant];
    if digits.len() > 4 {
        return None;
    }
    let mag = digits
        .iter()
        .enumerate()
        .fold(0u32, |v, (i, &d)| v | (u32::from(d) << (i * 8)));
    match b.sign {
        Sign::Positive => Some(mag),
        Sign::Negative => (mag == 0).then_some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn a(s: &str) -> Atom {
        s.parse().expect("valid atom")
    }

    fn valid_funref_tuple(name: &str, arity: u8) -> Term {
        Term::Tuple(vec![Term::Atom(a(name)), Term::SmallInteger(arity)])
    }

    /// `erl_lint:optional_callbacks/3` and
    /// `erl_internal:get_optional_callbacks/1` both gate on `is_fa_list/1`,
    /// which returns false the moment any element fails. The whole list is
    /// then discarded. A list of [valid, bad, valid] produces an empty
    /// optional set, not [valid, valid].
    ///
    /// `erl_lint:is_fa_list/1` also returns `false` for any improper tail
    /// (when the list tail is not `[]`); `optional_callbacks/3` then
    /// discards the whole attribute rather than extracting the proper
    /// prefix.
    #[test]
    fn decode_optional_callbacks_drops_improper_list_wholesale() {
        let value = Term::List {
            elements: vec![valid_funref_tuple("init", 1)],
            tail: Box::new(Term::Atom(a("end_of_list"))), // improper tail
        };
        let mut out: Vec<FunRef> = Vec::new();
        decode_optional_callbacks(&value, &mut out);
        assert!(
            out.is_empty(),
            "improper list must drop the whole attribute (got {} entries)",
            out.len()
        );
    }

    #[test]
    fn decode_optional_callbacks_drops_entire_list_on_malformed_element() {
        let value = Term::List {
            elements: vec![
                valid_funref_tuple("init", 1),
                Term::Atom(a("not_a_funref")), // malformed
                valid_funref_tuple("terminate", 2),
            ],
            tail: Box::new(Term::Nil),
        };
        let mut out: Vec<FunRef> = Vec::new();
        decode_optional_callbacks(&value, &mut out);
        assert!(
            out.is_empty(),
            "malformed element must drop the whole list (got {} entries)",
            out.len()
        );
    }

    #[test]
    fn decode_optional_callbacks_accepts_fully_valid_list() {
        let value = Term::List {
            elements: vec![
                valid_funref_tuple("init", 1),
                valid_funref_tuple("terminate", 2),
                valid_funref_tuple("handle_info", 2),
            ],
            tail: Box::new(Term::Nil),
        };
        let mut out: Vec<FunRef> = Vec::new();
        decode_optional_callbacks(&value, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].name.as_str(), "init");
        assert_eq!(out[0].arity, 1);
        assert_eq!(out[1].name.as_str(), "terminate");
        assert_eq!(out[1].arity, 2);
        assert_eq!(out[2].name.as_str(), "handle_info");
        assert_eq!(out[2].arity, 2);
    }

    #[test]
    fn decode_optional_callbacks_accepts_bigint_arity_that_fits() {
        let value = Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(a("init")),
                Term::BigInt(BigInt {
                    sign: Sign::Positive,
                    digits: vec![1],
                }),
            ])],
            tail: Box::new(Term::Nil),
        };
        let mut out: Vec<FunRef> = Vec::new();
        decode_optional_callbacks(&value, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].arity, 1);
    }

    #[test]
    fn decode_optional_callbacks_drops_bigint_arity_beyond_u32() {
        // 2^40 does not fit u32; the element fails and the whole list
        // is dropped, not truncated to the decodable prefix.
        let value = Term::List {
            elements: vec![
                valid_funref_tuple("init", 1),
                Term::Tuple(vec![
                    Term::Atom(a("handle_info")),
                    Term::BigInt(BigInt {
                        sign: Sign::Positive,
                        digits: vec![0, 0, 0, 0, 0, 1],
                    }),
                ]),
            ],
            tail: Box::new(Term::Nil),
        };
        let mut out: Vec<FunRef> = Vec::new();
        decode_optional_callbacks(&value, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn decode_optional_callbacks_traverses_segmented_proper_list() {
        // A caller-owned Term may spell one proper list across several
        // cons segments; the extraction accepts it like the normalized
        // single-segment spelling.
        let value = Term::List {
            elements: vec![valid_funref_tuple("init", 1)],
            tail: Box::new(Term::List {
                elements: vec![valid_funref_tuple("terminate", 2)],
                tail: Box::new(Term::Nil),
            }),
        };
        let mut out: Vec<FunRef> = Vec::new();
        decode_optional_callbacks(&value, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].name.as_str(), "init");
        assert_eq!(out[1].name.as_str(), "terminate");
    }

    #[test]
    fn decode_optional_callbacks_drops_segmented_list_with_bad_element() {
        let value = Term::List {
            elements: vec![valid_funref_tuple("init", 1)],
            tail: Box::new(Term::List {
                elements: vec![Term::Atom(a("not_a_funref"))],
                tail: Box::new(Term::Nil),
            }),
        };
        let mut out: Vec<FunRef> = Vec::new();
        decode_optional_callbacks(&value, &mut out);
        assert!(out.is_empty());
    }
}
