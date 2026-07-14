//! Runtime signature shape returned by the corpus builders.
//!
//! Each builder runs a sequence of [`TypeCtx`](erly_types::TypeCtx)
//! constructor calls to materialise one signature into a caller-
//! supplied ctx; the values it returns are the types in this module.

use erly_types::{Type, TypeCtx};

/// A function's type signature, materialised into a caller-supplied
/// [`TypeCtx`]: one [`SigClause`] per `;`-separated `-spec` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// One entry per `;`-separated clause of the source `-spec`.
    pub clauses: Vec<SigClause>,
}

/// One clause of a signature: argument types in order, plus the return
/// type. Every [`Type`] is an index into the [`TypeCtx`] the builder
/// was run against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigClause {
    /// Argument types, in declaration order.
    pub args: Vec<Type>,
    /// Return type.
    pub ret: Type,
}

/// A generated signature builder: runs the [`TypeCtx`] constructor
/// calls for one `(module, name, arity)` against a caller-supplied
/// ctx.
///
/// Returned by [`signature`](crate::signature); the caller invokes it
/// with its own ctx to mint the signature's [`Type`]s there.
pub type SigBuilder = fn(&TypeCtx) -> Signature;
