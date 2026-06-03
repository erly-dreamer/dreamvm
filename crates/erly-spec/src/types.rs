//! Public data types on the erly-spec surface.
//!
//! Defined here so `lib.rs` stays thin and the field-level documentation
//! sits next to the declaration.

use std::collections::{BTreeMap, BTreeSet};

use erly_erl_ast::{Anno, FunctionType, TypeExpr};
use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};

/// A per-module index of declared specs, types, callbacks, exported
/// types, and optional-callback markers.
///
/// Built by [`crate::from_forms`]. `BTreeMap` / `BTreeSet` (not the
/// hashed variants) so iteration order is deterministic; consumers
/// diffing two `SpecDb`s benefit from stable order, and the
/// pretty-printer's output is reproducible run-to-run.
#[derive(Debug, Clone, PartialEq)]
pub struct SpecDb {
    /// The module whose forms produced this database. Remote
    /// `-spec M:F/A` keys may use a different module in their
    /// [`FunctionRef`].
    pub module: ModuleRef,
    /// Function specs (`-spec`), keyed by `FunctionRef`.
    pub specs: BTreeMap<FunctionRef, Spec>,
    /// Type aliases (`-type` / `-opaque` / `-nominal`), keyed by `TypeRef`.
    pub types: BTreeMap<TypeRef, TypeDecl>,
    /// Behaviour callback declarations (`-callback`), keyed by `FunctionRef`.
    pub callbacks: BTreeMap<FunctionRef, Callback>,
    /// Functions named in `-optional_callbacks`. OTP's linter requires each
    /// entry to have a matching `-callback` declaration; entries that lack one
    /// are surfaced via [`SpecDb::orphaned_optional_callbacks`] rather than
    /// rejected at build time (erly-spec is a SpecDb builder, not a linter).
    pub optional_callbacks: BTreeSet<FunctionRef>,
    /// Types named in `-export_type`. Membership is independent of
    /// whether the type is also declared locally; OTP allows
    /// `-export_type` for types declared in a header (`-include`d).
    pub exported_types: BTreeSet<TypeRef>,
}

impl SpecDb {
    /// Return optional-callback entries that have no matching `-callback`
    /// declaration.
    ///
    /// OTP's `erl_lint:check_callback_information/1` (called unconditionally
    /// in the post-traversal pipeline at `erl_lint.erl:1410`) emits
    /// `{undefined_callback, MFA}` for each such orphan. erly-spec surfaces
    /// the same set as structured data rather than hard-erroring; callers
    /// that want lint-equivalent diagnostics can report these entries.
    ///
    /// Result is sorted (consistent with the `BTreeSet` iteration order of
    /// [`SpecDb::optional_callbacks`]).
    pub fn orphaned_optional_callbacks(&self) -> Vec<FunctionRef> {
        self.optional_callbacks
            .iter()
            .filter(|fref| !self.callbacks.contains_key(*fref))
            .cloned()
            .collect()
    }
}

/// A `-spec` declaration. One entry per `(module, name, arity)` triple.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    /// The function being specified.
    pub function: FunctionRef,
    /// One [`FunctionType`] per `;`-separated clause. Single-clause
    /// specs have a one-element vector.
    pub clauses: Vec<FunctionType>,
    /// Source position.
    pub anno: Anno,
}

/// A `-type` / `-opaque` / `-nominal` alias declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeDecl {
    /// Whether the declaration is `-type`, `-opaque`, or `-nominal`.
    pub kind: TypeDeclKind,
    /// The type identity.
    pub type_ref: TypeRef,
    /// Type variables in declaration order. The names are atoms by
    /// absform convention even though they look like Erlang variables.
    pub params: Vec<Atom>,
    /// Right-hand side of the alias.
    pub body: TypeExpr,
    /// Source position.
    pub anno: Anno,
}

/// Whether a type alias declaration is `-type`, `-opaque`, or
/// `-nominal`. Mirrors `erly_erl_ast::TypeKind`; declared here so
/// consumers reading [`TypeDecl`] do not need a separate import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeDeclKind {
    /// `-type Name(...) :: Body.`
    Type,
    /// `-opaque Name(...) :: Body.`
    Opaque,
    /// `-nominal Name(...) :: Body.` (OTP 28+).
    Nominal,
}

/// A `-callback` declaration on a behaviour module. One entry per
/// `(module, name, arity)` triple. `-callback` may carry `;`-separated
/// clauses just like `-spec`, hence the [`FunctionType`] vector.
#[derive(Debug, Clone, PartialEq)]
pub struct Callback {
    /// The callback function being declared.
    pub function: FunctionRef,
    /// One [`FunctionType`] per `;`-separated clause.
    pub clauses: Vec<FunctionType>,
    /// Source position.
    pub anno: Anno,
}
