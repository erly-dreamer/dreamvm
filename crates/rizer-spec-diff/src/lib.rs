//! Signature-level diff over two `rizer_spec::SpecDb` values.
//!
//! Input is a pair of [`SpecDb`] values (typically the "before" and
//! "after" sides of a hypothetical upgrade); output is a [`SpecDiff`]
//! enumerating per-function classifications (`Unchanged`,
//! `ParameterNarrowed`, `ParameterWidened`, `ReturnNarrowed`,
//! `ReturnWidened`, `BothNarrowed`, `BothWidened`, `Mixed`,
//! `Ambiguous`, `Added`, `Removed`, `Changed`) plus parallel
//! [`TypeDeclDiff`] and [`CallbackDiff`] tables.
//!
//! The crate decides nothing about whether a change is *safe* for hot
//! code reload -- that is `rizer-hcr-safety`'s job at a higher tier;
//! this crate only surfaces the *shape* of the change at the spec
//! surface, classified once so consumers do not redo the per-axis
//! sifting work.
//!
//! # Anno-ignoring equality
//!
//! `rizer_erl_ast::TypeExpr` (and `FunctionType`, `TypeConstraint`,
//! `MapTypeEntry`) all derive `PartialEq` *including* the `Anno` field
//! that carries source position. Two specs with identical type bodies
//! parsed from different source lines compare as `!=` via the derive,
//! which is wrong for diffing -- a diff cares about meaning, not
//! source position (open question 6 in the scope doc).
//!
//! This crate ships an *anno-ignoring structural equality* helper,
//! [`type_expr_eq`] (chosen approach 1: walk both sides recursively,
//! compare every field except `anno`). The walk avoids the allocation
//! that an "anno-normalised clone" approach would require, and is
//! clearer about intent at every callsite. Every comparison inside
//! the diff flows through this helper (or through the per-shape
//! helpers in the [`equality`] module).
//!
//! # Subtyping predicate
//!
//! The narrow / widen / ambiguous classification rests on the
//! set-theoretic lattice from `rizer-types`, lowered from
//! `TypeExpr` via `rizer-spec-lower`. One `TypeCtx` is created per
//! `diff_specs` call and reused across all comparisons. A shared
//! `TypeParamScope` is built per clause-pair so that a type variable
//! `A` on the left lowers to the same `Param(id)` as `A` on the right
//! (reflexive specs compare as `Same`). Constraints (`when` bounds)
//! are not applied in this pass; constraint-aware lowering is a future
//! refinement (see the scope doc's open questions).
//!
//! See `docs/crates/rizer-spec-diff.md` for scope, performance budget,
//! test strategy, trust model, and the open questions whose
//! resolution will affect the type bodies below.
//!
//! Layer 4 per ADR 0001 (depends on `rizer-symbols`, `rizer-erl-ast`,
//! `rizer-spec`, `rizer-types`, `rizer-spec-lower`). Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod diff;
mod equality;
mod subtype;
mod types;

pub use equality::type_expr_eq;
pub use subtype::is_subtype;
pub use types::{
    CallbackDiff, ExportedTypesDiff, FunctionSpecDiff, ModuleRefDiff, OptionalCallbacksDiff,
    SpecDiff, TypeDeclDiff,
};

// Re-export the rizer-spec types that appear inside the diff variants.
// Consumers naming `Added(Spec)` should not need a separate `rizer-spec`
// dependency just to bring `Spec` / `TypeDecl` / `Callback` /
// `TypeDeclKind` into scope.
pub use rizer_spec::{Callback, Spec, SpecDb, TypeDecl, TypeDeclKind};

/// Walk two [`SpecDb`] values once and produce a [`SpecDiff`].
///
/// Total over both inputs. By construction-time both sides were
/// already validated upstream (`rizer-spec`'s `from_forms` returns a
/// `Result`), so the diff itself cannot fail. Each axis is computed
/// independently.
pub fn diff_specs(left: &SpecDb, right: &SpecDb) -> SpecDiff {
    diff::diff_specs(left, right)
}
