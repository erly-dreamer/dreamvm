//! Look up type signatures for the Erlang/OTP standard library as
//! lattice types, built into a caller-supplied
//! [`TypeCtx`].
//!
//! For a tool builder this answers questions like "what is the
//! signature of `lists:reverse/1`?" or "what does `maps:remove/2`
//! return?" without transcribing OTP's `-spec` declarations by hand.
//! [`erly_types`] is the pure type algebra; this crate is the data
//! that pins the algebra to the BEAM standard library.
//!
//! ## Quick start
//!
//! ```
//! use erly_symbols::{Atom, Mfa};
//! use erly_types::TypeCtx;
//! use erly_types_stdlib::{build_signature, register_stdlib_types};
//!
//! let ctx = TypeCtx::new();
//! register_stdlib_types(&ctx);
//!
//! // Ask the corpus for the signature of lists:reverse/1.
//! let mfa = Mfa::new(Atom::known("lists"), Atom::known("reverse"), 1);
//! let sig = build_signature(&ctx, &mfa).expect("lists:reverse/1 is in the corpus");
//!
//! // reverse(List1) -> List2 when List1 :: [T], List2 :: [T], T :: term().
//! // The element variable is preserved as a polymorphic Param, so the
//! // argument and return types share it.
//! assert_eq!(sig.clauses.len(), 1);
//! assert_eq!(sig.clauses[0].args.len(), 1);
//! ```
//!
//! ## Background
//!
//! Every Erlang function can carry a `-spec` declaration describing
//! the types it accepts and returns (`-spec reverse(List1) -> List2
//! when ...`). The BEAM compiles each `-spec` into the `.beam` file's
//! abstract code, where tools can read it back. This crate extracts
//! those declarations from the pinned OTP release, lowers each one
//! into the [`erly_types`] lattice, and emits the lowering as
//! committed Rust source under `src/generated/`. The corpus is
//! generated from the OTP reference, never transcribed from memory;
//! `cargo xtask gen-types-stdlib` regenerates the source and a
//! regenerate-and-diff round-trip is the regression gate.
//!
//! A lattice [`Type`] is an arena index into a
//! [`TypeCtx`], not a serialisable value, and is
//! only meaningful against the ctx that minted it. The corpus
//! therefore does not store `Type` values directly. It stores
//! generated builder functions, one `fn(&TypeCtx) -> Signature` per
//! `(module, name, arity)`. [`signature`] returns the matching
//! builder; the caller runs it against its own ctx to materialise the
//! signature there.
//!
//! ## Coverage
//!
//! The corpus covers the OTP stdlib, kernel, and preloaded `erlang`
//! surface a tool builder expects on day one: `application`, `array`,
//! `base64`, `binary`, `calendar`, `code`, `dict`, `erl_anno`,
//! `erlang`, `ets`, `file`, `filename`, `gb_sets`, `gb_trees`,
//! `gen_event`, `gen_server`, `gen_statem`, `inet`, `io`, `io_lib`,
//! `lists`, `logger`, `maps`, `math`, `orddict`, `ordsets`, `os`,
//! `proc_lib`, `proplists`, `queue`, `rand`, `re`, `sets`, `string`,
//! `supervisor`, `sys`, `timer`, `unicode`. The corpus is keyed on
//! every `-spec` the covered modules declare, including specs of
//! non-exported helper functions; lookup is by
//! `(module, name, arity)` and answers for private helpers too.
//! Functions whose `.beam` carries no `-spec` resolve to `None`
//! rather than an invented signature.
//!
//! ## Parametric polymorphism
//!
//! Specs that declare type variables keep that polymorphism where the
//! lowering preserves them. Top-bound variables often stay free
//! [`ParamId`](erly_types::ParamId)s rather than flattening to
//! `any()`: `lists:map/2` is `(fun((A) -> B), [A]) -> [B]` and
//! `lists:reverse/1` is `([T]) -> [T]`; the element and return links
//! are real. Callers instantiate these `Param`s at the call site
//! via [`erly_types::substitute_params`]. An uninstantiated `Param`
//! is an opaque "some type" placeholder, not a wildcard, so
//! `integer()` is not a subtype of a bare `param(N)`.
//!
//! Declared links are not preserved everywhere. `erlang:send/2`
//! declares `send(Dest, Msg) -> Msg when Msg :: term()` but lowers to
//! an independent `term()` argument and return rather than one shared
//! `Param`, and `gen_server:call/2` flattens its `term()`-bound
//! `Reply` to `any()`. A consumer must not assume every declared
//! argument/result link survives the lowering; the materialized
//! builder shape is the contract. `lists:foldl/3` keeps its declared
//! variables as independent `Param`s: `(fun((T, AccIn) -> AccOut),
//! Acc0, [T]) -> Acc1` with `T` linking the element positions and the
//! four accumulator variables independent, because OTP declares them
//! as separate `:: term()` variables. Threading a single accumulator
//! type is a property of real usage and of inferred success typings,
//! not of the declared contract.
//!
//! ## Type references
//!
//! A signature may reference a named `-type` (transparent alias),
//! `-opaque`, or `-nominal` declaration. Opaque references stay
//! nominal: their body is hidden outside the defining module.
//! [`register_stdlib_types`] fills the caller's `TypeCtx` with the
//! bodies the corpus carries: the non-opaque named types declared by
//! the covered modules, including flattened `-nominal` declarations
//! such as `code:debug_line/0`. Until a reference's body is present,
//! it behaves as an unresolved nominal reference. References to types
//! from modules outside the corpus (for example `io` referencing
//! `erl_scan:options/0`) stay that way after registration; the caller
//! can supply such bodies itself through
//! [`erly_types::TypeCtx::define_body`].
//!
//! ## Main entry points
//!
//! - [`signature`] - look up the builder for an
//!   [`Mfa`].
//! - [`build_signature`] - look up and run the builder in one call.
//! - [`register_stdlib_types`] - register transparent type bodies;
//!   call once per ctx before resolving signatures.
//! - [`fresh_ctx`] / [`fresh_ctx_with_widening`] - get a `TypeCtx`
//!   pre-populated with the stdlib type bodies, amortising the
//!   registration cost across many short-lived contexts.
//! - [`Signature`] / [`SigClause`] - the runtime shape a builder
//!   returns.
//!
//! ## Related crates
//!
//! - `erly-types` - the lattice algebra and the `TypeCtx` arena this
//!   corpus builds into.
//! - `erly-symbols` - the `Mfa`, `Atom`, and `ModuleRef` identity
//!   types used to name functions and type references.
//!
//! ## Runtime stance and limitations
//!
//! Pure data and lookup. No I/O, no async, no logging. The corpus
//! ships as generated Rust source under `src/generated/`; the runtime
//! cost of a lookup is a `match` arm plus a function call that runs
//! the `TypeCtx` constructors for the matched signature.
//!
//! The Erlang/OTP surface is the canonical reference and ships first.
//! Elixir and Gleam stdlib coverage follows as the multi-language
//! analysis story matures; asymmetric depth across the BEAM languages
//! is by design.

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
