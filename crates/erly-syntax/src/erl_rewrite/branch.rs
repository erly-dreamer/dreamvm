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
/// The expression variants (`Case`/`If`/`Receive`/`Try`/`TryCatch`/`Fun`/
/// `NamedFun`/`Maybe`) enumerate the arm families the `EveryBranch`
/// instrumentation walk instruments. Most map 1:1 to an `Expr` node kind;
/// `Expr::Try` carries two arm families and so has two kinds: `Try` for
/// the `of` clauses and `TryCatch` for the `catch` clauses. Adding a
/// branch-bearing arm family means adding a kind here and teaching the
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
    /// The `of` clauses of a `try` expression (the success family).
    Try,
    /// The `catch` clauses of a `try` expression.
    ///
    /// Kept distinct from [`BranchKind::Try`] because a `try` node
    /// contributes two independent arm families that would otherwise
    /// produce identical `(kind, node_line, index, total)` labels for
    /// readers of coverage output.
    TryCatch,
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
/// Only `Clause` is emitted. This pass does not desugar `andalso` /
/// `orelse`: the expression walker recurses through binary operators and
/// instruments only the `case` / `if` / `receive` / `try` / `fun` arm
/// families, so a short-circuit operator reaches it unchanged. A caller
/// that wants boolean-operator arms reported as `case` clauses must run
/// [`DesugarBooleanOps`](crate::erl_rewrite::DesugarBooleanOps) on the
/// module first (OTP's `sys_coverage.erl` owns its own expansion policy).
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
