//! Guard-test classification over the erly AST.
//!
//! [`is_guard_test`] mirrors OTP `erl_lint:is_guard_test/1`
//! (`lib/stdlib/src/erl_lint.erl`) so that the boolean-op desugaring pass
//! can match OTP's `sys_coverage.erl::expand_qualifiers`: a comprehension
//! filter that IS a guard test is left intact (its
//! `andalso`/`orelse` are NOT expanded), because expanding them would turn a
//! silent guard failure into a raised exception. A filter that is NOT a guard
//! test is an ordinary body expression and is rewritten.
//!
//! Two OTP inputs are intentionally not modelled here, both biasing toward
//! classifying *as* a guard test (the safe direction: a false positive only
//! leaves a filter un-rewritten; a false negative would change observable
//! semantics by expanding a real guard's boolean ops):
//!
//! - Record definitions. OTP's `is_gexpr` for record construction validates
//!   each init field against the record's declared fields. The rewrite pass
//!   operates on a single module's forms without a resolved record table, so
//!   a record-construction guard expression is accepted when every supplied
//!   field value is itself a guard expression.
//! - BIF-clash overriding (`IsOverridden`). OTP suppresses guard-BIF status
//!   for a name a module locally overrides via `-import`/local definition.
//!   This is not tracked here, so an overriding module's same-named local
//!   function is treated as the guard BIF. This only matters for the exotic
//!   case of shadowing a guard BIF name, and again errs toward leaving the
//!   filter intact.
//!
//! The guard-BIF / type-test / operator-classification tables are ported from
//! `erl_internal` (`lib/stdlib/src/erl_internal.erl`): `guard_bif/2`,
//! `type_test/2` (= `new_type_test` `orelse` `old_type_test`), and `op_type/2`.

use crate::erl_ast::{BinOpKind, Expr, MapEntry, UnaryOpKind};

/// Returns `true` if `expr` passes this module's context-limited
/// syntactic approximation of a guard test.
///
/// Mirrors `erl_lint:is_guard_test/1`: the top level recognises a call to
/// a type test specially (so `is_record/2` with a literal record name is a
/// guard test), then falls through to the general guard-expression grammar.
/// A `true` result means "this filter stays a guard under the module-level
/// exclusions documented above"; it is not OTP's full context-sensitive
/// verdict (see the record-definition and override caveats in the module
/// documentation).
pub fn is_guard_test(expr: &Expr) -> bool {
    match expr {
        // A local call to a type-test BIF is a guard test when its arguments
        // are guard expressions. `erl_lint:is_guard_test2` clause for
        // `{call,_,{atom,_,Test},As}`.
        Expr::Call { callee, args, .. } => match callee.as_ref() {
            Expr::Atom { value, .. } if is_type_test(value.as_str(), args.len()) => {
                // Special case for `is_record/2`: OTP requires the second
                // argument to be a literal atom (the record name). When it
                // is anything else, the call is NOT a guard test. See
                // `erl_lint:is_guard_test2/2` at lib/stdlib/src/erl_lint.erl
                // lines 2937-2941:
                //   true when Test =:= is_record, A =:= 2 ->
                //       case As of
                //           [_,{atom,_,_}] -> is_gexpr_list(As, Info);
                //           _ -> false
                //       end;
                // This is a structural rule independent of whether a record
                // with that name actually exists.
                if value.as_str() == "is_record"
                    && args.len() == 2
                    && !matches!(&args[1], Expr::Atom { .. })
                {
                    return false;
                }
                is_gexpr_list(args)
            }
            // `erlang:is_record/2` rewrites to the local `is_record` form in
            // OTP (erl_lint:is_guard_test2's remote clause), so it shares the
            // literal-record-name rule: a non-atom record name means the call
            // is an ordinary body expression, not a guard test.
            Expr::Remote {
                module, function, ..
            } if args.len() == 2
                && matches!(module.as_ref(), Expr::Atom { value, .. } if value.as_str() == "erlang")
                && matches!(function.as_ref(), Expr::Atom { value, .. } if value.as_str() == "is_record") =>
            {
                matches!(&args[1], Expr::Atom { .. }) && is_gexpr_list(args)
            }
            _ => is_gexpr(expr),
        },
        // "Everything else is a guard expression."
        _ => is_gexpr(expr),
    }
}

/// Test whether `expr` is a valid guard expression (`erl_lint:is_gexpr/2`).
fn is_gexpr(expr: &Expr) -> bool {
    match expr {
        // Literals and variables.
        Expr::Var { .. }
        | Expr::Char { .. }
        | Expr::Integer { .. }
        | Expr::BigInteger { .. }
        | Expr::Float { .. }
        | Expr::Atom { .. }
        | Expr::String { .. }
        | Expr::Nil { .. } => true,

        // Containers.
        Expr::Cons { .. } => {
            let mut rest = expr;
            while let Expr::Cons { head, tail, .. } = rest {
                if !is_gexpr(head) {
                    return false;
                }
                rest = tail;
            }
            is_gexpr(rest)
        }
        Expr::Tuple { elements, .. } => is_gexpr_list(elements),
        Expr::Map { entries, .. } => is_map_fields(entries),
        Expr::MapUpdate { base, entries, .. } => is_gexpr(base) && is_map_fields(entries),

        // Records. OTP's is_gexpr has a construction clause only
        // (`{record,_,Name,Inits}`, erl_lint.erl:2978); a record *update*
        // (`{record,_,E,Name,Inits}`) falls to the `false` fallback
        // (erl_lint.erl:3008). Without a resolved record table the
        // construction is accepted when every supplied field value is a
        // guard expression (see the module doc; conservative toward
        // classifying as a guard test).
        Expr::RecordIndex { .. } => true,
        Expr::RecordFieldAccess { base, .. } => is_gexpr(base),
        Expr::Record {
            base: None, fields, ..
        } => fields.iter().all(|fi| is_gexpr(&fi.value)),
        Expr::Record { base: Some(_), .. } => false,

        // Bitstrings: each element value is a gexpr; size is `default` or gexpr.
        Expr::Bin { elements, .. } => elements
            .iter()
            .all(|el| is_gexpr(&el.value) && el.size.as_ref().map(|s| is_gexpr(s)).unwrap_or(true)),

        // Calls.
        Expr::Call { callee, args, .. } => is_gexpr_call(callee, args),

        // Unary / binary operators.
        Expr::UnaryOp { op, operand, .. } => is_gexpr_unary_op(*op) && is_gexpr(operand),
        Expr::BinOp {
            op, left, right, ..
        } => match op {
            // andalso / orelse are always guard-legal when both sides are.
            BinOpKind::AndAlso | BinOpKind::OrElse => is_gexpr(left) && is_gexpr(right),
            _ => is_gexpr_binary_op(*op) && is_gexpr(left) && is_gexpr(right),
        },

        // Everything else (case, if, fun, block, comprehensions, send, ...).
        _ => false,
    }
}

/// Guard-expression check for a call's callee + args.
///
/// Local call (`Expr::Atom` callee): the name must be a guard BIF.
/// Remote call (`Expr::Remote` with `erlang` module): the function must be a
/// guard BIF or a guard-legal operator-as-function. Both require gexpr args.
fn is_gexpr_call(callee: &Expr, args: &[Expr]) -> bool {
    match callee {
        Expr::Atom { value, .. } => is_guard_bif(value.as_str(), args.len()) && is_gexpr_list(args),
        Expr::Remote {
            module, function, ..
        } => match (module.as_ref(), function.as_ref()) {
            (Expr::Atom { value: m, .. }, Expr::Atom { value: f, .. })
                if m.as_str() == "erlang" =>
            {
                let f = f.as_str();
                let a = args.len();
                (is_guard_bif(f, a) || is_gexpr_op_name(f, a)) && is_gexpr_list(args)
            }
            _ => false,
        },
        _ => false,
    }
}

fn is_gexpr_list(exprs: &[Expr]) -> bool {
    exprs.iter().all(is_gexpr)
}

fn is_map_fields(entries: &[MapEntry]) -> bool {
    entries
        .iter()
        .all(|e| is_gexpr(&e.key) && is_gexpr(&e.value))
}

// ---------------------------------------------------------------------------
// erl_internal tables (ported faithfully)
// ---------------------------------------------------------------------------

/// `erl_internal:guard_bif/2`: guard BIFs, falling through to
/// `new_type_test/2` only (erl_internal.erl:104:
/// `guard_bif(Name, A) -> new_type_test(Name, A).`). Old-style type tests
/// (`integer/1`, `list/1`, ...) are NOT guard BIFs: they are accepted only at
/// the top level of `is_guard_test` (mirroring `erl_lint:is_guard_test2`),
/// never nested inside a guard expression via `is_gexpr`.
fn is_guard_bif(name: &str, arity: usize) -> bool {
    matches!(
        (name, arity),
        ("abs", 1)
            | ("binary_part", 2)
            | ("binary_part", 3)
            | ("bit_size", 1)
            | ("byte_size", 1)
            | ("ceil", 1)
            | ("element", 2)
            | ("float", 1)
            | ("floor", 1)
            | ("hd", 1)
            | ("is_integer", 3)
            | ("is_map_key", 2)
            | ("length", 1)
            | ("map_size", 1)
            | ("map_get", 2)
            | ("max", 2)
            | ("min", 2)
            | ("node", 0)
            | ("node", 1)
            | ("round", 1)
            | ("self", 0)
            | ("size", 1)
            | ("tl", 1)
            | ("trunc", 1)
            | ("tuple_size", 1)
    ) || is_new_type_test(name, arity)
}

/// `erl_internal:type_test/2` (= `new_type_test` `orelse` `old_type_test`).
fn is_type_test(name: &str, arity: usize) -> bool {
    is_new_type_test(name, arity) || is_old_type_test(name, arity)
}

/// `erl_internal:new_type_test/2`.
fn is_new_type_test(name: &str, arity: usize) -> bool {
    matches!(
        (name, arity),
        ("is_atom", 1)
            | ("is_binary", 1)
            | ("is_bitstring", 1)
            | ("is_boolean", 1)
            | ("is_float", 1)
            | ("is_function", 1)
            | ("is_function", 2)
            | ("is_integer", 1)
            | ("is_list", 1)
            | ("is_map", 1)
            | ("is_number", 1)
            | ("is_pid", 1)
            | ("is_port", 1)
            | ("is_record", 1)
            | ("is_record", 2)
            | ("is_record", 3)
            | ("is_reference", 1)
            | ("is_tuple", 1)
    )
}

/// `erl_internal:old_type_test/2`.
fn is_old_type_test(name: &str, arity: usize) -> bool {
    matches!(
        (name, arity),
        ("integer", 1)
            | ("float", 1)
            | ("number", 1)
            | ("atom", 1)
            | ("list", 1)
            | ("tuple", 1)
            | ("pid", 1)
            | ("reference", 1)
            | ("port", 1)
            | ("binary", 1)
            | ("record", 2)
            | ("function", 1)
    )
}

/// Whether an `erlang:Op(...)` call names a guard-legal operator
/// (`erl_internal:op_type/2` -> arith / bool / comp; list and send are not
/// guard-legal). Used only for the remote-call-as-operator path of `is_gexpr`.
fn is_gexpr_op_name(name: &str, arity: usize) -> bool {
    matches!(
        op_type(name, arity),
        Some(OpType::Arith | OpType::Bool | OpType::Comp)
    )
}

/// Whether a binary [`BinOpKind`] is guard-legal (arith / bool / comp; the
/// `++`/`--` list ops and `!` send are not).
fn is_gexpr_binary_op(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::Add
            | BinOpKind::Sub
            | BinOpKind::Mul
            | BinOpKind::Div
            | BinOpKind::IntDiv
            | BinOpKind::Rem
            | BinOpKind::Band
            | BinOpKind::Bor
            | BinOpKind::Bxor
            | BinOpKind::Bsl
            | BinOpKind::Bsr
            | BinOpKind::And
            | BinOpKind::Or
            | BinOpKind::Xor
            | BinOpKind::Eq
            | BinOpKind::Ne
            | BinOpKind::Le
            | BinOpKind::Lt
            | BinOpKind::Ge
            | BinOpKind::Gt
            | BinOpKind::ExactEq
            | BinOpKind::ExactNe
    )
}

/// Whether a unary [`UnaryOpKind`] is guard-legal.
fn is_gexpr_unary_op(op: UnaryOpKind) -> bool {
    // `+` / `-` are arith, `bnot` is arith, `not` is bool -- all guard-legal.
    matches!(
        op,
        UnaryOpKind::Plus | UnaryOpKind::Minus | UnaryOpKind::Bnot | UnaryOpKind::Not
    )
}

#[derive(Clone, Copy)]
enum OpType {
    Arith,
    Bool,
    Comp,
}

/// `erl_internal:op_type/2` for the operator names that can appear as
/// `erlang:Op(...)`. Returns `None` for unknown / non-guard (`list`, `send`).
fn op_type(name: &str, arity: usize) -> Option<OpType> {
    match (name, arity) {
        ("+", 1) | ("-", 1) | ("bnot", 1) => Some(OpType::Arith),
        ("+", 2)
        | ("-", 2)
        | ("*", 2)
        | ("/", 2)
        | ("div", 2)
        | ("rem", 2)
        | ("band", 2)
        | ("bor", 2)
        | ("bxor", 2)
        | ("bsl", 2)
        | ("bsr", 2) => Some(OpType::Arith),
        ("not", 1) => Some(OpType::Bool),
        ("and", 2) | ("or", 2) | ("xor", 2) => Some(OpType::Bool),
        ("==", 2)
        | ("/=", 2)
        | ("=<", 2)
        | ("<", 2)
        | (">=", 2)
        | (">", 2)
        | ("=:=", 2)
        | ("=/=", 2) => Some(OpType::Comp),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erl_ast::{Anno, RecordFieldInit};
    use erly_symbols::Atom;

    fn atom(s: &str) -> Expr {
        Expr::Atom {
            value: s.parse::<Atom>().unwrap(),
            anno: Anno::new(1),
        }
    }

    fn var(s: &str) -> Expr {
        Expr::Var {
            name: s.parse::<Atom>().unwrap(),
            anno: Anno::new(1),
        }
    }

    fn local_call(name: &str, args: Vec<Expr>) -> Expr {
        Expr::Call {
            callee: Box::new(atom(name)),
            args,
            anno: Anno::new(1),
        }
    }

    fn remote_call(module: &str, function: &str, args: Vec<Expr>) -> Expr {
        Expr::Call {
            callee: Box::new(Expr::Remote {
                module: Box::new(atom(module)),
                function: Box::new(atom(function)),
                anno: Anno::new(1),
            }),
            args,
            anno: Anno::new(1),
        }
    }

    fn binop(op: BinOpKind, l: Expr, r: Expr) -> Expr {
        Expr::BinOp {
            op,
            left: Box::new(l),
            right: Box::new(r),
            anno: Anno::new(1),
        }
    }

    #[test]
    fn literals_and_vars_are_guard_tests() {
        assert!(is_guard_test(&var("X")));
        assert!(is_guard_test(&atom("ok")));
        assert!(is_guard_test(&Expr::Integer {
            value: 1,
            anno: Anno::new(1)
        }));
    }

    #[test]
    fn type_test_calls_are_guard_tests() {
        assert!(is_guard_test(&local_call("is_integer", vec![var("X")])));
        assert!(is_guard_test(&local_call("is_atom", vec![var("X")])));
        // old-style type test
        assert!(is_guard_test(&local_call("integer", vec![var("X")])));
    }

    #[test]
    fn guard_bif_calls_are_guard_tests() {
        assert!(is_guard_test(&local_call(
            "element",
            vec![
                Expr::Integer {
                    value: 1,
                    anno: Anno::new(1)
                },
                var("T")
            ]
        )));
        assert!(is_guard_test(&local_call("byte_size", vec![var("B")])));
    }

    #[test]
    fn non_guard_local_call_is_not_a_guard_test() {
        // `f(X)` -- not a guard BIF.
        assert!(!is_guard_test(&local_call("f", vec![var("X")])));
    }

    #[test]
    fn erlang_remote_guard_bif_is_a_guard_test() {
        assert!(is_guard_test(&remote_call(
            "erlang",
            "is_integer",
            vec![var("X")]
        )));
    }

    #[test]
    fn is_record_2_with_atom_record_name_is_a_guard_test() {
        // OTP's `is_record/2` is a guard test ONLY when the second argument
        // is an atom literal (the record name). See erl_lint.erl:2937-2941.
        assert!(is_guard_test(&local_call(
            "is_record",
            vec![var("X"), atom("my_record")]
        )));
    }

    #[test]
    fn is_record_2_with_variable_record_name_is_not_a_guard_test() {
        // Second argument is a variable -- OTP rejects this as a guard test
        // even though the call shape is `is_record/2`. The rewrite pass
        // must agree so it does not desugar `andalso`/`orelse` inside such
        // an expression incorrectly.
        assert!(!is_guard_test(&local_call(
            "is_record",
            vec![var("X"), var("Name")]
        )));
    }

    #[test]
    fn is_record_2_with_non_atom_literal_record_name_is_not_a_guard_test() {
        // Second argument is an integer -- still not a guard test per OTP.
        assert!(!is_guard_test(&local_call(
            "is_record",
            vec![
                var("X"),
                Expr::Integer {
                    value: 42,
                    anno: Anno::new(1),
                },
            ],
        )));
    }

    #[test]
    fn non_erlang_remote_call_is_not_a_guard_test() {
        assert!(!is_guard_test(&remote_call(
            "lists",
            "member",
            vec![var("X"), var("L")]
        )));
    }

    #[test]
    fn andalso_of_guard_tests_is_a_guard_test() {
        let g = binop(
            BinOpKind::AndAlso,
            local_call("is_integer", vec![var("X")]),
            local_call("is_atom", vec![var("Y")]),
        );
        assert!(is_guard_test(&g));
    }

    #[test]
    fn andalso_of_non_guard_calls_is_not_a_guard_test() {
        let g = binop(
            BinOpKind::AndAlso,
            local_call("f", vec![var("X")]),
            local_call("g", vec![var("X")]),
        );
        assert!(!is_guard_test(&g));
    }

    #[test]
    fn comparison_and_arith_ops_are_guard_tests() {
        assert!(is_guard_test(&binop(BinOpKind::Lt, var("X"), var("Y"))));
        assert!(is_guard_test(&binop(BinOpKind::Add, var("X"), var("Y"))));
    }

    #[test]
    fn list_append_and_send_ops_are_not_guard_tests() {
        // `++` is a list op; `!` is send -- neither is guard-legal.
        assert!(!is_guard_test(&binop(
            BinOpKind::ListAppend,
            var("X"),
            var("Y")
        )));
        assert!(!is_guard_test(&binop(
            BinOpKind::Send,
            var("Pid"),
            var("Msg")
        )));
    }

    #[test]
    fn nested_old_type_test_is_not_a_guard_bif() {
        // Old-style type tests (`integer/1`, `list/1`, ...) are valid only at
        // the top level of is_guard_test (handled specially there), NEVER
        // nested inside a guard expression. erl_internal:guard_bif/2 falls
        // through to new_type_test/2 only (erl_internal.erl:104), so the
        // nested-call path (is_gexpr_call -> is_guard_bif) must reject them.
        //
        // `not integer(X)` is a UnaryOp(Not) over a local call `integer(X)`.
        // The inner call must NOT be a guard expression, so the whole thing is
        // not a guard test.
        let inner = local_call("integer", vec![var("X")]);
        assert!(
            !is_gexpr(&inner),
            "old-style type test nested in a guard expression is not a gexpr"
        );
        let not_integer = Expr::UnaryOp {
            op: UnaryOpKind::Not,
            operand: Box::new(inner),
            anno: Anno::new(1),
        };
        assert!(
            !is_guard_test(&not_integer),
            "`not integer(X)` is not a guard test (nested old-style type test)"
        );

        // New-style type tests ARE valid nested. `not is_integer(X)` is a
        // guard test.
        let not_is_integer = Expr::UnaryOp {
            op: UnaryOpKind::Not,
            operand: Box::new(local_call("is_integer", vec![var("X")])),
            anno: Anno::new(1),
        };
        assert!(
            is_guard_test(&not_is_integer),
            "`not is_integer(X)` is a guard test (new-style type test nested)"
        );
    }

    #[test]
    fn top_level_old_type_test_remains_a_guard_test() {
        // Regression guard: the top-level special-casing of type tests in
        // is_guard_test still accepts a bare old-style type test.
        assert!(is_guard_test(&local_call("integer", vec![var("X")])));
        assert!(is_guard_test(&local_call("list", vec![var("L")])));
    }

    #[test]
    fn case_and_block_are_not_guard_tests() {
        let case = Expr::Case {
            subject: Box::new(var("X")),
            clauses: vec![],
            anno: Anno::new(1),
        };
        assert!(!is_guard_test(&case));
        let block = Expr::Block {
            body: vec![atom("ok")],
            anno: Anno::new(1),
        };
        assert!(!is_guard_test(&block));
    }

    #[test]
    fn remote_is_record_2_with_atom_record_name_is_a_guard_test() {
        let call = remote_call("erlang", "is_record", vec![var("X"), atom("rec")]);
        assert!(is_guard_test(&call));
    }

    #[test]
    fn remote_is_record_2_with_variable_record_name_is_not_a_guard_test() {
        // OTP rewrites `erlang:is_record/2` to the local form before the
        // literal-record-name rule applies (erl_lint:is_guard_test2), so
        // the remote spelling obeys the same rule.
        let call = remote_call("erlang", "is_record", vec![var("X"), var("Name")]);
        assert!(!is_guard_test(&call));
    }

    #[test]
    fn record_construction_with_guard_expr_fields_is_a_guard_test() {
        let rec = Expr::Record {
            base: None,
            name: crate::erl_ast::RecordName::Local {
                name: "rec".parse::<Atom>().unwrap(),
            },
            fields: vec![RecordFieldInit {
                name: crate::erl_ast::RecordFieldInitName::Named("rec".parse::<Atom>().unwrap()),
                value: var("V"),
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        };
        assert!(is_gexpr(&rec));
    }

    #[test]
    fn record_update_is_not_a_guard_expression() {
        // OTP's is_gexpr has no clause for a record update; it falls to
        // the false fallback (erl_lint.erl:3008).
        let update = Expr::Record {
            base: Some(Box::new(var("R"))),
            name: crate::erl_ast::RecordName::Local {
                name: "rec".parse::<Atom>().unwrap(),
            },
            fields: vec![RecordFieldInit {
                name: crate::erl_ast::RecordFieldInitName::Named("rec".parse::<Atom>().unwrap()),
                value: var("V"),
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        };
        assert!(!is_gexpr(&update));
        assert!(!is_guard_test(&update));
    }
}
