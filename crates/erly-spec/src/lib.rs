//! View over Erlang `-spec`, `-type`, `-opaque`, `-nominal`,
//! `-callback`, `-export_type`, and `-optional_callbacks` forms,
//! plus a source-level pretty-printer.
//!
//! Input is a `Vec<Form>` from `erly-erl-ast`; output is a per-module
//! [`SpecDb`] keyed on `erly-symbols` identity types
//! ([`erly_symbols::FunctionRef`], [`erly_symbols::TypeRef`]). The
//! crate decides nothing about subtyping, type inhabitation, or
//! satisfaction; it surfaces the *shape* of declared specs and types,
//! normalised once so consumers do not redo the per-form sifting work.
//!
//! See `docs/crates/erly-spec.md` for scope, performance budget,
//! test strategy, trust model, and the open questions whose
//! resolution will be reflected in the type bodies below.
//!
//! Layer 3 per ADR 0001 (depends on `erly-symbols` and `erly-erl-ast`,
//! plus `erly-etf::Term` for decoding wild-attribute payloads). Sans-io
//! per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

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

// Re-export the erly-erl-ast types that appear on `Spec`, `TypeDecl`,
// `Callback`, and the public printer surface. Consumers should not have
// to add a separate `erly-erl-ast` dependency just to name a
// `FunctionType` or `TypeExpr` returned by this crate.
pub use erly_erl_ast::{Anno, FunctionType, TypeConstraint, TypeExpr};

use erly_erl_ast::Form;
use erly_symbols::ModuleRef;

/// Build a [`SpecDb`] from a parsed module's form list.
///
/// Walks `forms` in order, classifying each spec / type / callback /
/// export-type / optional-callbacks form into the corresponding
/// [`SpecDb`] table. Other form kinds (function definitions, includes,
/// records, behaviour declarations, ...) are skipped silently -- this
/// crate is a *view*, not a parser of the full module.
///
/// `module` names the module whose forms these are; remote `-spec
/// M:F/A` forms key under their explicit module rather than this one.
pub fn from_forms(module: ModuleRef, forms: &[Form]) -> Result<SpecDb, SpecError> {
    build::from_forms(module, forms)
}
