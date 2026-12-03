//! Index a parsed Erlang module's `-spec`, `-type`, `-opaque`,
//! `-nominal`, `-callback`, `-export_type`, and `-optional_callbacks`
//! forms into a typed [`SpecDb`], then query it, pretty-print it, or
//! run an inhabitation pass over its type declarations.
//!
//! ## Quick start
//!
//! Build a [`Spec`] by hand and pretty-print it:
//!
//! ```
//! use erly_syntax::spec::{Anno, FunctionType, Spec, TypeExpr, print_spec};
//! use erly_symbols::{Atom, FunctionRef, ModuleRef};
//!
//! let module = ModuleRef::Erlang(Atom::known("m"));
//! let x = TypeExpr::Var { name: Atom::known("X"), anno: Anno::default() };
//! let spec = Spec {
//!     function: FunctionRef::new(module, Atom::known("id"), 1),
//!     clauses: vec![FunctionType {
//!         args: vec![x.clone()],
//!         result: x,
//!         constraints: Vec::new(),
//!         anno: Anno::default(),
//!     }],
//!     anno: Anno::default(),
//! };
//!
//! assert_eq!(print_spec(&spec), "-spec id(X) -> X.\n");
//! ```
//!
//! ## Background
//!
//! Erlang modules declare contracts alongside their function
//! definitions. A `-spec f/1 :: (integer()) -> atom().` form gives the
//! argument and return types of `f/1`; `-type t() :: integer().`
//! introduces a named alias; `-callback init/1 :: (term()) -> {ok,
//! term()}.` declares a behaviour callback. OTP's parser splits these
//! declarations from function bodies into their own *forms*, and
//! `erly_syntax::erl_ast` models each form as a tagged `Form` variant. This
//! crate walks a form list once, classifies the contract forms into the
//! matching [`SpecDb`] table, and gives you a typed index to query.
//!
//! ## Main entry points
//!
//! - [`from_forms`] - build a [`SpecDb`] by consuming a `Vec<Form>`.
//! - [`SpecDb`] - the per-module index of specs, type aliases,
//!   callbacks, exported types, and optional-callback markers.
//! - [`Spec`], [`TypeDecl`], [`Callback`] - the indexed entries.
//! - [`ill_founded_types`] - report local type declarations that have
//!   no finite inhabitant (recursive with no base case, or aliasing
//!   `none()` / `no_return()`).
//! - [`print_spec_db`] and the sibling `print_*` functions - render an
//!   index or a single entry back to source-level Erlang.
//!
//! ## Related crates
//!
//! - `erly_syntax::erl_ast` - the parsed `Form` / `TypeExpr` / `FunctionType`
//!   types this crate indexes. The shared AST types that appear on the
//!   public surface (`Anno`, `FunctionType`, `TypeConstraint`,
//!   `TypeExpr`) are re-exported here so most callers do not need a
//!   direct `erly_syntax::erl_ast` dependency.
//! - `erly-symbols` - the `ModuleRef` / `FunctionRef` / `TypeRef` /
//!   `Atom` identity types used as keys.
//!
//! ## Runtime stance and limitations
//!
//! Pure data. No I/O, no async, no logging. The crate is a *view*: it
//! normalises the contract forms once and exposes a typed index. It
//! does not check subtyping, type satisfaction, or scope, and the
//! [`ill_founded_types`] pass answers one structural question only
//! (does a local type declaration have a finite inhabitant?) rather
//! than acting as a general type checker. Lint-equivalent diagnostics
//! that OTP's `erl_lint` emits (undefined callback, duplicate
//! export_type) are surfaced as structured data
//! ([`SpecDb::orphaned_optional_callbacks`]) rather than hard errors.

mod build;
mod error;
mod inhabitance;
mod print;
mod types;

pub use error::SpecError;
pub use inhabitance::ill_founded_types;
pub use print::{
    print_callback, print_function_type, print_spec, print_spec_db, print_spec_in_module,
    print_type_decl, print_type_expr,
};
pub use types::{Callback, Spec, SpecDb, TypeDecl, TypeDeclKind};

// Re-export the erly_syntax::erl_ast types that appear on `Spec`, `TypeDecl`,
// `Callback`, and the public printer surface. Callers should not have
// to add a separate `erly_syntax::erl_ast` dependency just to name a
// `FunctionType` or `TypeExpr` returned by this crate.
pub use crate::erl_ast::{Anno, Form, FunctionType, TypeConstraint, TypeExpr};

// The identity types this crate keys and reports by: `SpecDb` is keyed
// by `FunctionRef` / `TypeRef`, `TypeDecl::params` are `Atom`s, and the
// module-qualified printers take a `ModuleRef`.
pub use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};

/// Build a [`SpecDb`] by consuming a parsed module's form list.
///
/// Walks `forms` in order, moving each spec / type / callback /
/// export-type / optional-callbacks form into the corresponding
/// [`SpecDb`] table. Other form kinds (function definitions, includes,
/// records, behaviour declarations, ...) are skipped silently: this
/// crate is a *view*, not a parser of the full module.
///
/// Limit: a type declaration's arity is stored as `u8`, so a declaration
/// with more than 255 type parameters is refused with
/// [`SpecError::InvalidArity`]. OTP itself does not bound type arity and
/// can compile wider declarations; the bound is DREAM's table identity,
/// not the language's.
///
/// `module` names the module whose forms these are; remote `-spec
/// M:F/A` forms key under their explicit module rather than this one.
pub fn from_forms(module: ModuleRef, forms: Vec<Form>) -> Result<SpecDb, SpecError> {
    build::from_forms(module, forms)
}
