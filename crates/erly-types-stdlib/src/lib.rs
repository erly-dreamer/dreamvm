//! Look up the argument and return types that Erlang/OTP declares for standard
//! library functions. A Rust type checker or editor can use these signatures
//! without starting an Erlang VM.
//!
//! ## Quick Start
//!
//! Add the crate to your `Cargo.toml`.
//!
//! ```toml
//! [dependencies]
//! erly-types-stdlib = "0.1"
//! ```
//!
//! Look up `lists:reverse/1`, the one-argument function in Erlang's `lists`
//! module. Its declared result has the same list type as its argument.
//!
//! ```rust
//! use erly_types_stdlib::{Mfa, build_signature, fresh_ctx};
//!
//! let ctx = fresh_ctx();
//! let reverse: Mfa = "lists:reverse/1".parse().unwrap();
//! let spec = build_signature(&ctx, &reverse).expect("OTP declares lists:reverse/1");
//! let clause = &spec.clauses[0];
//! assert_eq!(clause.args.as_slice(), &[clause.ret]);
//! ```
//!
//! ## Working with signatures
//!
//! An [`Mfa`] identifies a function by module, name, and argument count.
//! [`build_signature`] returns a [`Signature`] with one [`SigClause`] per
//! alternative in the Erlang `-spec` declaration. Lookup covers declarations
//! in selected OTP modules, including private helpers, and returns `None`
//! when the corpus has no spec for the function.
//!
//! Each [`Type`] belongs to the [`TypeCtx`] used to build the signature.
//! To reuse a lookup across contexts, get the builder from [`signature()`]
//! and call it in each context. Both [`fresh_ctx`] and
//! [`fresh_ctx_with_widening`] start with the standard library's transparent
//! type definitions. Use [`register_stdlib_types`] with an existing context,
//! or [`erly_types::TypeCtx::define_body`] for a type outside the corpus.
//! Opaque types retain their module identity and hide their definitions.
//!
//! In the example, both list types contain the same type variable. In
//! [`erly_types`], a [`ParamId`](erly_types::ParamId) identifies such a
//! variable for substitution with [`erly_types::substitute_params`]. Some
//! specs lose that relationship during conversion. For example, the
//! signature for `erlang:send/2` represents its message argument and result
//! as independent `term()` values.
//!
//! The optional `beam-check` feature adds checks for type specifications and
//! behaviour callbacks across compiled Erlang and Elixir modules.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

#[cfg(feature = "beam-check")]
pub mod beam_check;
mod generated;
mod signature;
mod template;

// The lattice and identity vocabulary this crate's surface takes and
// hands back: `signature` is keyed by `Mfa`, `SigClause::args` are
// `Type`s, and `fresh_ctx` / `fresh_ctx_with_widening` hand back a
// `TypeCtx` built with `WideningParams`.
pub use erly_symbols::Mfa;
pub use erly_types::{Type, TypeCtx, WideningParams};

pub use generated::{build_signature, register_stdlib_types, signature};
pub use signature::{SigBuilder, SigClause, Signature};
pub use template::{fresh_ctx, fresh_ctx_with_widening};
