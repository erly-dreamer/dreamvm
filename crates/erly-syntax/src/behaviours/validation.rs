//! Validation: checks an implementation module's exports against a callback
//! surface.

use std::collections::HashSet;

use crate::erl_ast::{Form, FunRef, Module};

use crate::behaviours::types::{CallbackSurface, Validation};

/// Validate `impl_module` against the declared `surface`.
///
/// Builds the set of exported `(name, arity)` pairs from all `Form::Export`
/// entries in the impl module, then classifies each callback in the surface
/// into one of the four output buckets.
pub(crate) fn validate(impl_module: &Module, surface: &CallbackSurface) -> Validation {
    // Collect the impl's full export set.
    let exports: HashSet<FunRef> = impl_module
        .forms
        .iter()
        .filter_map(|form| match form {
            Form::Export { entries, .. } => Some(entries),
            _ => None,
        })
        .flatten()
        .cloned()
        .collect();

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
