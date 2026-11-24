//! `ConstantFold` pass.
//!
//! Conservative dead-arm elimination: a `case` whose subject is a
//! literal and whose clause selection is *statically decidable* is
//! folded to the body of the clause that matches. The motivating case
//! is the output of [`DesugarBooleanOps`](crate::erl_rewrite::DesugarBooleanOps):
//!
//! ```text
//! true andalso B  =>  case true of
//!                         true  -> B;
//!                         false -> false;
//!                         Cov   -> erlang:error({badarg, Cov})
//!                     end
//! ```
//!
//! whose subject is the literal atom `true`, so `ConstantFold` collapses
//! it to `B`. This is the abstract-form analogue of OTP's
//! `sys_core_fold` clause-selection-on-known-values fold (which operates
//! on core Erlang).
//!
//! ## Why it is safe
//!
//! The fold fires only when the subject is a literal (an atom, integer,
//! character, or `[]`) whose match result against each clause pattern is
//! *decidable*:
//!
//! - The subject literal is side-effect-free, so discarding its
//!   evaluation preserves semantics.
//! - A clause is only considered when it has no guard, so "this clause
//!   matches" is decidable from the pattern alone.
//! - A pattern is decidable only when it is the wildcard `_`, a variable
//!   that binds nothing observable at this decision (rejected -- see
//!   below), or a decidable literal. A literal pattern that is `=:=` the
//!   subject *definitely matches*; a decidable literal pattern that
//!   differs under `=:=` *definitely does not match* and is skipped,
//!   exactly mirroring Erlang's first-match clause selection. Matching
//!   is by Erlang `=:=` semantics, not by Rust variant identity: a
//!   character literal *is* an integer (`$a =:= 97` is true), so a
//!   `Char` pattern and an `Integer` subject of equal code point match.
//!   Floats are deliberately *not* classified as decidable literals, so
//!   the `1 =:= 1.0` exactness question never arises here.
//! - The first clause that *definitely matches* wins. If any earlier
//!   clause is undecidable (a guard, a binding variable pattern, a
//!   compound pattern, a non-decidable literal), the pass gives up on
//!   that `case` and leaves it untouched rather than risk reordering
//!   observable matches.
//!
//! Variable-binding patterns (`case v of X -> use(X) end`) are treated
//! as undecidable and never folded: folding would require substituting
//! the bound variable with the literal throughout the arm body, which
//! is a scope-aware transform this pass deliberately does not attempt.
//! The wildcard `_` binds nothing and *is* foldable.
//!
//! Arithmetic constant folding (`1 + 2 => 3`), `if`-clause folding, and
//! any fold that could change which exception is raised are out of
//! scope for this conservative pass.

use crate::erl_ast::{Anno, Clause, Expr, Module};

use crate::erl_rewrite::error::RewriteError;
use crate::erl_rewrite::pass::Pass;
use crate::erl_rewrite::walk::walk_module_bodies_no_guards;

/// Folds `case Literal of ...` expressions to the matching clause body
/// wherever clause selection is statically decidable.
#[derive(Debug, Default, Clone, Copy)]
pub struct ConstantFold;

impl Pass for ConstantFold {
    fn name(&self) -> &'static str {
        "ConstantFold"
    }

    fn run(&self, module: Module) -> Result<Module, RewriteError> {
        // Bottom-up: inner cases fold before the enclosing case is
        // considered, so a fold that exposes a newly-literal subject in
        // an outer case is picked up in the same pass.
        walk_module_bodies_no_guards(module, &mut |expr| Ok(fold_expr(expr)))
    }
}

/// Fold a single node if it is a decidable literal-subject `case`.
fn fold_expr(expr: Expr) -> Expr {
    let Expr::Case {
        subject,
        clauses,
        anno,
    } = expr
    else {
        return expr;
    };

    let Some(lit) = as_literal(&subject) else {
        return rebuild_case(subject, clauses, anno);
    };

    let mut matching_clause = None;
    for (index, clause) in clauses.iter().enumerate() {
        // A guarded clause is undecidable: give up on this case.
        if !clause.guards.is_empty() {
            return rebuild_case(subject, clauses, anno);
        }
        // Case clauses have exactly one pattern; anything else is a
        // malformed case we do not touch.
        let [pattern] = clause.patterns.as_slice() else {
            return rebuild_case(subject, clauses, anno);
        };
        match match_result(&lit, pattern) {
            MatchResult::Definitely => {
                // First definite match wins.
                matching_clause = Some(index);
                break;
            }
            MatchResult::Never => {
                // This clause cannot match a literal subject; skip it
                // and consider the next, mirroring clause selection.
                continue;
            }
            MatchResult::Unknown => {
                // An undecidable earlier clause: reordering would be
                // unsound, so leave the whole case untouched.
                return rebuild_case(subject, clauses, anno);
            }
        }
    }

    if let Some(index) = matching_clause {
        let clause = clauses
            .into_iter()
            .nth(index)
            .expect("matching clause index comes from this vector");
        return fold_to_body(clause, anno);
    }

    // No clause definitely matches (the case would raise `case_clause`
    // at runtime); leave it to preserve that behaviour.
    rebuild_case(subject, clauses, anno)
}

fn rebuild_case(subject: Box<Expr>, clauses: Vec<Clause>, anno: Anno) -> Expr {
    Expr::Case {
        subject,
        clauses,
        anno,
    }
}

/// Fold to a clause body: a single-expression body becomes that
/// expression; a multi-expression body is wrapped in a `begin ... end`
/// block so the "evaluate in sequence, result is last" semantics are
/// preserved as a single expression.
fn fold_to_body(clause: Clause, case_anno: Anno) -> Expr {
    let mut body = clause.body;
    if body.len() == 1 {
        body.pop().expect("length checked")
    } else {
        Expr::Block {
            body,
            anno: case_anno,
        }
    }
}

/// A decidable literal subject value. Only the kinds whose pattern-match
/// result against another literal is unambiguous appear here.
#[derive(Debug, Clone, PartialEq)]
enum Literal {
    Atom(erly_symbols::Atom),
    Integer(i64),
    Char(u32),
    Nil,
}

impl Literal {
    /// Erlang `=:=` (exact equality) between two decidable literals.
    ///
    /// A character literal *is* an integer in Erlang -- `$a =:= 97` is
    /// `true` -- so a `Char(c)` and an `Integer(i)` compare equal exactly
    /// when `c == i`. All other kind pairs (atom/integer, nil/atom, ...)
    /// are distinct, and same-kind values use the derived structural
    /// equality. Floats never reach this comparison: they are not
    /// classified as decidable literals ([`as_literal`] returns `None`),
    /// so the `=:=` exactness question across the integer/float boundary
    /// (`1 =:= 1.0` is `false`) never arises here.
    fn erl_exact_eq(&self, other: &Literal) -> bool {
        match (self, other) {
            (Literal::Char(c), Literal::Integer(i)) | (Literal::Integer(i), Literal::Char(c)) => {
                i64::from(*c) == *i
            }
            _ => self == other,
        }
    }
}

/// Classify an expression as a decidable literal, or `None` if its match
/// behaviour is not statically decidable (float, bignum, string,
/// compound, variable, ...).
fn as_literal(expr: &Expr) -> Option<Literal> {
    match expr {
        Expr::Atom { value, .. } => Some(Literal::Atom(value.clone())),
        Expr::Integer { value, .. } => Some(Literal::Integer(*value)),
        Expr::Char { value, .. } => Some(Literal::Char(*value)),
        Expr::Nil { .. } => Some(Literal::Nil),
        _ => None,
    }
}

/// The static result of matching a literal subject against a clause
/// pattern.
enum MatchResult {
    /// The pattern definitely matches the literal, binding nothing.
    Definitely,
    /// The pattern definitely does not match the literal.
    Never,
    /// The match cannot be decided statically (binding variable,
    /// compound pattern, non-decidable literal).
    Unknown,
}

fn match_result(subject: &Literal, pattern: &Expr) -> MatchResult {
    // The wildcard `_` matches anything and binds nothing observable.
    if let Expr::Var { name, .. } = pattern {
        if name.as_str() == "_" {
            return MatchResult::Definitely;
        }
        // A named variable binds the subject; folding would require
        // substitution, so treat as undecidable.
        return MatchResult::Unknown;
    }

    let Some(pat_lit) = as_literal(pattern) else {
        // A compound or non-decidable literal pattern.
        return MatchResult::Unknown;
    };

    // Both sides are decidable literals. Erlang patterns match with
    // exact (`=:=`) semantics -- with the crucial caveat that a
    // character literal *is* an integer (`$a =:= 97`), so `Char` and
    // `Integer` of equal value match; a differing value is a definite
    // non-match.
    if pat_lit.erl_exact_eq(subject) {
        MatchResult::Definitely
    } else {
        MatchResult::Never
    }
}
