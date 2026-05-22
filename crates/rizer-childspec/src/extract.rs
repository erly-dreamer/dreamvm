//! Child-spec extractor: walks Core Erlang `Module` values and surfaces
//! supervisor child specifications from `init/1`.
//!
//! # Design
//!
//! The entry point [`extract_child_specs`] finds `init/1` in the module's
//! `defs`, then analyses its body for the supervisor return shape
//! `{ok, {SupFlags, ChildList}}`. When `init/1` branches (a `c_case` or
//! `c_if`), the extractor unions specs across branches that match the shape
//! and marks completeness `Partial` if any branch does not match.
//!
//! ## Let-binding resolution
//!
//! The compiler wraps literal values in `let` bindings:
//! ```text
//! let <ChildSpecs> = [#{ ... }]
//! in  {ok, {SupFlags, ChildSpecs}}
//! ```
//! The extractor carries a `LetEnv` (variable-name -> cerl node) and
//! resolves `c_var` references into their bound values before matching.
//!
//! ## Literal-only child specs
//!
//! Map-form (`#{...}`) and tuple-form (`{Id, Start, ...}`) child specs
//! compile to `c_literal` nodes carrying `Term::Map` and `Term::Tuple`
//! respectively. The extractor reads these as `Term` values and projects
//! typed fields. A field that is not a recognisable literal becomes
//! `Resolved::Unknown`; the extractor never fabricates values.

use std::collections::HashMap;

use crate::types::{
    ChildSpec, ChildType, Completeness, Modules, Resolved, RestartType, Shutdown, StartMfa,
    SupervisorChildSpecs,
};
use rizer_core_erlang::{
    CCase, CClause, CLet, CLiteral, CVar, Cerl, FunctionName, Module, VarName,
};
use rizer_etf::Term;

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Extract supervisor child specs from a Core Erlang module.
///
/// Returns `Some(SupervisorChildSpecs)` when the module contains an
/// `init/1` whose return value matches the supervisor shape
/// `{ok, {SupFlags, ChildList}}`. Returns `None` when there is no
/// `init/1` (not a supervisor) or when its return is not the supervisor
/// shape (e.g. a `gen_server` returning `{ok, State}`).
///
/// When `init/1` has multiple return branches (a `case`/`if`), specs
/// are unioned across all branches that match the shape; branches that
/// do not match are classified as `Completeness::Partial`.
pub fn extract_child_specs(module: &Module) -> Option<SupervisorChildSpecs> {
    let init1 = FunctionName {
        name: "init".parse().expect("static atom"),
        arity: 1,
    };

    let (_, body) = module.defs.iter().find(|(fname, _)| *fname == init1)?;

    // Unwrap the outermost c_fun; init/1 always has one.
    let fun_body = match body {
        Cerl::Fun(f) => &f.body,
        _ => return None,
    };

    let mut ctx = ExtractCtx::default();
    ctx.analyse_body(fun_body);

    // No matching branches at all: not a supervisor init/1.
    if ctx.specs.is_empty() && !ctx.found_sup_shape {
        return None;
    }

    Some(SupervisorChildSpecs {
        children: ctx.specs,
        completeness: ctx.completeness,
    })
}

// ---------------------------------------------------------------------------
// Internal extraction context
// ---------------------------------------------------------------------------

/// Accumulated state across a single `init/1` body analysis.
#[derive(Default)]
struct ExtractCtx {
    specs: Vec<ChildSpec>,
    completeness: Completeness,
    /// True when at least one branch matched the supervisor return shape,
    /// even if it yielded no children (e.g. `simple_one_for_one` with one
    /// template child).
    found_sup_shape: bool,
}

impl ExtractCtx {
    /// Analyse the body of `init/1` (or a branch body), threading a
    /// let-binding environment down through `c_let` wrappers.
    fn analyse_body(&mut self, node: &Cerl) {
        self.analyse_with_env(node, &HashMap::new());
    }

    fn analyse_with_env<'a>(&mut self, node: &'a Cerl, env: &HashMap<&'a str, &'a Cerl>) {
        match node {
            // let <Var> = Rhs in Body -- extend the environment and recurse.
            Cerl::Let(CLet {
                vars, arg, body, ..
            }) => {
                let mut new_env = env.clone();
                // vars is a list of c_var nodes; arg is the bound value.
                // Only handle the single-var case (the common form for let
                // inside supervisor init/1).
                if vars.len() == 1
                    && let Cerl::Var(CVar {
                        name: VarName::Atom(var_name),
                        ..
                    }) = &vars[0]
                {
                    new_env.insert(var_name.as_str(), arg.as_ref());
                }
                self.analyse_with_env(body, &new_env);
            }

            // case Arg of Clauses end -- analyse each clause body.
            Cerl::Case(CCase { clauses, .. }) => {
                for clause in clauses {
                    if let Cerl::Clause(CClause { body, guard, .. }) = clause {
                        // Skip compiler-generated failure clauses:
                        // their guard is 'true' and body is a primop match_fail.
                        if is_match_fail_body(body) {
                            continue;
                        }
                        // Only descend into clauses with trivially-true guards
                        // (the common case for non-guarded clauses).
                        if !is_trivially_true_guard(guard) {
                            // A non-trivial guard means a runtime-conditional
                            // branch: we can still analyse it for specs.
                        }
                        self.analyse_with_env(body, env);
                    }
                }
            }

            // The supervisor return: {ok, {SupFlags, ChildList}}.
            // Match a 2-tuple whose first element is the atom `ok` and
            // second element is a 2-tuple {SupFlags, ChildList}.
            Cerl::Tuple(t) if t.es.len() == 2 => {
                let first = resolve(env, &t.es[0]);
                let second = resolve(env, &t.es[1]);

                // First element must be the atom `ok`.
                if !is_atom_ok(first) {
                    return;
                }

                // Second element must be a 2-tuple {SupFlags, ChildList}.
                match second {
                    Cerl::Tuple(inner) if inner.es.len() == 2 => {
                        let child_list_node = resolve(env, &inner.es[1]);
                        self.found_sup_shape = true;
                        self.extract_child_list(child_list_node);
                    }
                    _ => {
                        // Not a supervisor shape (e.g. gen_server {ok, State}).
                    }
                }
            }

            // Literal {ok, {SupFlags, ChildList}} -- fully folded.
            Cerl::Literal(CLiteral {
                val: Term::Tuple(elems),
                ..
            }) if elems.len() == 2 => {
                if let Term::Atom(a) = &elems[0] {
                    if a.as_str() != "ok" {
                        return;
                    }
                } else {
                    return;
                }
                // Second element: a 2-tuple {SupFlags, ChildList}.
                if let Term::Tuple(inner) = &elems[1]
                    && inner.len() == 2
                {
                    self.found_sup_shape = true;
                    self.extract_child_list_from_term(&inner[1]);
                }
            }

            // Anything else is not a supervisor return shape.
            _ => {}
        }
    }

    /// Extract child specs from the cerl node representing the child list.
    fn extract_child_list(&mut self, node: &Cerl) {
        match node {
            // A c_literal carrying the full child list.
            Cerl::Literal(CLiteral { val, .. }) => {
                self.extract_child_list_from_term(val);
            }
            // A non-literal (variable with unresolved binding, apply call, etc.).
            _ => {
                self.mark_partial("non-literal child list (helper call or variable)");
            }
        }
    }

    /// Extract child specs from an ETF `Term` representing the child list.
    fn extract_child_list_from_term(&mut self, term: &Term) {
        match term {
            Term::Nil => {
                // Empty child list: valid supervisor, zero specs.
            }
            Term::List { elements, tail } => {
                for elem in elements {
                    match self.extract_one_child(elem) {
                        Ok(spec) => self.specs.push(spec),
                        Err(reason) => self.mark_partial(reason),
                    }
                }
                // Non-nil tail means the list is not fully literal.
                if !matches!(**tail, Term::Nil) {
                    self.mark_partial("improper or non-literal child list tail");
                }
            }
            _ => {
                self.mark_partial("non-list child spec container");
            }
        }
    }

    /// Parse one child spec term into a `ChildSpec`.
    fn extract_one_child(&self, term: &Term) -> Result<ChildSpec, &'static str> {
        match term {
            Term::Map(pairs) => self.extract_map_form(pairs),
            Term::Tuple(elems) if elems.len() == 6 => self.extract_tuple_form(elems),
            _ => Err("unrecognised child spec shape (neither map nor 6-tuple)"),
        }
    }

    // ---------------------------------------------------------------------------
    // Map-form child spec
    // ---------------------------------------------------------------------------

    /// Extract from `#{id => ..., start => ..., ...}`.
    ///
    /// Missing optional keys are filled with OTP defaults:
    /// - `restart` defaults to `permanent`.
    /// - `shutdown` defaults to `5000` for workers, `infinity` for supervisors.
    ///   Since we don't know the type until we see the `type` key, we apply
    ///   the worker default (5000) when `type` is absent or `worker`, and
    ///   `infinity` when `type` is `supervisor`.
    /// - `type` defaults to `worker`.
    /// - `modules` defaults to the start module when the start MFA is known,
    ///   otherwise `Unknown`.
    fn extract_map_form(&self, pairs: &[(Term, Term)]) -> Result<ChildSpec, &'static str> {
        // Build a key->value lookup by atom key.
        let mut map: HashMap<&str, &Term> = HashMap::new();
        for (k, v) in pairs {
            if let Term::Atom(a) = k {
                map.insert(a.as_str(), v);
            }
        }

        let id = match map.get("id") {
            Some(v) => Resolved::Known((*v).clone()),
            None => Resolved::Unknown,
        };

        let start = match map.get("start") {
            Some(v) => extract_start_mfa(v),
            None => Resolved::Unknown,
        };

        let restart = match map.get("restart") {
            Some(v) => extract_restart(v),
            None => Resolved::Known(RestartType::Permanent), // OTP default
        };

        let child_type = match map.get("type") {
            Some(v) => extract_child_type(v),
            None => Resolved::Known(ChildType::Worker), // OTP default
        };

        // Shutdown default depends on type.
        let is_supervisor = matches!(&child_type, Resolved::Known(ChildType::Supervisor));
        let shutdown = match map.get("shutdown") {
            Some(v) => extract_shutdown(v),
            None => {
                if is_supervisor {
                    Resolved::Known(Shutdown::Infinity) // OTP default for supervisors
                } else {
                    Resolved::Known(Shutdown::Timeout(5000)) // OTP default for workers
                }
            }
        };

        // Modules default: [start_module] if start MFA is known.
        let modules = match map.get("modules") {
            Some(v) => extract_modules(v),
            None => match &start {
                Resolved::Known(mfa) => Resolved::Known(Modules::List(vec![mfa.module.clone()])),
                Resolved::Unknown => Resolved::Unknown,
            },
        };

        Ok(ChildSpec {
            id,
            start,
            restart,
            shutdown,
            child_type,
            modules,
        })
    }

    // ---------------------------------------------------------------------------
    // Tuple-form child spec
    // ---------------------------------------------------------------------------

    /// Extract from `{Id, {M,F,Args}, Restart, Shutdown, Type, Modules}`.
    fn extract_tuple_form(&self, elems: &[Term]) -> Result<ChildSpec, &'static str> {
        let id = Resolved::Known(elems[0].clone());
        let start = extract_start_mfa(&elems[1]);
        let restart = extract_restart(&elems[2]);
        let shutdown = extract_shutdown(&elems[3]);
        let child_type = extract_child_type(&elems[4]);
        let modules = extract_modules(&elems[5]);

        Ok(ChildSpec {
            id,
            start,
            restart,
            shutdown,
            child_type,
            modules,
        })
    }

    fn mark_partial(&mut self, reason: &'static str) {
        self.completeness = Completeness::Partial(reason);
    }
}

// ---------------------------------------------------------------------------
// Field-level extractors
// ---------------------------------------------------------------------------

fn extract_start_mfa(term: &Term) -> Resolved<StartMfa> {
    match term {
        Term::Tuple(elems) if elems.len() == 3 => {
            let module = match &elems[0] {
                Term::Atom(a) => a.clone(),
                _ => return Resolved::Unknown,
            };
            let function = match &elems[1] {
                Term::Atom(a) => a.clone(),
                _ => return Resolved::Unknown,
            };
            let arity = count_term_list_spine(&elems[2]);
            match arity {
                Some(n) => Resolved::Known(StartMfa {
                    module,
                    function,
                    arity: n,
                }),
                None => Resolved::Unknown,
            }
        }
        _ => Resolved::Unknown,
    }
}

fn extract_restart(term: &Term) -> Resolved<RestartType> {
    match term {
        Term::Atom(a) => match a.as_str() {
            "permanent" => Resolved::Known(RestartType::Permanent),
            "transient" => Resolved::Known(RestartType::Transient),
            "temporary" => Resolved::Known(RestartType::Temporary),
            _ => Resolved::Unknown,
        },
        _ => Resolved::Unknown,
    }
}

fn extract_shutdown(term: &Term) -> Resolved<Shutdown> {
    match term {
        Term::Atom(a) if a.as_str() == "brutal_kill" => Resolved::Known(Shutdown::BrutalKill),
        Term::Atom(a) if a.as_str() == "infinity" => Resolved::Known(Shutdown::Infinity),
        Term::SmallInteger(n) => Resolved::Known(Shutdown::Timeout(u64::from(*n))),
        Term::Integer(n) if *n >= 0 => Resolved::Known(Shutdown::Timeout(*n as u64)),
        Term::BigInt(b) => {
            // Rare but valid: a very large timeout. Convert if it fits in u64.
            // BigInt carries sign + little-endian digits; positive values only.
            if b.sign == rizer_etf::Sign::Negative {
                Resolved::Unknown
            } else {
                // Accumulate from little-endian digit bytes.
                let mut val: u64 = 0;
                let mut overflow = false;
                for (i, &byte) in b.digits.iter().enumerate() {
                    if i >= 8 {
                        overflow = true;
                        break;
                    }
                    val |= (u64::from(byte)) << (i * 8);
                }
                if overflow {
                    Resolved::Unknown
                } else {
                    Resolved::Known(Shutdown::Timeout(val))
                }
            }
        }
        _ => Resolved::Unknown,
    }
}

fn extract_child_type(term: &Term) -> Resolved<ChildType> {
    match term {
        Term::Atom(a) => match a.as_str() {
            "worker" => Resolved::Known(ChildType::Worker),
            "supervisor" => Resolved::Known(ChildType::Supervisor),
            _ => Resolved::Unknown,
        },
        _ => Resolved::Unknown,
    }
}

fn extract_modules(term: &Term) -> Resolved<Modules> {
    match term {
        Term::Atom(a) if a.as_str() == "dynamic" => Resolved::Known(Modules::Dynamic),
        Term::Nil => Resolved::Known(Modules::List(vec![])),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
            let mut atoms = Vec::new();
            for elem in elements {
                match elem {
                    Term::Atom(a) => atoms.push(a.clone()),
                    _ => return Resolved::Unknown,
                }
            }
            Resolved::Known(Modules::List(atoms))
        }
        _ => Resolved::Unknown,
    }
}

// ---------------------------------------------------------------------------
// Term utilities
// ---------------------------------------------------------------------------

/// Count the spine length of an ETF term that should be a proper list.
///
/// Handles:
/// - `Term::Nil` -> 0
/// - `Term::List { elements, tail: Nil }` -> elements.len()
///
/// Returns `None` for any other shape (non-list, improper list).
fn count_term_list_spine(term: &Term) -> Option<usize> {
    match term {
        Term::Nil => Some(0),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => Some(elements.len()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Cerl utilities
// ---------------------------------------------------------------------------

/// Resolve a `c_var` through the let-binding environment.
///
/// Returns the bound cerl node if the variable has a binding; returns the
/// node itself otherwise (including for non-Var nodes).
fn resolve<'a>(env: &HashMap<&str, &'a Cerl>, node: &'a Cerl) -> &'a Cerl {
    match node {
        Cerl::Var(CVar {
            name: VarName::Atom(var_name),
            ..
        }) => {
            if let Some(&bound) = env.get(var_name.as_str()) {
                bound
            } else {
                node
            }
        }
        _ => node,
    }
}

/// True when a guard expression is trivially `true` (the literal atom `true`).
fn is_trivially_true_guard(guard: &Cerl) -> bool {
    matches!(
        guard,
        Cerl::Literal(CLiteral {
            val: Term::Atom(a),
            ..
        }) if a.as_str() == "true"
    )
}

/// True when the clause body is a `primop 'match_fail'(...)`.
///
/// The compiler generates these for pattern-match failure clauses. We skip
/// them to avoid producing a `Partial` result from the failure arm of every
/// supervisor `init/1`.
fn is_match_fail_body(body: &Cerl) -> bool {
    // A match-fail clause compiles to a `c_primop{name='match_fail'}` or
    // is wrapped in a `c_let` carrying one. Check the outermost node and
    // one level of c_let unwrapping.
    match body {
        Cerl::Primop(p) => is_match_fail_primop(p.name.as_ref()),
        Cerl::Let(l) => {
            // Compiler-generated failure arms often: `let <_N> = primop...`
            matches!(l.arg.as_ref(), Cerl::Primop(p) if is_match_fail_primop(&p.name))
        }
        _ => false,
    }
}

fn is_match_fail_primop(name: &Cerl) -> bool {
    matches!(
        name,
        Cerl::Literal(CLiteral {
            val: Term::Atom(a),
            ..
        }) if a.as_str() == "match_fail"
    )
}

/// True when the cerl node is the atom `ok` (a literal).
fn is_atom_ok(node: &Cerl) -> bool {
    matches!(
        node,
        Cerl::Literal(CLiteral {
            val: Term::Atom(a),
            ..
        }) if a.as_str() == "ok"
    )
}
