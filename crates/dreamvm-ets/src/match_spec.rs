//! Match-spec compiler and interpreter for ETS.
//!
//! # What this module is
//!
//! Implements the match-spec format used by `ets:select/2`, `ets:match/2`,
//! and `ets:match_object/2`. A match spec is a list of clauses:
//!
//! ```erlang
//! [{MatchHead, [Guard...], [ResultExpr]}]
//! ```
//!
//! This module compiles match specs into a Rust IR (`MatchSpec`) and
//! interprets them against candidate objects.
//!
//! # OTP citation
//!
//! Match specs are defined in `erts/emulator/beam/erl_db_util.c`:
//! - `db_match_compile` (line 1000+): compiles a list of match-spec clauses.
//! - `db_prog_match` (line 1300+): runs a compiled match-spec program.
//! - Guard language: `erts/emulator/beam/erl_db_util.h`, `DMC_*` opcodes.
//!
//! # Supported match-spec language
//!
//! The interpreter covers the subset used by gen_server / supervisor /
//! Phoenix.PubSub / Phoenix.Tracker, plus the `ets:match`/`match_object`/
//! `match_delete` family and `ets:select/{1,2,3}` batched traversal (B5).
//!
//! ## Match head patterns
//! - Atom `'_'` (wildcard): matches any term, no binding.
//! - Atoms `'$1'` .. `'$255'`: bind the matching element to variable N.
//! - Literal `Term` (integer, float, atom != `'_'` and not `'$N'`): exact match.
//! - Tuple pattern `{P1, P2, ...}`: matches a tuple element-wise.
//!
//! ## Guards (the common subset used by Phoenix.PubSub and gen_server)
//! - `{'==', Expr, Expr}` -- ARITHMETIC equality (number-coercing:
//!   `1 == 1.0` is true). Uses `Term::cmp_equiv_eq` (OTP match-spec
//!   `CMP_EQ`, `erl_db_util.h:47`).
//! - `{'/=', Expr, Expr}` -- arithmetic inequality (inverse of `==`).
//! - `{'=:=', Expr, Expr}` -- EXACT equality (no coercion: `1 =:= 1.0` is
//!   false). Delegates to `Term`'s `PartialEq` (`=:=` semantics).
//! - `{'=/=', Expr, Expr}` -- exact inequality.
//! - `{'<', Expr, Expr}`, `{'>', Expr, Expr}`, `{'=<', Expr, Expr}`, `{'>=', Expr, Expr}`
//!   -- BEAM total term order via `Term`'s `Ord` (number < atom < reference
//!   < fun < port < pid < tuple < map < nil < list < binary; arithmetic order
//!   within numbers). OTP: `erts/emulator/beam/utils.c` `compare_terms`.
//! - `{'is_integer', Expr}`, `{'is_atom', Expr}`, `{'is_float', Expr}`,
//!   `{'is_list', Expr}`, `{'is_tuple', Expr}`, `{'is_binary', Expr}`,
//!   `{'is_pid', Expr}`, `{'is_number', Expr}`.
//! - `{'not', Guard}`, `{'and', Guard, Guard}`, `{'or', Guard, Guard}`.
//!
//! ## Result/guard expressions
//! - `'$_'` -- the entire matched object.
//! - `'$$'` -- `[$1, $2, ...]` (the bound variables as a list).
//! - `'$N'` (N >= 1) -- the value of variable N.
//! - Literal term -- the literal.
//! - `{{E1, E2, ...}}` -- the OTP tuple CONSTRUCTOR: an arity-1 tuple whose
//!   sole element is itself a tuple builds `{E1, E2, ...}`. A bare
//!   `{E1, E2, ...}` is REJECTED (badarg), matching OTP's strict `dmc_expr`
//!   ("tuples are written {{ ... }}").
//! - `{element, N, E}` -- extract element N from the tuple produced by E.
//!
//! ## Deferred guard forms
//!
//! - `'orelse'`, `'andalso'` with side effects.
//! - Arithmetic guard calls (`'+/2'` etc.).
//! - BIF guard calls beyond `element` (`size/1`, etc. inside guards).
//!
//! Engineering reason: these require re-entering the BEAM interpreter or
//! implementing a mini-evaluator; the common subset above covers the
//! gen_server / Phoenix.PubSub / Phoenix.Tracker acceptance test load.

use dreamvm_term::{Repr, Term};

// ---------------------------------------------------------------------------
// Pattern IR
// ---------------------------------------------------------------------------

/// A compiled match-head pattern element.
#[derive(Debug, Clone)]
pub enum Pattern {
    /// Wildcard: matches any term, no binding.
    ///
    /// OTP: atom `'_'` in match head.
    Wildcard,
    /// Variable binding: matches any term and binds to slot N (1-based).
    ///
    /// OTP: atoms `'$1'` .. `'$255'` in match head.
    Variable(u32),
    /// Literal: exact structural match.
    ///
    /// OTP: any term that is not `'_'` or `'$N'`.
    Literal(Term),
    /// Tuple pattern: matches a tuple element-wise.
    ///
    /// OTP: `{P1, P2, ...}` in match head.
    Tuple(Vec<Pattern>),
}

// ---------------------------------------------------------------------------
// Guard IR
// ---------------------------------------------------------------------------

/// A guard expression in the compiled match-spec.
#[derive(Debug, Clone)]
pub enum Guard {
    /// `{'==', A, B}` -- arithmetic equality (number-coercing: `1 == 1.0`).
    Eq(Expr, Expr),
    /// `{'/=', A, B}` -- arithmetic inequality (inverse of `==`).
    Ne(Expr, Expr),
    /// `{'=:=', A, B}` -- exact equality (no coercion: `1 =:= 1.0` is false).
    ExactEq(Expr, Expr),
    /// `{'=/=', A, B}` -- exact inequality.
    ExactNe(Expr, Expr),
    /// `{'<', A, B}`.
    Lt(Expr, Expr),
    /// `{'>', A, B}`.
    Gt(Expr, Expr),
    /// `{'=<', A, B}`.
    Le(Expr, Expr),
    /// `{'>=', A, B}`.
    Ge(Expr, Expr),
    /// `{'is_integer', E}`.
    IsInteger(Expr),
    /// `{'is_atom', E}`.
    IsAtom(Expr),
    /// `{'is_float', E}`.
    IsFloat(Expr),
    /// `{'is_list', E}`.
    IsList(Expr),
    /// `{'is_tuple', E}`.
    IsTuple(Expr),
    /// `{'is_binary', E}`.
    IsBinary(Expr),
    /// `{'is_pid', E}`.
    IsPid(Expr),
    /// `{'is_number', E}`.
    IsNumber(Expr),
    /// `{'is_reference', E}`.
    IsReference(Expr),
    /// `{'is_port', E}`.
    IsPort(Expr),
    /// `{'is_function', E}`.
    IsFunction(Expr),
    /// `{'is_map', E}`.
    IsMap(Expr),
    /// `{'is_boolean', E}`.
    IsBoolean(Expr),
    /// `{'not', G}`.
    Not(Box<Guard>),
    /// `{'and', G1, G2}`.
    And(Box<Guard>, Box<Guard>),
    /// `{'or', G1, G2}`.
    Or(Box<Guard>, Box<Guard>),
    /// `{'andalso', G1, G2}` -- short-circuit AND. In DREAM's match-spec
    /// evaluator (no side effects in sub-guards), semantically equivalent
    /// to `And` but kept as a distinct arm so error reporting and future
    /// short-circuit-evaluation-divergence stays principled.
    AndAlso(Box<Guard>, Box<Guard>),
    /// `{'orelse', G1, G2}` -- short-circuit OR.
    OrElse(Box<Guard>, Box<Guard>),
    /// `{'xor', G1, G2}`.
    Xor(Box<Guard>, Box<Guard>),
}

// ---------------------------------------------------------------------------
// Result expression IR
// ---------------------------------------------------------------------------

/// A result expression in the compiled match-spec.
#[derive(Debug, Clone)]
pub enum Expr {
    /// `'$_'` -- the entire matched object.
    MatchedObject,
    /// `'$$'` -- list of all bound variables `[$1, $2, ...]`.
    AllVars,
    /// `'$N'` -- value of variable N.
    Var(u32),
    /// Literal term.
    Literal(Term),
    /// Tuple constructor: `{E1, E2, ...}`.
    Tuple(Vec<Expr>),
    /// `{element, N, E}` -- extract element N from tuple produced by E.
    ///
    /// Deferred in guards at v0.3; available in result exprs.
    Element(usize, Box<Expr>),
}

// ---------------------------------------------------------------------------
// MatchSpecClause
// ---------------------------------------------------------------------------

/// A single compiled match-spec clause: `{MatchHead, [Guards], ResultExpr}`.
///
/// OTP: `MatchProg` struct in `erl_db_util.h`.
#[derive(Debug, Clone)]
pub struct MatchSpecClause {
    /// Compiled match-head pattern.
    pub head: Pattern,
    /// Compiled guard conjunction.
    pub guards: Vec<Guard>,
    /// Compiled result expression.
    pub result: Expr,
}

// ---------------------------------------------------------------------------
// MatchSpec
// ---------------------------------------------------------------------------

/// A compiled match specification.
///
/// The result of `compile_match_spec`. Applied to objects via [`MatchSpec::run`].
#[derive(Debug, Clone)]
pub struct MatchSpec {
    /// Ordered list of clauses. Applied left-to-right; first match wins.
    pub clauses: Vec<MatchSpecClause>,
}

impl MatchSpec {
    /// Run this match spec against a candidate object.
    ///
    /// Returns `Some(result_term)` if any clause matches; `None` if no clause
    /// matches (the object is excluded from the `select` result).
    ///
    /// OTP source: `erl_db_util.c::db_prog_match` (line 1300+). The DREAM
    /// interpreter mirrors the BEAM DMC opcode semantics for the v0.3 guard
    /// subset.
    pub fn run(&self, obj: &Term) -> Option<Term> {
        for clause in &self.clauses {
            // Try to bind variables from the match head.
            let max_var = max_var_in_pattern(&clause.head);
            let mut bindings: Vec<Option<Term>> = vec![None; (max_var as usize).saturating_add(1)];

            if match_pattern(&clause.head, obj, &mut bindings) {
                // Check guards.
                let all_guards_pass = clause
                    .guards
                    .iter()
                    .all(|g| eval_guard(g, obj, &bindings).unwrap_or(false));
                if all_guards_pass {
                    let result = eval_expr(&clause.result, obj, &bindings);
                    return Some(result);
                }
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// compile_match_spec
// ---------------------------------------------------------------------------

/// Compile a match specification from the BEAM term representation.
///
/// The input `spec` is a BEAM list of clauses: `[{Head, Guards, Body}]`.
///
/// Returns `Err(String)` with a human-readable description if the match spec
/// is malformed.
///
/// OTP source: `erl_db_util.c::db_match_compile` (line 1000+).
pub fn compile_match_spec(spec: &Term) -> Result<MatchSpec, String> {
    let clauses_raw = term_to_list(spec).ok_or("match spec must be a list")?;
    let mut clauses = Vec::with_capacity(clauses_raw.len());
    for (i, clause) in clauses_raw.into_iter().enumerate() {
        let Repr::Tuple(elems) = &clause.0 else {
            return Err(format!(
                "clause {i}: must be a 3-tuple {{Head, Guards, Body}}"
            ));
        };
        if elems.len() != 3 {
            return Err(format!(
                "clause {i}: match-spec clause must be a 3-tuple, got arity {}",
                elems.len()
            ));
        }
        let head = compile_pattern(&elems[0]).map_err(|e| format!("clause {i} head: {e}"))?;
        let guard_list =
            term_to_list(&elems[1]).ok_or_else(|| format!("clause {i}: guards must be a list"))?;
        let mut guards = Vec::with_capacity(guard_list.len());
        for g in guard_list {
            guards.push(compile_guard(&g).map_err(|e| format!("clause {i} guard: {e}"))?);
        }
        // OTP: match-spec body is `[Expr]` -- a list of expressions; the value
        // of the LAST expression is returned.  Most real specs use a
        // single-element list like `['$_']` or `['$2']`.
        //
        // Source: erl_db_util.c::compile_guard_expr -- iterates the body list,
        // emits matchWaste for all but the last element, then emits matchReturn
        // for the last.
        //
        // For backwards compatibility with callers that pass a bare Expr (not a
        // list), we also keep the bare-Expr path working.
        let result = compile_body(&elems[2]).map_err(|e| format!("clause {i} body: {e}"))?;
        clauses.push(MatchSpecClause {
            head,
            guards,
            result,
        });
    }
    Ok(MatchSpec { clauses })
}

// ---------------------------------------------------------------------------
// Pattern compilation
// ---------------------------------------------------------------------------

fn compile_pattern(t: &Term) -> Result<Pattern, String> {
    match &t.0 {
        Repr::Atom(a) => {
            let name = a.atom().as_str().to_owned();
            if name == "_" {
                Ok(Pattern::Wildcard)
            } else if let Some(n) = parse_dollar_var(&name) {
                Ok(Pattern::Variable(n))
            } else {
                Ok(Pattern::Literal(t.clone()))
            }
        }
        Repr::Tuple(elems) => {
            let pats: Result<Vec<_>, _> = elems.iter().map(compile_pattern).collect();
            Ok(Pattern::Tuple(pats?))
        }
        _ => Ok(Pattern::Literal(t.clone())),
    }
}

// ---------------------------------------------------------------------------
// Guard compilation
// ---------------------------------------------------------------------------

fn compile_guard(t: &Term) -> Result<Guard, String> {
    let Repr::Tuple(elems) = &t.0 else {
        return Err(format!("guard must be a tuple, got {:?}", t));
    };
    if elems.is_empty() {
        return Err("guard tuple is empty".to_string());
    }
    let op = atom_name(&elems[0]).ok_or_else(|| "guard operator must be an atom".to_string())?;
    match op.as_str() {
        "==" | "=:=" => {
            check_arity(elems, 3, &op)?;
            let a = compile_expr(&elems[1])?;
            let b = compile_expr(&elems[2])?;
            if op == "==" {
                Ok(Guard::Eq(a, b))
            } else {
                Ok(Guard::ExactEq(a, b))
            }
        }
        "/=" | "=/=" => {
            check_arity(elems, 3, &op)?;
            let a = compile_expr(&elems[1])?;
            let b = compile_expr(&elems[2])?;
            if op == "/=" {
                Ok(Guard::Ne(a, b))
            } else {
                Ok(Guard::ExactNe(a, b))
            }
        }
        "<" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::Lt(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        ">" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::Gt(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        "=<" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::Le(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        ">=" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::Ge(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        "is_integer" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsInteger(compile_expr(&elems[1])?))
        }
        "is_atom" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsAtom(compile_expr(&elems[1])?))
        }
        "is_float" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsFloat(compile_expr(&elems[1])?))
        }
        "is_list" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsList(compile_expr(&elems[1])?))
        }
        "is_tuple" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsTuple(compile_expr(&elems[1])?))
        }
        "is_binary" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsBinary(compile_expr(&elems[1])?))
        }
        "is_pid" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsPid(compile_expr(&elems[1])?))
        }
        "is_number" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsNumber(compile_expr(&elems[1])?))
        }
        "is_reference" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsReference(compile_expr(&elems[1])?))
        }
        "is_port" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsPort(compile_expr(&elems[1])?))
        }
        "is_function" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsFunction(compile_expr(&elems[1])?))
        }
        "is_map" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsMap(compile_expr(&elems[1])?))
        }
        "is_boolean" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::IsBoolean(compile_expr(&elems[1])?))
        }
        "not" => {
            check_arity(elems, 2, &op)?;
            Ok(Guard::Not(Box::new(compile_guard(&elems[1])?)))
        }
        "and" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::And(
                Box::new(compile_guard(&elems[1])?),
                Box::new(compile_guard(&elems[2])?),
            ))
        }
        "or" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::Or(
                Box::new(compile_guard(&elems[1])?),
                Box::new(compile_guard(&elems[2])?),
            ))
        }
        "andalso" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::AndAlso(
                Box::new(compile_guard(&elems[1])?),
                Box::new(compile_guard(&elems[2])?),
            ))
        }
        "orelse" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::OrElse(
                Box::new(compile_guard(&elems[1])?),
                Box::new(compile_guard(&elems[2])?),
            ))
        }
        "xor" => {
            check_arity(elems, 3, &op)?;
            Ok(Guard::Xor(
                Box::new(compile_guard(&elems[1])?),
                Box::new(compile_guard(&elems[2])?),
            ))
        }
        other => Err(format!(
            "unsupported guard operator '{other}'; supported: \
             ==, /=, =:=, =/=, <, >, =<, >=, is_integer, is_atom, \
             is_float, is_list, is_tuple, is_binary, is_pid, is_number, \
             is_reference, is_port, is_function, is_map, is_boolean, \
             not, and, or, andalso, orelse, xor. Arithmetic / bitwise / BIF \
             guard calls (size, length, hd, tl, +, -, band, bsl, ...) are \
             deferred."
        )),
    }
}

// ---------------------------------------------------------------------------
// Result expression compilation
// ---------------------------------------------------------------------------

fn compile_expr(t: &Term) -> Result<Expr, String> {
    match &t.0 {
        Repr::Atom(a) => {
            let name = a.atom().as_str().to_owned();
            if name == "$_" {
                Ok(Expr::MatchedObject)
            } else if name == "$$" {
                Ok(Expr::AllVars)
            } else if let Some(n) = parse_dollar_var(&name) {
                Ok(Expr::Var(n))
            } else {
                Ok(Expr::Literal(t.clone()))
            }
        }
        Repr::Tuple(elems) => {
            // Match-spec EXPR position is strict, mirroring OTP's `dmc_expr`
            // tuple branching (`erts/emulator/beam/erl_db_util.c`, the
            // `TAG_PRIMARY_BOXED` / `is_tuple` arm). Exactly three shapes are
            // legal; anything else is `badarg`:
            //
            //   1. `{{E1, E2, ...}}` -- an arity-1 tuple whose sole element is
            //      itself a tuple: the constant/expression tuple CONSTRUCTOR.
            //      OTP: `p[0] == make_arityval(1) && is_tuple(p[1])` ->
            //      `dmc_tuple`. The error message is literally "tuples are
            //      written {{ ... }}". Phoenix.Tracker's `not_in/2` relies on
            //      it: `{rep}` (rep a `{name, vsn}` tuple) compiles to the
            //      constant tuple value `{name, vsn}`.
            //
            //   2. `{Fun, Args...}` -- an arity >= 1 tuple led by an atom that
            //      is NOT a `$N` variable: a function/BIF call. OTP:
            //      `arityval(*p) >= 1 && is_atom(p[1]) && !db_is_variable(p[1])`
            //      -> `dmc_fun`. DREAM supports the single guard/result BIF it
            //      needs: `{element, N, E}`.
            //
            //   3. Anything else (a bare `{E1, E2}` with no double brace, a
            //      tuple led by a `$N` variable, etc.) -> `badarg`. OTP:
            //      "%T is neither a function call, nor a tuple (tuples are
            //      written {{ ... }})." Accepting it (the old lenient
            //      element-wise path) silently returned a different shape than
            //      OTP for a spec missing its double brace -- the
            //      "passes while reality is broken" anti-pattern.
            if elems.len() == 1
                && let Repr::Tuple(inner) = &elems[0].0
            {
                let sub: Result<Vec<_>, _> = inner.iter().map(compile_expr).collect();
                return Ok(Expr::Tuple(sub?));
            }
            // `{const, Value}` -- an explicit constant in guard/body position.
            //
            // OTP: `erl_db_util.c::dmc_expr` handles `{const, Value}` as a
            // "constant wrapper" that forces the value to be treated as a
            // literal rather than a pattern variable. This is used by
            // Phoenix.Tracker.State's match-spec guards to embed runtime values
            // (e.g. `{:/=, :"$5", {:const, remote_ref}}`) -- without `const`,
            // a tuple like `{name, vsn}` in guard position would be
            // misinterpreted as a function call.
            //
            // OTP source: `erl_db_util.c` `dmc_expr` -- the `{const, Expr}`
            // arm emits `matchPushC` (push-constant) + `matchReturn`.
            if elems.len() == 2
                && let Some(op) = atom_name(&elems[0])
                && op == "const"
            {
                return Ok(Expr::Literal(elems[1].clone()));
            }
            // `{element, N, E}` -- the one supported function call.
            if elems.len() == 3
                && let Some(op) = atom_name(&elems[0])
                && op == "element"
                && let Repr::Int(n) = &elems[1].0
            {
                let n = *n as usize;
                let inner = compile_expr(&elems[2])?;
                return Ok(Expr::Element(n, Box::new(inner)));
            }
            Err(format!(
                "{:?} is neither a function call nor a tuple in expr position \
                 (tuples are written {{{{ ... }}}}); OTP erl_db_util.c::dmc_expr \
                 rejects a bare tuple here",
                t
            ))
        }
        _ => Ok(Expr::Literal(t.clone())),
    }
}

// ---------------------------------------------------------------------------
// Body compilation
// ---------------------------------------------------------------------------

/// Compile a match-spec body.
///
/// OTP: the body element of a clause is a `[Expr]` list.  The compiled
/// program evaluates each expression in order; the value of the LAST
/// expression is the match result (all earlier results are discarded --
/// OTP emits `matchWaste` for them and `matchReturn` for the last).
///
/// For compatibility with internal callers (e.g. `build_dollar_dollar_spec`)
/// that already produce bare atoms like `'$$'` or `'$_'`, a bare (non-list)
/// term is also accepted and treated as a single-element body.
///
/// OTP source: `erl_db_util.c::compile_guard_expr` -- iterates the body
/// list, emitting `matchWaste` for intermediate elements and `matchReturn`
/// for the last.
fn compile_body(t: &Term) -> Result<Expr, String> {
    match &t.0 {
        // List form: [Expr1, Expr2, ..., ExprN] -- return value of ExprN.
        Repr::Cons(_) | Repr::Nil => {
            let exprs_raw =
                term_to_list(t).ok_or("match-spec body must be a proper list of expressions")?;
            if exprs_raw.is_empty() {
                return Err("match-spec body list is empty".to_string());
            }
            // We only need the last expression: earlier ones are discarded
            // (OTP's matchWaste semantics).  The common case is a single-element
            // list `['$_']`, which this handles correctly with no allocation overhead.
            let last = exprs_raw
                .into_iter()
                .last()
                .expect("non-empty checked above");
            compile_expr(&last)
        }
        // Bare-Expr form: kept for internal callers that build specs directly.
        _ => compile_expr(t),
    }
}

// ---------------------------------------------------------------------------
// Pattern matching
// ---------------------------------------------------------------------------

fn match_pattern(pat: &Pattern, term: &Term, bindings: &mut Vec<Option<Term>>) -> bool {
    match pat {
        Pattern::Wildcard => true,
        Pattern::Variable(n) => {
            let idx = *n as usize;
            if idx >= bindings.len() {
                bindings.resize(idx + 1, None);
            }
            match &bindings[idx] {
                None => {
                    bindings[idx] = Some(term.clone());
                    true
                }
                Some(existing) => existing == term,
            }
        }
        Pattern::Literal(lit) => lit == term,
        Pattern::Tuple(pats) => {
            let Repr::Tuple(elems) = &term.0 else {
                return false;
            };
            if pats.len() != elems.len() {
                return false;
            }
            pats.iter()
                .zip(elems.iter())
                .all(|(p, e)| match_pattern(p, e, bindings))
        }
    }
}

fn max_var_in_pattern(pat: &Pattern) -> u32 {
    match pat {
        Pattern::Wildcard | Pattern::Literal(_) => 0,
        Pattern::Variable(n) => *n,
        Pattern::Tuple(pats) => pats.iter().map(max_var_in_pattern).max().unwrap_or(0),
    }
}

// ---------------------------------------------------------------------------
// Guard evaluation
// ---------------------------------------------------------------------------

fn eval_guard(g: &Guard, obj: &Term, bindings: &[Option<Term>]) -> Option<bool> {
    match g {
        // `==` / `/=` are ARITHMETIC (number-coercing): `1 == 1.0` is true.
        // Reuse `Term::cmp_equiv_eq`, the canonical OTP `==` helper in
        // `dreamvm-term` (exact integer-vs-float comparison via
        // `compare_i64_to_float`, no f64 precision loss). This mirrors OTP's
        // match-spec `CMP_EQ` -- `erl_db_util.h:47`
        // (`(erts_cmp_proc(P, A, B, 0) == 0)`), the loose `==` with numeric
        // coercion used by `matchEq` / `matchEqualEq`.
        Guard::Eq(a, b) => {
            let av = eval_expr(a, obj, bindings);
            let bv = eval_expr(b, obj, bindings);
            Some(av.cmp_equiv_eq(&bv))
        }
        Guard::Ne(a, b) => {
            let av = eval_expr(a, obj, bindings);
            let bv = eval_expr(b, obj, bindings);
            Some(!av.cmp_equiv_eq(&bv))
        }
        // `=:=` / `=/=` are EXACT (no coercion): `1 =:= 1.0` is false. These
        // delegate to `Term`'s `PartialEq`, which implements `=:=` semantics.
        // OTP: match-spec `matchEqual` uses `eq` (exact), `utils.c`.
        Guard::ExactEq(a, b) => {
            let av = eval_expr(a, obj, bindings);
            let bv = eval_expr(b, obj, bindings);
            Some(av == bv)
        }
        Guard::ExactNe(a, b) => {
            let av = eval_expr(a, obj, bindings);
            let bv = eval_expr(b, obj, bindings);
            Some(av != bv)
        }
        Guard::Lt(a, b) => Some(eval_expr(a, obj, bindings) < eval_expr(b, obj, bindings)),
        Guard::Gt(a, b) => Some(eval_expr(a, obj, bindings) > eval_expr(b, obj, bindings)),
        Guard::Le(a, b) => Some(eval_expr(a, obj, bindings) <= eval_expr(b, obj, bindings)),
        Guard::Ge(a, b) => Some(eval_expr(a, obj, bindings) >= eval_expr(b, obj, bindings)),
        // Type-test guards delegate to Term::is_* helpers -- the single source
        // of truth for type predicates, shared with the erlang:is_*/1 BIFs
        // (task #60). is_integer/is_number include Repr::BigInt (the #57
        // regression fix): OTP match-spec is_integer/is_number are true for
        // bignums; verified live on OTP 28.3 (`is_integer(1 bsl 65)` is `true`).
        // A future Repr variant only needs handling in Term::is_*, not here
        // AND in type_tests.rs.
        Guard::IsInteger(e) => Some(eval_expr(e, obj, bindings).is_integer()),
        Guard::IsAtom(e) => Some(eval_expr(e, obj, bindings).is_atom()),
        Guard::IsFloat(e) => Some(eval_expr(e, obj, bindings).is_float()),
        Guard::IsList(e) => Some(eval_expr(e, obj, bindings).is_list()),
        Guard::IsTuple(e) => Some(eval_expr(e, obj, bindings).is_tuple()),
        Guard::IsBinary(e) => Some(eval_expr(e, obj, bindings).is_binary()),
        Guard::IsPid(e) => Some(eval_expr(e, obj, bindings).is_pid()),
        Guard::IsNumber(e) => Some(eval_expr(e, obj, bindings).is_number()),
        Guard::IsReference(e) => Some(eval_expr(e, obj, bindings).is_reference()),
        Guard::IsPort(e) => Some(eval_expr(e, obj, bindings).is_port()),
        Guard::IsFunction(e) => Some(eval_expr(e, obj, bindings).is_function()),
        Guard::IsMap(e) => Some(eval_expr(e, obj, bindings).is_map()),
        Guard::IsBoolean(e) => {
            // is_boolean = atom `true` or atom `false`. Matches the
            // `erlang:is_boolean/1` BIF in dreamvm-bif-erlang (the only
            // BEAM-faithful definition: see type_tests.rs).
            let v = eval_expr(e, obj, bindings);
            Some(matches!(
                &v.0,
                dreamvm_term::Repr::Atom(a) if matches!(a.atom().as_str(), "true" | "false")
            ))
        }
        Guard::Not(inner) => eval_guard(inner, obj, bindings).map(|b| !b),
        Guard::And(a, b) => {
            let av = eval_guard(a, obj, bindings)?;
            if !av {
                Some(false)
            } else {
                eval_guard(b, obj, bindings)
            }
        }
        Guard::Or(a, b) => {
            let av = eval_guard(a, obj, bindings)?;
            if av {
                Some(true)
            } else {
                eval_guard(b, obj, bindings)
            }
        }
        // `andalso` / `orelse` are short-circuit boolean ops. In DREAM's
        // match-spec evaluator there are no side effects in sub-guards,
        // so the observable behaviour is identical to `And` / `Or`. The
        // distinct arms exist so any future short-circuit divergence
        // (e.g. exception-on-RHS-eval semantics) stays representable.
        Guard::AndAlso(a, b) => {
            let av = eval_guard(a, obj, bindings)?;
            if !av {
                Some(false)
            } else {
                eval_guard(b, obj, bindings)
            }
        }
        Guard::OrElse(a, b) => {
            let av = eval_guard(a, obj, bindings)?;
            if av {
                Some(true)
            } else {
                eval_guard(b, obj, bindings)
            }
        }
        Guard::Xor(a, b) => {
            let av = eval_guard(a, obj, bindings)?;
            let bv = eval_guard(b, obj, bindings)?;
            Some(av ^ bv)
        }
    }
}

// ---------------------------------------------------------------------------
// Expr evaluation
// ---------------------------------------------------------------------------

fn eval_expr(e: &Expr, obj: &Term, bindings: &[Option<Term>]) -> Term {
    match e {
        Expr::MatchedObject => obj.clone(),
        Expr::AllVars => {
            // Collect all bound variables as a list [$1, $2, ...].
            let mut list = Term(Repr::Nil);
            // Iterate bound slots in reverse to build a proper list.
            for t in bindings.iter().rev().flatten() {
                list = Term(Repr::Cons(Box::new((t.clone(), list))));
            }
            list
        }
        Expr::Var(n) => bindings
            .get(*n as usize)
            .and_then(|s| s.clone())
            .unwrap_or(Term(Repr::Nil)),
        Expr::Literal(t) => t.clone(),
        Expr::Tuple(exprs) => {
            let elems: Vec<Term> = exprs
                .iter()
                .map(|ex| eval_expr(ex, obj, bindings))
                .collect();
            Term(Repr::Tuple(elems))
        }
        Expr::Element(n, inner) => {
            let v = eval_expr(inner, obj, bindings);
            if let Repr::Tuple(elems) = &v.0 {
                elems
                    .get(n.wrapping_sub(1))
                    .cloned()
                    .unwrap_or(Term(Repr::Nil))
            } else {
                Term(Repr::Nil)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse `'$N'` variable syntax. Returns `Some(N)` or `None`.
fn parse_dollar_var(name: &str) -> Option<u32> {
    let rest = name.strip_prefix('$')?;
    rest.parse::<u32>().ok()
}

/// Extract the atom name from a `Term::Atom`, or `None`.
fn atom_name(t: &Term) -> Option<String> {
    if let Repr::Atom(a) = &t.0 {
        Some(a.atom().as_str().to_owned())
    } else {
        None
    }
}

fn check_arity(elems: &[Term], expected: usize, op: &str) -> Result<(), String> {
    if elems.len() != expected {
        Err(format!(
            "'{op}' requires {expected} elements but got {}",
            elems.len()
        ))
    } else {
        Ok(())
    }
}

/// Convert a BEAM list `Term` to a `Vec<Term>`.
///
/// Returns `None` if `t` is not a proper list.
pub fn term_to_list(t: &Term) -> Option<Vec<Term>> {
    let mut result = Vec::new();
    let mut current = t;
    loop {
        match &current.0 {
            Repr::Nil => return Some(result),
            Repr::Cons(cell) => {
                result.push(cell.0.clone());
                current = &cell.1;
            }
            _ => return None,
        }
    }
}

/// Convert a `Vec<Term>` to a BEAM proper list.
pub fn vec_to_list(v: Vec<Term>) -> Term {
    let mut list = Term(Repr::Nil);
    for t in v.into_iter().rev() {
        list = Term(Repr::Cons(Box::new((t, list))));
    }
    list
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Repr;

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
    }

    fn atom(s: &str) -> Term {
        Term(Repr::Atom(dreamvm_term::AtomIndex::pack(
            s.parse::<erly_symbols::Atom>().unwrap(),
            0,
            0,
        )))
    }

    fn tuple(elems: Vec<Term>) -> Term {
        Term(Repr::Tuple(elems))
    }

    fn nil() -> Term {
        Term(Repr::Nil)
    }

    fn list(v: Vec<Term>) -> Term {
        vec_to_list(v)
    }

    // Build a match spec term: [{Head, Guards, Body}]
    fn build_spec(head: Term, guards: Vec<Term>, body: Term) -> Term {
        let guards_list = list(guards);
        let clause = tuple(vec![head, guards_list, body]);
        list(vec![clause])
    }

    // -----------------------------------------------------------------------
    // Wildcard match
    // -----------------------------------------------------------------------

    #[test]
    fn wildcard_matches_any_object_returns_matched_object() {
        // [{_, [], '$_'}] -- match anything, return the object itself.
        let spec_term = build_spec(atom("_"), vec![], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![int(1), int(2)]);
        let result = spec.run(&obj);
        assert_eq!(result, Some(obj));
    }

    // -----------------------------------------------------------------------
    // Variable binding and result
    // -----------------------------------------------------------------------

    #[test]
    fn variable_binding_returns_variable() {
        // [{{'$1', '_'}, [], '$1'}] -- bind first element, return it.
        let head = tuple(vec![atom("$1"), atom("_")]);
        let spec_term = build_spec(head, vec![], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![int(42), int(0)]);
        let result = spec.run(&obj);
        assert_eq!(result, Some(int(42)));
    }

    // -----------------------------------------------------------------------
    // Literal match
    // -----------------------------------------------------------------------

    #[test]
    fn literal_match_succeeds_on_equal_value() {
        let head = tuple(vec![int(5), atom("_")]);
        let spec_term = build_spec(head, vec![], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let matching = tuple(vec![int(5), int(99)]);
        assert!(spec.run(&matching).is_some());

        let non_matching = tuple(vec![int(6), int(99)]);
        assert!(spec.run(&non_matching).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: ==
    // -----------------------------------------------------------------------

    #[test]
    fn guard_eq_passes_when_variable_equals_literal() {
        // [{{'$1', '_'}, [{'==', '$1', 42}], '$1'}]
        let head = tuple(vec![atom("$1"), atom("_")]);
        let guard = tuple(vec![atom("=="), atom("$1"), int(42)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let matching = tuple(vec![int(42), int(0)]);
        assert_eq!(spec.run(&matching), Some(int(42)));

        let non_matching = tuple(vec![int(1), int(0)]);
        assert!(spec.run(&non_matching).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: is_integer
    // -----------------------------------------------------------------------

    #[test]
    fn guard_is_integer_passes_for_int() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_integer"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let matching = tuple(vec![int(99)]);
        assert!(spec.run(&matching).is_some());

        let non_matching = tuple(vec![atom("foo")]);
        assert!(spec.run(&non_matching).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: is_atom
    // -----------------------------------------------------------------------

    #[test]
    fn guard_is_atom_passes_for_atom() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_atom"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![atom("hello")])).is_some());
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: <
    // -----------------------------------------------------------------------

    #[test]
    fn guard_lt_filters_correctly() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("<"), atom("$1"), int(10)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(5)])).is_some());
        assert!(spec.run(&tuple(vec![int(10)])).is_none());
        assert!(spec.run(&tuple(vec![int(15)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: not
    // -----------------------------------------------------------------------

    #[test]
    fn guard_not_inverts_result() {
        let head = tuple(vec![atom("$1")]);
        let inner = tuple(vec![atom("is_integer"), atom("$1")]);
        let guard = tuple(vec![atom("not"), inner]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // non-integer should pass (not(is_integer) = true)
        assert!(spec.run(&tuple(vec![atom("x")])).is_some());
        // integer should fail
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: and
    // -----------------------------------------------------------------------

    #[test]
    fn guard_and_requires_both() {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let g1 = tuple(vec![atom("is_integer"), atom("$1")]);
        let g2 = tuple(vec![atom("is_atom"), atom("$2")]);
        let guard = tuple(vec![atom("and"), g1, g2]);
        let spec_term = build_spec(head, vec![guard], atom("$$"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(1), atom("ok")])).is_some());
        assert!(spec.run(&tuple(vec![atom("x"), atom("ok")])).is_none());
        assert!(spec.run(&tuple(vec![int(1), int(2)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Result: $$ (all vars)
    // -----------------------------------------------------------------------

    #[test]
    fn result_all_vars_returns_list_of_bindings() {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let spec_term = build_spec(head, vec![], atom("$$"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![int(10), int(20)]);
        let result = spec.run(&obj);
        // Result should be a list containing the bound variables.
        assert!(result.is_some());
        let r = result.unwrap();
        // The list should contain int(10) and int(20) in some order.
        let elems = term_to_list(&r).unwrap();
        assert!(elems.contains(&int(10)));
        assert!(elems.contains(&int(20)));
    }

    // -----------------------------------------------------------------------
    // Multiple clauses: first match wins
    // -----------------------------------------------------------------------

    #[test]
    fn first_matching_clause_wins() {
        let head1 = tuple(vec![int(1)]);
        let clause1 = tuple(vec![head1, nil(), int(100)]);
        let head2 = tuple(vec![atom("_")]);
        let clause2 = tuple(vec![head2, nil(), int(999)]);
        let spec_term = list(vec![clause1, clause2]);
        let spec = compile_match_spec(&spec_term).unwrap();

        // First clause matches int(1): returns 100.
        let obj1 = tuple(vec![int(1)]);
        assert_eq!(spec.run(&obj1), Some(int(100)));

        // First clause doesn't match int(2); second clause (wildcard) matches.
        let obj2 = tuple(vec![int(2)]);
        assert_eq!(spec.run(&obj2), Some(int(999)));
    }

    // -----------------------------------------------------------------------
    // Compile errors
    // -----------------------------------------------------------------------

    #[test]
    fn compile_error_on_non_list_spec() {
        let result = compile_match_spec(&int(42));
        assert!(result.is_err());
    }

    #[test]
    fn compile_error_on_non_3tuple_clause() {
        let bad_clause = tuple(vec![atom("_"), nil()]); // only 2 elements
        let spec_term = list(vec![bad_clause]);
        let result = compile_match_spec(&spec_term);
        assert!(result.is_err());
    }

    #[test]
    fn compile_error_on_unknown_guard_op() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("orelse"), atom("$1"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let result = compile_match_spec(&spec_term);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // Tuple result expression
    // -----------------------------------------------------------------------

    #[test]
    fn result_tuple_constructs_result() {
        // OTP-canonical tuple constructor: `{{'$2','$1'}}` (double brace).
        // A bare `{'$2','$1'}` is rejected in expr position (see
        // bare_tuple_in_expr_position_is_rejected).
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let body = tuple(vec![tuple(vec![atom("$2"), atom("$1")])]); // {{$2,$1}} swap
        let spec_term = build_spec(head, vec![], body);
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![int(1), int(2)]);
        let result = spec.run(&obj).unwrap();
        assert_eq!(result, tuple(vec![int(2), int(1)]));
    }

    // -----------------------------------------------------------------------
    // Strict expr position: bare tuple rejected (OTP dmc_expr semantics)
    // -----------------------------------------------------------------------

    #[test]
    fn bare_tuple_in_expr_position_is_rejected() {
        // OTP rejects a bare `{'$2','$1'}` in expr position with badarg
        // ("tuples are written {{ ... }}"). DREAM must too -- silently
        // element-constructing it returns a different shape than OTP.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let body = tuple(vec![atom("$2"), atom("$1")]); // bare, no double brace
        let spec_term = build_spec(head, vec![], body);
        let result = compile_match_spec(&spec_term);
        assert!(
            result.is_err(),
            "bare tuple in expr position must be rejected"
        );
    }

    #[test]
    fn arithmetic_eq_coerces_int_and_float() {
        // `{'==', '$1', 1.0}` matches int 1 (arithmetic: 1 == 1.0 is true).
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("=="), atom("$1"), Term(Repr::Float(1.0))]);
        let spec = compile_match_spec(&build_spec(head, vec![guard], atom("$1"))).unwrap();
        assert!(spec.run(&tuple(vec![int(1)])).is_some());
        assert!(spec.run(&tuple(vec![int(2)])).is_none());
    }

    #[test]
    fn exact_eq_does_not_coerce_int_and_float() {
        // `{'=:=', '$1', 1.0}` does NOT match int 1 (exact: 1 =:= 1.0 is false).
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("=:="), atom("$1"), Term(Repr::Float(1.0))]);
        let spec = compile_match_spec(&build_spec(head, vec![guard], atom("$1"))).unwrap();
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
        // But it does match an exact float 1.0.
        assert!(spec.run(&tuple(vec![Term(Repr::Float(1.0))])).is_some());
    }

    // -----------------------------------------------------------------------
    // Guard: or
    // -----------------------------------------------------------------------

    #[test]
    fn guard_or_passes_when_either_succeeds() {
        let head = tuple(vec![atom("$1")]);
        let g1 = tuple(vec![atom("is_integer"), atom("$1")]);
        let g2 = tuple(vec![atom("is_atom"), atom("$1")]);
        let guard = tuple(vec![atom("or"), g1, g2]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(1)])).is_some());
        assert!(spec.run(&tuple(vec![atom("x")])).is_some());
        // float: neither int nor atom
        assert!(spec.run(&tuple(vec![Term(Repr::Float(1.0))])).is_none());
    }

    // -----------------------------------------------------------------------
    // Body: list form -- [Expr] -- OTP canonical body syntax
    // -----------------------------------------------------------------------

    #[test]
    fn list_body_returns_value_of_last_expr() {
        // OTP: match-spec body is [Expr]; most real specs use ['$_'] or ['$2'].
        // Spec: [{{'$1','$2'}, [{'==','$1',1}], ['$2']}]
        // Applied to {1, foo} -> foo.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let guard = tuple(vec![atom("=="), atom("$1"), int(1)]);
        let body = list(vec![atom("$2")]); // list body -- the OTP-canonical form
        let clause = tuple(vec![head, list(vec![guard]), body]);
        let spec_term = list(vec![clause]);
        let spec = compile_match_spec(&spec_term).unwrap();

        let matching = tuple(vec![int(1), atom("foo")]);
        assert_eq!(spec.run(&matching), Some(atom("foo")));

        // Non-matching: guard fails ($1 != 1).
        let non_matching = tuple(vec![int(2), atom("bar")]);
        assert!(spec.run(&non_matching).is_none());
    }

    #[test]
    fn list_body_dollar_underscore_returns_whole_object() {
        // OTP: ['$_'] is the idiomatic way to return the matched object.
        let head = tuple(vec![atom("$1"), atom("_")]);
        let body = list(vec![atom("$_")]); // ['$_']
        let spec_term = build_spec(head, vec![], body);
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![int(42), int(99)]);
        assert_eq!(spec.run(&obj), Some(obj.clone()));
    }

    // -----------------------------------------------------------------------
    // Guard: >=
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Constant-tuple constructor `{{...}}` in guard Expr position
    //
    // SPIKE: Phoenix.Tracker.State's `not_in/2` guard builds
    // `[{'not', {'=:=', '$3', {rep}}}]` where `rep` is a `{name, vsn}` tuple,
    // so `{rep}` compiles to `{{name, vsn}}` -- the OTP constant-tuple form.
    // The compiler must unwrap the outer arity-1 tuple and compare against the
    // inner `{name, vsn}` value. Verified against OTP 28.3 (see oracle).
    // -----------------------------------------------------------------------

    #[test]
    fn guard_constant_tuple_constructor_compares_against_inner_tuple() {
        // Head: {{'_','_','$1'}, '_', {'$3','_'}}  (Tracker tracked_values shape)
        // Guard: [{'not', {'=:=', '$3', {{nodea, 111}}}}]
        // Body: [{{'$1'}}]  (return key var)
        let rep_a = tuple(vec![atom("nodea"), int(111)]);
        let rep_b = tuple(vec![atom("nodeb"), int(222)]);
        let key_pat = tuple(vec![atom("_"), atom("_"), atom("$1")]);
        let head = tuple(vec![key_pat, atom("_"), tuple(vec![atom("$3"), atom("_")])]);
        // {rep} where rep is a tuple == the constant-tuple constructor {{...}}.
        let const_rep = tuple(vec![rep_a.clone()]);
        let eq = tuple(vec![atom("=:="), atom("$3"), const_rep]);
        let guard = tuple(vec![atom("not"), eq]);
        let body = list(vec![atom("$1")]);
        let clause = tuple(vec![head, list(vec![guard]), body]);
        let spec = compile_match_spec(&list(vec![clause])).unwrap();

        // Object with replica nodeb -> '$3' = nodeb != nodea -> not(...) true -> matches.
        let obj_b = tuple(vec![
            tuple(vec![atom("t2"), atom("p2"), atom("k2")]),
            atom("m2"),
            tuple(vec![rep_b.clone(), int(0)]),
        ]);
        assert_eq!(spec.run(&obj_b), Some(atom("k2")));

        // Object with replica nodea -> '$3' = nodea =:= nodea -> not(...) false -> filtered.
        let obj_a = tuple(vec![
            tuple(vec![atom("t1"), atom("p1"), atom("k1")]),
            atom("m1"),
            tuple(vec![rep_a.clone(), int(0)]),
        ]);
        assert!(spec.run(&obj_a).is_none());
    }

    #[test]
    fn body_constant_tuple_constructor_builds_inner_tuple() {
        // Body `[{{'$1','$2'}}]` constructs the 2-tuple {$1,$2} (Tracker form),
        // not a 1-tuple wrapping it.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let body = list(vec![tuple(vec![tuple(vec![atom("$1"), atom("$2")])])]);
        let clause = tuple(vec![head, nil(), body]);
        let spec = compile_match_spec(&list(vec![clause])).unwrap();
        let obj = tuple(vec![atom("k"), int(7)]);
        assert_eq!(spec.run(&obj), Some(tuple(vec![atom("k"), int(7)])));
    }

    #[test]
    fn guard_ge_passes_on_equal_and_greater() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom(">="), atom("$1"), int(5)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(5)])).is_some());
        assert!(spec.run(&tuple(vec![int(10)])).is_some());
        assert!(spec.run(&tuple(vec![int(4)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: is_integer -- BigInt coverage (regression guard for #57)
    //
    // OTP's is_integer/1 returns true for both small integers (is_small) and
    // bignums (is_big). The ETS guard must agree with the BIF on all inputs.
    // -----------------------------------------------------------------------

    fn bigint(n: num_bigint::BigInt) -> Term {
        Term::bigint(n)
    }

    #[test]
    fn guard_is_integer_passes_for_bigint() {
        // is_integer must return true for Repr::BigInt, not just Repr::Int.
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_integer"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // A value guaranteed outside i64 range -- Term::bigint cannot demote it.
        let big = bigint(num_bigint::BigInt::from(i64::MAX) + 1u64);
        let obj = tuple(vec![big.clone()]);
        assert!(
            spec.run(&obj).is_some(),
            "is_integer guard must match BigInt terms (bignum integers)"
        );
    }

    #[test]
    fn guard_is_number_passes_for_bigint() {
        // is_number must return true for Repr::BigInt as well as Int and Float.
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_number"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let big = bigint(num_bigint::BigInt::from(i64::MAX) + 1u64);
        let obj = tuple(vec![big.clone()]);
        assert!(
            spec.run(&obj).is_some(),
            "is_number guard must match BigInt terms"
        );
    }

    // -----------------------------------------------------------------------
    // Guard/BIF agreement: each Term::is_* helper must agree with its
    // corresponding erlang:is_*/1 BIF on all term shapes.
    //
    // This test is the "single source of truth" regression net: if a helper
    // diverges from the BIF, this catches it without needing a full VM run.
    // -----------------------------------------------------------------------

    #[test]
    fn ets_guard_is_integer_agrees_with_term_is_integer_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (int(0), true),
            (int(i64::MAX), true),
            (int(i64::MIN), true),
            // BigInt: must be true per OTP is_integer/1
            (bigint(num_bigint::BigInt::from(i64::MAX) + 1u64), true),
            (atom("foo"), false),
            (Term(Repr::Float(1.0)), false),
            (nil(), false),
            (tuple(vec![int(1)]), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_integer"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(
                result.is_some(),
                *expected,
                "is_integer guard result mismatch for {:?}: expected {}, got {}",
                term,
                expected,
                result.is_some()
            );
            // The Term::is_integer() helper must agree with the guard.
            assert_eq!(
                term.is_integer(),
                *expected,
                "Term::is_integer() disagrees with ETS guard for {:?}",
                term
            );
        }
    }

    #[test]
    fn ets_guard_is_number_agrees_with_term_is_number_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (int(0), true),
            (int(i64::MAX), true),
            (bigint(num_bigint::BigInt::from(i64::MAX) + 1u64), true),
            (Term(Repr::Float(1.0)), true),
            (atom("foo"), false),
            (nil(), false),
            (tuple(vec![int(1)]), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_number"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(
                result.is_some(),
                *expected,
                "is_number guard result mismatch for {:?}: expected {}, got {}",
                term,
                expected,
                result.is_some()
            );
            assert_eq!(
                term.is_number(),
                *expected,
                "Term::is_number() disagrees with ETS guard for {:?}",
                term
            );
        }
    }

    #[test]
    fn ets_guard_is_atom_agrees_with_term_is_atom_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (atom("foo"), true),
            (atom("true"), true),
            (int(1), false),
            (nil(), false),
            (tuple(vec![atom("a")]), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_atom"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_atom(), *expected);
        }
    }

    #[test]
    fn ets_guard_is_float_agrees_with_term_is_float_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (Term(Repr::Float(1.0)), true),
            (Term(Repr::Float(0.0)), true),
            (int(1), false),
            (bigint(num_bigint::BigInt::from(i64::MAX) + 1u64), false),
            (atom("foo"), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_float"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_float(), *expected);
        }
    }

    #[test]
    fn ets_guard_is_list_agrees_with_term_is_list_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (nil(), true),
            (list(vec![int(1)]), true),
            (list(vec![int(1), int(2)]), true),
            (int(1), false),
            (tuple(vec![int(1)]), false),
            (atom("foo"), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_list"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_list(), *expected);
        }
    }

    #[test]
    fn ets_guard_is_tuple_agrees_with_term_is_tuple_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (tuple(vec![]), true),
            (tuple(vec![int(1), int(2)]), true),
            (int(1), false),
            (nil(), false),
            (atom("foo"), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_tuple"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_tuple(), *expected);
        }
    }

    #[test]
    fn ets_guard_is_binary_agrees_with_term_is_binary_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (Term(Repr::Binary(b"hello".to_vec())), true),
            (Term(Repr::Binary(vec![])), true),
            (int(1), false),
            (atom("foo"), false),
            (nil(), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_binary"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_binary(), *expected);
        }
    }
}
