//! Validation: checks an implementation module's exports against a callback
//! surface.

use std::collections::HashSet;

use crate::erl_ast::{Form, FunRef, Module};
use erly_etf::Term;

use crate::behaviours::types::{CallbackSurface, Validation};

/// Whether any `-compile(export_all).` / `-compile([export_all, ...]).`
/// directive appears in the form list. The compiler propagates
/// `-compile` directives as options and retains the forms
/// (`compile.erl:2475-2495`), so the directive survives in the abstract
/// forms this validator walks.
fn declares_export_all(module: &Module) -> bool {
    module.forms.iter().any(|form| match form {
        Form::Compile { options, .. } => match options {
            Term::Atom(a) => a.as_str() == "export_all",
            Term::List { elements, .. } => elements
                .iter()
                .any(|el| matches!(el, Term::Atom(a) if a.as_str() == "export_all")),
            _ => false,
        },
        _ => false,
    })
}

/// Validate `impl_module` against the declared `surface`.
///
/// Builds the set of exported `(name, arity)` pairs from the impl
/// module, then classifies each callback in the surface into one of the
/// four output buckets. The set mirrors the compiler's *effective*
/// exports (`erl_lint.erl:1523-1537,2100-2106`): the union of all
/// `-export` entries, or every defined function when the module carries
/// `-compile(export_all)`.
pub(crate) fn validate(impl_module: &Module, surface: &CallbackSurface) -> Validation {
    // Collect the impl's full export set.
    let mut exports: HashSet<FunRef> = impl_module
        .forms
        .iter()
        .filter_map(|form| match form {
            Form::Export { entries, .. } => Some(entries),
            _ => None,
        })
        .flatten()
        .cloned()
        .collect();

    // `-compile(export_all)`: every defined function is effectively
    // exported, exactly as `erl_lint` treats it when checking behaviour
    // callbacks.
    if declares_export_all(impl_module) {
        for form in &impl_module.forms {
            if let Form::Function { name, arity, .. } = form {
                exports.insert(FunRef {
                    name: name.clone(),
                    arity: *arity,
                });
            }
        }
    }

    // Build a fast lookup set for the optional callbacks.
    let optional_set: HashSet<FunRef> = surface.optional.iter().cloned().collect();

    let mut missing_required: Vec<FunRef> = Vec::new();
    let mut present_required: Vec<FunRef> = Vec::new();
    let mut present_optional: Vec<FunRef> = Vec::new();
    let mut absent_optional: Vec<FunRef> = Vec::new();

    for decl in &surface.callbacks {
        let fun_ref = FunRef {
            name: decl.name.clone(),
            arity: decl.arity,
        };
        let is_optional = optional_set.contains(&fun_ref);
        let is_exported = exports.contains(&fun_ref);

        match (is_optional, is_exported) {
            (true, true) => present_optional.push(fun_ref),
            (true, false) => absent_optional.push(fun_ref),
            (false, true) => present_required.push(fun_ref),
            (false, false) => missing_required.push(fun_ref),
        }
    }

    Validation {
        behaviour: surface.behaviour.clone(),
        missing_required,
        present_required,
        present_optional,
        absent_optional,
    }
}
