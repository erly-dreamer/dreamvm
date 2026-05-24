//! Callback-surface extraction: walks `-callback` forms and the
//! `-optional_callbacks` wild attribute.

use rizer_erl_ast::{Form, FunRef, Module, SpecTarget};
use rizer_etf::Term;

use crate::types::{CallbackDecl, CallbackSurface};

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
/// The value is a `Term::List` of `{Atom, Integer}` 2-tuples in the canonical
/// fun-reference shape used by OTP. If any element fails to decode, the entire
/// list is dropped (nothing appended to `out`). This mirrors OTP's
/// `erl_lint:optional_callbacks/3` and `erl_internal:get_optional_callbacks/1`,
/// which both gate on `is_fa_list/1` and atomically reject the whole list on
/// any bad element (`% ignore others`, no warning). See
/// `~/github/erlang/otp/lib/stdlib/src/erl_lint.erl:4278-4285` and `:4301-4303`.
fn decode_optional_callbacks(value: &Term, out: &mut Vec<FunRef>) {
    let elements = match value {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        Term::Nil => return,
        _ => return, // malformed: not a proper list (includes improper lists); drop wholesale
    };

    // Atomic decode: short-circuits to None on first bad element; only
    // append to `out` if every element decoded successfully.
    if let Some(decoded) = elements
        .iter()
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
        _ => return None,
    };
    Some(FunRef {
        name: name.clone(),
        arity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_symbols::Atom;

    fn a(s: &str) -> Atom {
        s.parse().expect("valid atom")
    }

    fn valid_funref_tuple(name: &str, arity: u8) -> Term {
        Term::Tuple(vec![Term::Atom(a(name)), Term::SmallInteger(arity)])
    }

    /// OTP-faithful: `erl_lint:optional_callbacks/3` and
    /// `erl_internal:get_optional_callbacks/1` both gate on `is_fa_list/1`,
    /// which returns false the moment any element fails. The whole list is
    /// then discarded (`% ignore others`). A list of [valid, bad, valid]
    /// produces an empty optional set, not `[valid, valid]`.
    /// See `~/github/erlang/otp/lib/stdlib/src/erl_lint.erl:4278-4285` and
    /// `:4301-4303`.
    /// OTP-faithful: `erl_lint:is_fa_list/1` returns `false` for any improper
    /// tail (i.e., when the list tail is not `[]`). The caller
    /// `optional_callbacks/3` then discards the whole attribute (`% ignore
    /// others`) rather than extracting the proper prefix. See
    /// `~/github/erlang/otp/lib/stdlib/src/erl_lint.erl:4278-4285` and
    /// `:4301-4303`.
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
        assert_eq!(out[1].name.as_str(), "terminate");
        assert_eq!(out[2].name.as_str(), "handle_info");
    }
}
