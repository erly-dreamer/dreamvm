//! Public data types on the rizer-spec-diff surface.
//!
//! Defined here so `lib.rs` stays thin and the field-level documentation
//! sits next to the declaration. Identity types live once in
//! `rizer-symbols` per ADR 0004; this crate does not define a parallel
//! `FunctionRef` or `TypeRef`.

use std::collections::{BTreeMap, BTreeSet};

use rizer_spec::{Callback, Spec, TypeDecl, TypeDeclKind};
use rizer_symbols::{FunctionRef, ModuleRef, TypeRef};

/// The combined diff between two [`rizer_spec::SpecDb`] values.
/// Produced by [`crate::diff_specs`].
///
/// Every axis is walked exactly once. Per-function entries appear in
/// `functions` even when the verdict is [`FunctionSpecDiff::Unchanged`]
/// (consumers iterating per-function get full coverage); set-shaped
/// axes (`optional_callbacks`, `exported_types`) only carry deltas.
#[derive(Debug, Clone, PartialEq)]
pub struct SpecDiff {
    /// Module-identity comparison.
    pub module: ModuleRefDiff,
    /// Per-function spec classification, keyed on [`FunctionRef`].
    /// Includes [`FunctionSpecDiff::Unchanged`] entries so consumers
    /// see every function present on either side.
    pub functions: BTreeMap<FunctionRef, FunctionSpecDiff>,
    /// Per-type-alias diff, keyed on [`TypeRef`]. Includes
    /// [`TypeDeclDiff::Unchanged`] entries.
    pub types: BTreeMap<TypeRef, TypeDeclDiff>,
    /// Per-callback diff, keyed on [`FunctionRef`]. Includes
    /// [`CallbackDiff::Unchanged`] entries.
    pub callbacks: BTreeMap<FunctionRef, CallbackDiff>,
    /// `-optional_callbacks` membership delta.
    pub optional_callbacks: OptionalCallbacksDiff,
    /// `-export_type` membership delta.
    pub exported_types: ExportedTypesDiff,
}

/// Module-name comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleRefDiff {
    /// Both sides reference the same module identity.
    Same(ModuleRef),
    /// The two sides reference different module identities. Rare in
    /// practice (a diff across genuinely unrelated modules is
    /// rarely meaningful), but representable.
    Changed {
        /// Left-hand side's module.
        left: ModuleRef,
        /// Right-hand side's module.
        right: ModuleRef,
    },
}

/// Per-function spec classification. The narrow / widen / ambiguous
/// verdict is produced by comparing each parameter pair and the result
/// pair through the set-theoretic lattice (`rizer-types`, lowered via
/// `rizer-spec-lower`), then aggregating per the matrix in the scope doc.
///
/// `Added(Spec)` / `Removed(Spec)` carry the surviving side's value so
/// consumers do not need to look it up in the originating `SpecDb`.
#[derive(Debug, Clone, PartialEq)]
pub enum FunctionSpecDiff {
    /// Same arity, every parameter and the result anno-ignoring
    /// structurally equal.
    Unchanged,
    /// Same arity, every parameter narrowed (right param `<:` left
    /// param), result unchanged.
    ParameterNarrowed,
    /// Same arity, every parameter widened (left param `<:` right
    /// param), result unchanged.
    ParameterWidened,
    /// Same arity, parameters unchanged, result narrowed (right
    /// result `<:` left result).
    ReturnNarrowed,
    /// Same arity, parameters unchanged, result widened (left
    /// result `<:` right result).
    ReturnWidened,
    /// Same arity, every parameter narrowed AND result narrowed.
    BothNarrowed,
    /// Same arity, every parameter widened AND result widened.
    BothWidened,
    /// Same arity, but the parameter axis mixes narrowing and
    /// widening (or otherwise does not align with one of the named
    /// patterns above).
    Mixed,
    /// The lattice could not order the types: at least one parameter
    /// or the result was incomparable (neither side a subtype of the
    /// other). Consumers can route this to a manual review pipeline.
    Ambiguous,
    /// Function present only on the right-hand side.
    Added(Spec),
    /// Function present only on the left-hand side.
    Removed(Spec),
    /// Same `FunctionRef` on both sides but the spec shape itself
    /// changed in a way the simple matrix does not classify (most
    /// commonly: clause-count mismatch, arity mismatch).
    Changed {
        /// Left-hand side's spec.
        left: Spec,
        /// Right-hand side's spec.
        right: Spec,
    },
}

/// Per-type-alias diff. Type-alias bodies are compared with
/// anno-ignoring structural equality (see [`crate::type_expr_eq`]);
/// they are not unfolded before comparison (the alias *itself* is the
/// unit of identity here, per the scope doc's "no alias resolution"
/// stance).
///
/// The `BodyChanged` variant carries two full [`TypeDecl`] values
/// directly rather than `Box`ed; the scope doc declares this exact
/// shape, and consumers destructuring the variant benefit from direct
/// field access. The size asymmetry against the enum's smallest
/// variants is acceptable for a diff produced once per upgrade pair.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum TypeDeclDiff {
    /// Same `TypeRef` on both sides; same kind; body anno-ignoring
    /// structurally equal.
    Unchanged,
    /// Same `TypeRef` on both sides; declaration kind changed
    /// (`-type` -> `-opaque`, etc).
    KindChanged {
        /// Left-hand side's kind.
        left: TypeDeclKind,
        /// Right-hand side's kind.
        right: TypeDeclKind,
    },
    /// Same `TypeRef` and kind on both sides; body differs.
    BodyChanged {
        /// Left-hand side's full declaration.
        left: TypeDecl,
        /// Right-hand side's full declaration.
        right: TypeDecl,
    },
    /// Type alias present only on the right-hand side.
    Added(TypeDecl),
    /// Type alias present only on the left-hand side.
    Removed(TypeDecl),
}

/// Per-callback diff. v0.1 keeps callback comparison simple:
/// added / removed / unchanged / signature-changed. The narrow / widen
/// classification that applies to function specs is *not* applied to
/// callbacks here -- callbacks are behaviour contracts, and the
/// caller / callee directionality flips compared to ordinary specs;
/// surfacing a "narrowed" verdict on a callback would invite
/// misinterpretation. Lifts when a consumer pushes for it.
#[derive(Debug, Clone, PartialEq)]
pub enum CallbackDiff {
    /// Same `FunctionRef` on both sides; clauses anno-ignoring
    /// structurally equal.
    Unchanged,
    /// Callback present only on the right-hand side.
    Added(Callback),
    /// Callback present only on the left-hand side.
    Removed(Callback),
    /// Same `FunctionRef` on both sides; clauses differ.
    SignatureChanged {
        /// Left-hand side's full declaration.
        left: Callback,
        /// Right-hand side's full declaration.
        right: Callback,
    },
}

/// `-optional_callbacks` set-difference.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OptionalCallbacksDiff {
    /// Callbacks marked optional on the right but not on the left.
    pub added: BTreeSet<FunctionRef>,
    /// Callbacks marked optional on the left but not on the right.
    pub removed: BTreeSet<FunctionRef>,
}

/// `-export_type` set-difference.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExportedTypesDiff {
    /// Types exported on the right but not on the left.
    pub added: BTreeSet<TypeRef>,
    /// Types exported on the left but not on the right.
    pub removed: BTreeSet<TypeRef>,
}
