//! Erlang abstract format AST and parser.
//!
//! Lifts the form-list `Term` produced by the `erl_abstract_code`
//! Dbgi backend (surfaced by
//! [`erly_beam_format::DebugInfo::Erlang.abstract_code`][dbgi]) into
//! a typed [`Module`] covering every form, expression, clause,
//! pattern, guard, type, and bitstring shape OTP 23+ can produce.
//!
//! See `docs/crates/erly-erl-ast.md` for scope, performance budget,
//! test strategy, and the open questions whose resolution will be
//! reflected in the type bodies below.
//!
//! This crate is layer 2 per ADR 0001 (sibling of `erly-etf` and
//! `erly-beam-format`; same-layer DAGs are allowed per ADR 0009).
//! Per ADR 0002 it is sans-io: the parser takes a `Term` already
//! decoded by `erly-etf` and produces an owned AST value.
//!
//! Note: cross-crate intra-doc links cannot resolve `erly_beam_format`
//! without a build dependency on it (which would invert the layer
//! direction). The reference is left as plain text.
//!
//! [dbgi]: https://docs.rs/erly-beam-format

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod anno;
mod decode_helpers;
mod equivalence;
mod error;
mod expr;
mod form;
mod parse;
mod parse_expr;
mod parse_type;
mod print;
mod type_expr;

pub use anno::{Anno, AnnoError, EndLocation};
pub use equivalence::for_equivalence;
pub use error::{ParseError, ParseMarker, TermDescription};
pub use expr::{
    BinElement, BinOpKind, BinTypeSpec, Clause, Expr, MapEntry, MapEntryKind, MapTypeEntry,
    Qualifier, ReceiveAfter, RecordFieldInit, RecordName, UnaryOpKind,
};
pub use form::{
    Form, FunRef, FunctionType, Module, RecordFieldDecl, SpecTarget, TypeKind, TypeVar,
};
pub use parse::{parse_form, parse_forms};
pub use print::{print_form, print_module};
pub use type_expr::{FunctionTypeShape, ListKind, TypeConstraint, TypeExpr, TypeRecordName};

// Re-exports for integration tests.  Not part of the stable API.
//
// Rationale for keeping these as `pub` rather than `pub(crate)`:
// `tests/parse_expr_unit.rs` and `tests/parse_type_unit.rs` are
// integration tests (they live outside the crate) and cannot see
// `pub(crate)` items.  Wrapping every expression test in a full
// `{function, ...}` wrapper form is busywork without payoff.
// Downgrading to `pub(crate)` and moving the tests inline is
// tracked as an open question in `docs/crates/erly-erl-ast.md`.
#[doc(hidden)]
pub use parse_expr::{parse_clause, parse_expr};
#[doc(hidden)]
pub use parse_type::{parse_function_type, parse_type_constraint, parse_type_expr};
