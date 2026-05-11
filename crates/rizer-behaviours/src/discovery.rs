//! Behaviour discovery: walks `-behaviour(M).` / `-behavior(M).` forms.

use rizer_erl_ast::{Form, Module};

use crate::types::DeclaredBehaviour;

/// Collect every `Form::Behaviour` from `module.forms` in declaration order.
pub(crate) fn discover(module: &Module) -> Vec<DeclaredBehaviour> {
    module
        .forms
        .iter()
        .filter_map(|form| match form {
            Form::Behaviour {
                name,
                attribute_atom,
                ..
            } => Some(DeclaredBehaviour {
                name: name.clone(),
                attribute_atom: attribute_atom.clone(),
            }),
            _ => None,
        })
        .collect()
}
