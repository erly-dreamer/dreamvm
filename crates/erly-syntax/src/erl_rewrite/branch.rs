//! Shared branch vocabulary: [`BranchKind`] and [`BranchLabel`].
//!
//! A *branch node* is an AST construct whose arms are mutually-exclusive
//! control-flow targets: `case`, `if`, `receive`, `try` (of / catch arms),
//! and the two lambda forms (`fun` and named `fun`). Each arm is a
//! [`Clause`](crate::erl_ast::Clause); coverage and tracing callers key on
//! the arm's identity within its branch node.
//!
//! These types are the contract between the `Instrument` pass (which emits
//! one counter site per arm of every branch node) and downstream callers
//! such as `erly-cover-blocking`, which re-exports [`BranchLabel`].

/// What kind of branch node an instrumented arm belongs to.
///
/// The expression variants (`Case`/`If`/`Receive`/`Try`/`Fun`/`NamedFun`/
/// `Maybe`) enumerate exactly the `Expr` node kinds the `EveryBranch`
/// instrumentation walk treats as branch sites (no more, no less). Adding
/// a branch-bearing `Expr` variant means adding a kind here and teaching the
/// walk to classify it. `Function` is the form-level companion: a
/// function-clause-head bump (emitted by `EveryClauseBody` / `Functions` /
/// `SpecificClauses`) reports the function's clause selection as its branch
/// node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BranchKind {
    /// A function form's clause selection (the function-clause head).
    Function,
    /// A `case ... of` expression.
    Case,
    /// An `if` expression.
    If,
    /// A `receive` expression (the message-matching arms, not the
    /// `after` timeout body).
    Receive,
    /// The `of` / `catch` arms of a `try` expression.
    Try,
    /// An anonymous `fun` with clauses.
    Fun,
    /// A named `fun Name(...) -> ... end`.
    NamedFun,
    /// The `else` clauses of a `maybe ... else ... end` expression.
    ///
    /// OTP's `sys_coverage.erl` treats each `else` clause as an
    /// independently reachable branch arm via `munge_clauses`. The main
    /// `maybe` body is the linear execution path and does not produce a
    /// branch site here; only the `else` arms do.
    Maybe,
}

/// What kind of branch arm a coverage/tracing caller is looking at.
///
/// Only `Clause` is emitted. The canonical coverage pipeline runs
/// [`DesugarBooleanOps`](crate::erl_rewrite::DesugarBooleanOps) first, so
/// `andalso` / `orelse` arms reach the instrument pass as `case`
/// clauses and are labelled as such.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BranchLabel {
    /// A `case`/`if`/`receive`/`try`/`fun` arm: clause `index` of `total`.
    Clause {
        /// Zero-based clause index within the branch node.
        index: u32,
        /// Total number of clauses (arms) at this branch node.
        total: u32,
    },
}
