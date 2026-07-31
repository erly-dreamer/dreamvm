//! Rewrite Erlang abstract-format ASTs with a pipeline of passes.
//!
//! Each [`Pass`] is a pure `Module -> Result<Module, RewriteError>`
//! transformation. Feed an `erly_erl_ast::Module` to [`run_passes`]
//! and get back a rewritten `Module`: desugared boolean operators,
//! instrumented branch arms, or the inverse uninstrumentation of each.
//! No I/O, no mutation of the input.
//!
//! ## Quick start
//!
//! ```
//! use erly_erl_ast::{Anno, BinOpKind, Clause, Expr, Form, Module};
//! use erly_erl_rewrite::{DesugarBooleanOps, Pass, run_passes};
//! use erly_symbols::Atom;
//!
//! let module = Module {
//!     name: Atom::known("m"),
//!     forms: vec![Form::Function {
//!         name: Atom::known("f"),
//!         arity: 0,
//!         clauses: vec![Clause {
//!             patterns: vec![],
//!             guards: vec![],
//!             body: vec![Expr::BinOp {
//!                 op: BinOpKind::AndAlso,
//!                 left: Box::new(Expr::Atom {
//!                     value: Atom::known("true"),
//!                     anno: Anno::new(1),
//!                 }),
//!                 right: Box::new(Expr::Atom {
//!                     value: Atom::known("false"),
//!                     anno: Anno::new(1),
//!                 }),
//!                 anno: Anno::new(1),
//!             }],
//!             anno: Anno::new(1),
//!         }],
//!         anno: Anno::new(1),
//!     }],
//! };
//!
//! let rewritten = run_passes(module, &[&DesugarBooleanOps::default()]).unwrap();
//!
//! // `true andalso false` is rewritten to a `case true of ...` expression.
//! match &rewritten.forms[0] {
//!     Form::Function { clauses, .. } => {
//!         assert!(matches!(clauses[0].body[0], Expr::Case { .. }));
//!     }
//!     _ => unreachable!(),
//! }
//! ```
//!
//! ## Background
//!
//! Erlang's compiler works on an *abstract form*, a typed AST for
//! Erlang source. `erly-erl-ast` parses the `abstract_code` payload
//! of a `.beam` chunk into Rust values; this crate transforms those
//! values and hands back a new `Module` ready to feed back through
//! `compile:forms/2`.
//!
//! The canonical use case is branch coverage. The OTP `cover` tool
//! instruments each branch arm with a counter-bump call
//! (`counters:add/3`). [`Instrument`] does the same edit at the AST
//! level, [`Uninstrument`] reverses it, and [`DesugarBooleanOps`]
//! first rewrites `andalso` / `orelse` into `case` so every arm is
//! reachable as a branch. The shape of each rewrite mirrors OTP's
//! own `sys_coverage.erl` compile-pass transforms.
//!
//! ## Main entry points
//!
//! - [`Pass`] / [`run_passes`] - the trait and runner. Implement
//!   `Pass` for a custom transform; [`run_passes`] threads a `Module`
//!   through a slice of passes in order.
//! - [`DesugarBooleanOps`] - rewrite `andalso` / `orelse` to `case`.
//! - [`Instrument`] - insert counter-bump calls at selected sites
//!   (every clause body, every branch arm, or every source line).
//! - [`Uninstrument`] - strip the bump calls inserted by [`Instrument`].
//! - [`RenameModule`] / [`RenameFunction`] - rewrite a module or
//!   function name and every same-module reference to it.
//! - [`ConstantFold`] - collapse a `case` on a literal subject to the
//!   matching clause body (dead-arm elimination after desugar).
//! - [`BranchKind`] / [`BranchLabel`] - vocabulary shared with
//!   coverage callers that key on arm identity.
//! - [`RewriteError`] - typed errors for malformed or unsupported
//!   inputs.
//!
//! ## Related crates
//!
//! - `erly-erl-ast` - parses `.beam` abstract code into the `Module`
//!   this crate rewrites.
//! - `erly-cover-types` / `erly-cover-blocking` - callers that
//!   drive the instrumentation passes for branch coverage.
//!
//! ## Runtime stance
//!
//! Sans-io: pure functions over typed AST values. No sockets, no
//! runtime, no threads, no logging. Every pass takes a `Module` by
//! value and returns a new one; the input is never mutated.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod bif;
mod branch;
mod constant_fold;
mod desugar;
mod error;
mod guard;
mod instrument;
mod pass;
mod rename_function;
mod rename_module;
mod uninstrument;
mod walk;

// AST and identity types this crate's own surface hands back: passes
// run over an `erly_erl_ast::Module`, `BumpArgsTemplate::Custom` carries
// an `Expr`, `RenameFunction` a `FunRef`, and the error variants carry
// `Anno` / `FunctionRef` / `Atom`. Nameable from this root so a consumer
// driving a pass needs no direct dep on the AST or symbol crates.
pub use erly_erl_ast::{Anno, Expr, FunRef, Module};
pub use erly_symbols::{Atom, FunctionRef};

pub use branch::{BranchKind, BranchLabel};
pub use constant_fold::ConstantFold;
pub use desugar::DesugarBooleanOps;
pub use error::RewriteError;
pub use instrument::{BumpArgsTemplate, BumpCall, Instrument, InstrumentContext, InstrumentSite};
pub use pass::{Pass, run_passes};
pub use rename_function::RenameFunction;
pub use rename_module::RenameModule;
pub use uninstrument::Uninstrument;
