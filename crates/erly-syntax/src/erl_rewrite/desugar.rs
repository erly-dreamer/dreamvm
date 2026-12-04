//! `DesugarBooleanOps` pass.
//!
//! Rewrites `A andalso B` and `A orelse B` to `case` expressions following
//! the pattern in OTP's `sys_coverage.erl::bool_switch/5` (the
//! cover-specific pre-lowering rewrite that operates on abstract forms).
//!
//! ```text
//! A andalso B  =>  case A of
//!                      true  -> B;
//!                      false -> false;
//!                      X     -> erlang:error({badarg, X})
//!                  end
//!
//! A orelse B   =>  case A of
//!                      true  -> true;
//!                      false -> B;
//!                      X     -> erlang:error({badarg, X})
//!                  end
//! ```
//!
//! The third (badarg) clause carries `generated=true` on its annotation,
//! matching OTP's `erl_anno:set_generated/2` convention.
//!
//! Guard positions and comprehension filters that are guard tests are
//! skipped: rewriting there would turn a silent guard failure into a
//! raised exception, changing observable behaviour.

use std::collections::HashSet;

use crate::erl_ast::{BinOpKind, Clause, Expr, Form, Module, Qualifier};
use erly_symbols::Atom;

use crate::erl_rewrite::error::RewriteError;
use crate::erl_rewrite::pass::Pass;
use crate::erl_rewrite::walk::walk_module_bodies_no_guards;

/// Rewrites `andalso` / `orelse` to `case` expressions, preserving OTP's
/// boolean-operand contract via a third badarg arm.
///
/// Set `error_on_non_boolean = false` to emit a two-clause rewrite (without
/// the badarg arm). Use this only when the left operand (the `case`
/// subject) is already known to be boolean: the case tests only that
/// operand, and the selected right operand is returned unchanged. The
/// default (`true`) matches OTP semantics and raises `{badarg, X}` on a
/// non-boolean left operand; the right operand needs no such constraint
/// (`true andalso B` returns `B` whatever it is).
pub struct DesugarBooleanOps {
    /// Whether to emit the third `X -> erlang:error({badarg, X})` clause.
    pub error_on_non_boolean: bool,
}

impl Default for DesugarBooleanOps {
    fn default() -> Self {
        Self {
            error_on_non_boolean: true,
        }
    }
}

impl Pass for DesugarBooleanOps {
    fn name(&self) -> &'static str {
        "DesugarBooleanOps"
    }

    fn run(&self, module: Module) -> Result<Module, RewriteError> {
        // Collect all variable names in the module up-front for aux_var
        // collision avoidance, mirroring OTP's `aux_var(AllVars, N)`.
        let all_vars = collect_var_names(&module);
        let mut counter = 0u32;

        walk_module_bodies_no_guards(module, &mut |expr| {
            self.rewrite_expr(expr, &all_vars, &mut counter)
        })
    }
}

impl DesugarBooleanOps {
    fn rewrite_expr(
        &self,
        expr: Expr,
        all_vars: &HashSet<Atom>,
        counter: &mut u32,
    ) -> Result<Expr, RewriteError> {
        match expr {
            Expr::BinOp {
                op: op @ (BinOpKind::AndAlso | BinOpKind::OrElse),
                left,
                right,
                // The operator's own anno is unused; OTP's bool_switch derives
                // the annotation for the whole generated switch from the LEFT
                // operand (`Anno = element(2, E)`, sys_coverage.erl:198).
                anno: _,
            } => Ok(desugar_bool_op(
                op,
                *left,
                *right,
                all_vars,
                counter,
                self.error_on_non_boolean,
            )),
            other => Ok(other),
        }
    }
}

// ---------------------------------------------------------------------------
// Core desugar logic
// ---------------------------------------------------------------------------

fn desugar_bool_op(
    op: BinOpKind,
    left: Expr,
    right: Expr,
    all_vars: &HashSet<Atom>,
    counter: &mut u32,
    error_on_non_boolean: bool,
) -> Expr {
    // OTP's bool_switch uses `Anno = element(2, E)` -- the LEFT operand's
    // annotation -- for the case node and every generated clause / sub-node
    // (sys_coverage.erl:198-210). The operator's own anno is discarded.
    let a = left.anno().clone();

    let true_atom = || Expr::Atom {
        value: "true".parse().expect("static atom"),
        anno: a.clone(),
    };
    let false_atom = || Expr::Atom {
        value: "false".parse().expect("static atom"),
        anno: a.clone(),
    };
    // The aux variable node itself is not generated; only the clause anno
    // carries generated=true (per sys_coverage.erl:207). The synthetic
    // name is allocated lazily, below, only when the badarg arm is
    // actually emitted.
    let var_expr = |name: &Atom| Expr::Var {
        name: name.clone(),
        anno: a.clone(),
    };

    // True-arm and false-arm bodies depend on the operator.
    //   andalso: true -> B,  false -> false
    //   orelse:  true -> true, false -> B
    // The owned right operand moves into exactly the selected arm.
    let (true_body, false_body) = match op {
        BinOpKind::AndAlso => (vec![right], vec![false_atom()]),
        BinOpKind::OrElse => (vec![true_atom()], vec![right]),
        _ => unreachable!("only called for AndAlso/OrElse"),
    };

    let mut clauses = vec![
        // Clause 1: true -> <body>
        Clause {
            patterns: vec![true_atom()],
            guards: vec![],
            body: true_body,
            anno: a.clone(),
        },
        // Clause 2: false -> <body>
        Clause {
            patterns: vec![false_atom()],
            guards: vec![],
            body: false_body,
            anno: a.clone(),
        },
    ];

    if error_on_non_boolean {
        // Clause 3: X -> erlang:error({badarg, X})
        //
        // Per sys_coverage.erl:207, `generated=true` is set only on the
        // clause annotation itself, not on the body sub-expressions.  The
        // sub-nodes use the original anno `a` (without generated=true) so
        // that diagnostic tools see the source position but do not treat the
        // individual sub-expressions as compiler-synthesised.
        let clause_anno = a.clone().with_generated(true);

        let aux_var = fresh_var(all_vars, counter);
        let badarg_tuple = Expr::Tuple {
            elements: vec![
                Expr::Atom {
                    value: "badarg".parse().expect("static atom"),
                    anno: a.clone(),
                },
                var_expr(&aux_var),
            ],
            anno: a.clone(),
        };
        let erlang_error_call = Expr::Call {
            callee: Box::new(Expr::Remote {
                module: Box::new(Expr::Atom {
                    value: "erlang".parse().expect("static atom"),
                    anno: a.clone(),
                }),
                function: Box::new(Expr::Atom {
                    value: "error".parse().expect("static atom"),
                    anno: a.clone(),
                }),
                anno: a.clone(),
            }),
            args: vec![badarg_tuple],
            anno: a.clone(),
        };

        clauses.push(Clause {
            patterns: vec![var_expr(&aux_var)],
            guards: vec![],
            body: vec![erlang_error_call],
            anno: clause_anno,
        });
    }

    Expr::Case {
        subject: Box::new(left),
        clauses,
        anno: a,
    }
}

// ---------------------------------------------------------------------------
// Aux-var collision avoidance (mirroring OTP's aux_var/2)
// ---------------------------------------------------------------------------

/// Pick a fresh variable name not already present in `all_vars`.
/// Iterates `Cov1`, `Cov2`, ... and returns the first unused name.
fn fresh_var(all_vars: &HashSet<Atom>, counter: &mut u32) -> Atom {
    loop {
        *counter += 1;
        let candidate = format!("Cov{}", *counter)
            .parse()
            .expect("fresh var name is a valid atom");
        if !all_vars.contains(&candidate) {
            return candidate;
        }
    }
}

/// Collect all variable names used anywhere in the module (module-wide
/// scope, mirroring OTP's `aux_var/2` all-variables collection).
fn collect_var_names(module: &Module) -> HashSet<Atom> {
    let mut vars = HashSet::new();
    for form in &module.forms {
        if let Form::Function { clauses, .. } = form {
            for clause in clauses {
                collect_vars_in_exprs(&clause.patterns, &mut vars);
                for guard_seq in &clause.guards {
                    collect_vars_in_exprs(guard_seq, &mut vars);
                }
                collect_vars_in_exprs(&clause.body, &mut vars);
            }
        }
    }
    vars
}

fn collect_vars_in_exprs(exprs: &[Expr], vars: &mut HashSet<Atom>) {
    for e in exprs {
        collect_vars_in_expr(e, vars);
    }
}

fn collect_vars_in_expr(expr: &Expr, vars: &mut HashSet<Atom>) {
    match expr {
        Expr::Var { name, .. } => {
            vars.insert(name.clone());
        }
        Expr::Match {
            pattern, expr: rhs, ..
        } => {
            collect_vars_in_expr(pattern, vars);
            collect_vars_in_expr(rhs, vars);
        }
        Expr::Tuple { elements, .. } => collect_vars_in_exprs(elements, vars),
        Expr::Cons { head, tail, .. } => {
            collect_vars_in_expr(head, vars);
            let mut rest = tail.as_ref();
            while let Expr::Cons { head, tail, .. } = rest {
                collect_vars_in_expr(head, vars);
                rest = tail;
            }
            collect_vars_in_expr(rest, vars);
        }
        Expr::Map { entries, .. } => {
            for e in entries {
                collect_vars_in_expr(&e.key, vars);
                collect_vars_in_expr(&e.value, vars);
            }
        }
        Expr::MapUpdate { base, entries, .. } => {
            collect_vars_in_expr(base, vars);
            for e in entries {
                collect_vars_in_expr(&e.key, vars);
                collect_vars_in_expr(&e.value, vars);
            }
        }
        Expr::Bin { elements, .. } => {
            for el in elements {
                collect_vars_in_expr(&el.value, vars);
                if let Some(s) = &el.size {
                    collect_vars_in_expr(s, vars);
                }
            }
        }
        Expr::Record { base, fields, .. } => {
            if let Some(b) = base {
                collect_vars_in_expr(b, vars);
            }
            for f in fields {
                collect_vars_in_expr(&f.value, vars);
            }
        }
        Expr::RecordFieldAccess { base, .. } => collect_vars_in_expr(base, vars),
        Expr::BinOp { left, right, .. } => {
            collect_vars_in_expr(left, vars);
            collect_vars_in_expr(right, vars);
        }
        Expr::UnaryOp { operand, .. } => collect_vars_in_expr(operand, vars),
        Expr::Call { callee, args, .. } => {
            collect_vars_in_expr(callee, vars);
            collect_vars_in_exprs(args, vars);
        }
        Expr::Remote {
            module, function, ..
        } => {
            collect_vars_in_expr(module, vars);
            collect_vars_in_expr(function, vars);
        }
        Expr::LocalFun {
            module,
            name,
            arity,
            ..
        } => {
            if let Some(m) = module {
                collect_vars_in_expr(m, vars);
            }
            collect_vars_in_expr(name, vars);
            collect_vars_in_expr(arity, vars);
        }
        Expr::LambdaFun { clauses, .. } => {
            for c in clauses {
                collect_vars_in_exprs(&c.patterns, vars);
                for g in &c.guards {
                    collect_vars_in_exprs(g, vars);
                }
                collect_vars_in_exprs(&c.body, vars);
            }
        }
        Expr::NamedFun { name, clauses, .. } => {
            // The binder itself is a binding: an aux var must not collide
            // with a named fun's self-reference name.
            vars.insert(name.clone());
            for c in clauses {
                collect_vars_in_exprs(&c.patterns, vars);
                for g in &c.guards {
                    collect_vars_in_exprs(g, vars);
                }
                collect_vars_in_exprs(&c.body, vars);
            }
        }
        Expr::Case {
            subject, clauses, ..
        } => {
            collect_vars_in_expr(subject, vars);
            for c in clauses {
                collect_vars_in_exprs(&c.patterns, vars);
                for g in &c.guards {
                    collect_vars_in_exprs(g, vars);
                }
                collect_vars_in_exprs(&c.body, vars);
            }
        }
        Expr::If { clauses, .. } => {
            for c in clauses {
                for g in &c.guards {
                    collect_vars_in_exprs(g, vars);
                }
                collect_vars_in_exprs(&c.body, vars);
            }
        }
        Expr::Receive {
            clauses,
            after_clause,
            ..
        } => {
            for c in clauses {
                collect_vars_in_exprs(&c.patterns, vars);
                for g in &c.guards {
                    collect_vars_in_exprs(g, vars);
                }
                collect_vars_in_exprs(&c.body, vars);
            }
            if let Some(a) = after_clause {
                collect_vars_in_expr(&a.timeout, vars);
                collect_vars_in_exprs(&a.body, vars);
            }
        }
        Expr::Try {
            body,
            of_clauses,
            catch_clauses,
            after_body,
            ..
        } => {
            collect_vars_in_exprs(body, vars);
            for c in of_clauses.iter().chain(catch_clauses.iter()) {
                collect_vars_in_exprs(&c.patterns, vars);
                for g in &c.guards {
                    collect_vars_in_exprs(g, vars);
                }
                collect_vars_in_exprs(&c.body, vars);
            }
            collect_vars_in_exprs(after_body, vars);
        }
        Expr::Catch { expr: inner, .. } => collect_vars_in_expr(inner, vars),
        Expr::Block { body, .. } => collect_vars_in_exprs(body, vars),
        Expr::Maybe {
            body, else_clauses, ..
        } => {
            collect_vars_in_exprs(body, vars);
            for c in else_clauses {
                collect_vars_in_exprs(&c.patterns, vars);
                for g in &c.guards {
                    collect_vars_in_exprs(g, vars);
                }
                collect_vars_in_exprs(&c.body, vars);
            }
        }
        Expr::MaybeMatch {
            pattern, expr: rhs, ..
        } => {
            collect_vars_in_expr(pattern, vars);
            collect_vars_in_expr(rhs, vars);
        }
        Expr::Lc {
            elements,
            qualifiers,
            ..
        } => {
            collect_vars_in_exprs(elements, vars);
            collect_vars_in_qualifiers(qualifiers, vars);
        }
        Expr::Bc {
            element,
            qualifiers,
            ..
        } => {
            collect_vars_in_expr(element, vars);
            collect_vars_in_qualifiers(qualifiers, vars);
        }
        Expr::Mc {
            entries,
            qualifiers,
            ..
        } => {
            for e in entries {
                collect_vars_in_expr(&e.key, vars);
                collect_vars_in_expr(&e.value, vars);
            }
            collect_vars_in_qualifiers(qualifiers, vars);
        }
        // True leaves: no Var children.
        Expr::Atom { .. }
        | Expr::Integer { .. }
        | Expr::BigInteger { .. }
        | Expr::Float { .. }
        | Expr::Char { .. }
        | Expr::String { .. }
        | Expr::Nil { .. }
        | Expr::RecordIndex { .. } => {}
    }
}

fn collect_vars_in_qualifiers(qualifiers: &[Qualifier], vars: &mut HashSet<Atom>) {
    for q in qualifiers {
        match q {
            Qualifier::Generate { pattern, expr, .. }
            | Qualifier::BinGenerate { pattern, expr, .. } => {
                collect_vars_in_expr(pattern, vars);
                collect_vars_in_expr(expr, vars);
            }
            Qualifier::MapGenerate {
                key_pattern,
                value_pattern,
                expr,
                ..
            } => {
                collect_vars_in_expr(key_pattern, vars);
                collect_vars_in_expr(value_pattern, vars);
                collect_vars_in_expr(expr, vars);
            }
            Qualifier::Zip { qualifiers, .. } => {
                collect_vars_in_qualifiers(qualifiers, vars);
            }
            Qualifier::Filter { expr, .. } => {
                collect_vars_in_expr(expr, vars);
            }
        }
    }
}
