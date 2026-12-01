//! Public types for `erly_syntax::behaviours`.

use crate::erl_ast::{FunRef, FunctionType};
use erly_symbols::Atom;

/// A `-behaviour(M).` or `-behavior(M).` declaration from an implementation
/// module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredBehaviour {
    /// Behaviour module name (e.g. `gen_server`).
    pub name: Atom,
    /// The attribute atom as written in source: `behaviour` or `behavior`.
    /// Preserved so callers rendering back to source round-trip the spelling.
    pub attribute_atom: Atom,
}

/// The callback surface declared by a behaviour module.
///
/// Extracted from the behaviour module's own `-callback` attributes; no
/// hardcoded OTP table.
#[derive(Debug, Clone, PartialEq)]
pub struct CallbackSurface {
    /// Behaviour module name (taken from `Module::name`).
    pub behaviour: Atom,
    /// All `-callback Name(...) -> ...` declarations, in source order.
    pub callbacks: Vec<CallbackDecl>,
    /// `(name, arity)` pairs declared optional via
    /// `-optional_callbacks([Name/Arity, ...])`.
    pub optional: Vec<FunRef>,
}

/// A single `-callback` declaration from a behaviour module.
#[derive(Debug, Clone, PartialEq)]
pub struct CallbackDecl {
    /// Callback function name.
    pub name: Atom,
    /// Callback function arity.
    pub arity: u32,
    /// Function-type clauses, one per `;`-separated clause in the source
    /// `-callback`. Carried verbatim from `erly_syntax::erl_ast::FunctionType` so
    /// callers needing argument / return type structure can pattern-match.
    pub clauses: Vec<FunctionType>,
}

/// Result of validating an implementation module against a [`CallbackSurface`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validation {
    /// Behaviour the impl was checked against.
    pub behaviour: Atom,
    /// Required callbacks absent from the impl's exports.
    pub missing_required: Vec<FunRef>,
    /// Required callbacks present in the impl's exports.
    pub present_required: Vec<FunRef>,
    /// Optional callbacks present in the impl's exports.
    pub present_optional: Vec<FunRef>,
    /// Optional callbacks absent from the impl's exports. Surfaced for
    /// completeness; callers answering "is this impl complete?" can
    /// ignore this field.
    pub absent_optional: Vec<FunRef>,
}

impl Validation {
    /// Returns `true` iff all required callbacks are present (`missing_required`
    /// is empty).
    pub fn is_complete(&self) -> bool {
        self.missing_required.is_empty()
    }
}
