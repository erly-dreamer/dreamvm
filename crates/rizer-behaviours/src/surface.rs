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
/// Malformed entries in an `-optional_callbacks` list are skipped silently.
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
/// fun-reference shape used by OTP. Malformed entries are skipped silently;
/// valid entries are appended to `out`.
fn decode_optional_callbacks(value: &Term, out: &mut Vec<FunRef>) {
    let elements = match value {
        Term::List { elements, .. } => elements,
        Term::Nil => return,
        _ => return, // malformed: not a list; skip entirely
    };

    for elem in elements {
        if let Some(fun_ref) = decode_fun_ref_tuple(elem) {
            out.push(fun_ref);
        }
        // Malformed elements are silently skipped per scope doc.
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
