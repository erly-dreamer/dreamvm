//! The corpus's runtime signature shape and builder type.
//!
//! This mirrors the structure of `rizer_spec_lower::LoweredSpec` /
//! `LoweredClause` but is owned here so the corpus depends only on
//! [`rizer_types`] + `rizer-symbols` at runtime, not on the
//! spec-lowering pipeline. The pipeline runs at *generation* time inside
//! xtask, where it lowers OTP specs into the lattice; the builder code it
//! emits reconstructs the result using nothing but the [`TypeCtx`]
//! constructor surface.

use rizer_types::{Type, TypeCtx};

/// A function's type signature, materialised into a caller-supplied
/// [`TypeCtx`]: one [`SigClause`] per `;`-separated `-spec` clause.
///
/// Structurally identical to `rizer_spec_lower::LoweredSpec`; kept local
/// so the corpus's runtime dependency stays `rizer-types` +
/// `rizer-symbols` only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// One entry per `;`-separated clause of the source `-spec`.
    pub clauses: Vec<SigClause>,
}

/// One clause of a signature: argument types in order, plus the return
/// type. Every [`Type`] is an index into the [`TypeCtx`] the builder was
/// run against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigClause {
    /// Lowered argument types, in order.
    pub args: Vec<Type>,
    /// Lowered return type.
    pub ret: Type,
}

/// A generated signature builder: runs the `TypeCtx` constructor calls
/// for one `(module, name, arity)` against a caller-supplied ctx.
///
/// Returned by [`signature`](crate::signature); the caller invokes it
/// with its own ctx to mint the signature's [`Type`]s there.
pub type SigBuilder = fn(&TypeCtx) -> Signature;
