//! Child-spec extractor: walks Core Erlang `Module` values and surfaces
//! supervisor child specifications from `init/1`.
//!
//! # Design
//!
//! The entry point [`extract_child_specs`] finds `init/1` in the module's
//! `defs`, then analyses its body for the supervisor return shape
//! `{ok, {SupFlags, ChildList}}`. When `init/1` branches (a `c_case`), the
//! extractor accumulates specs across branches that match the shape and marks
//! completeness `Partial` if any non-failure branch does not match.
//!
//! ## Let-binding resolution
//!
//! The compiler wraps literal values in `let` bindings:
//! ```text
//! let <ChildSpecs> = [#{ ... }]
//! in  {ok, {SupFlags, ChildSpecs}}
//! ```
//! The extractor threads a `HashMap<VarName, Cerl>` environment through
//! `c_let` nodes. Right-hand sides are resolved eagerly and deeply at
//! the binding: Core Erlang is SSA, so every free variable of a binding
//! is already bound there, and capturing those values gives each stored
//! binding its lexical meaning. A later rebinding of the same name
//! cannot be read through it. A body that is a bare variable is followed
//! to its binding, so an aliased return (`R = case ... end, R`) is
//! analysed like the shape it names.
//!
//! ## Literal and mixed child specs
//!
//! Map-form (`#{...}`) and tuple-form (`{Id, Start, ...}`) child specs
//! compile to `c_literal` nodes carrying `Term::Map` and `Term::Tuple`
//! when every part is constant. The extractor reads these as `Term` values
//! and projects typed fields. A spec with a computed part compiles to a
//! `c_map` or `c_tuple` node instead; the extractor projects each field
//! from its (variable-resolved) literal, and the rest become
//! `Resolved::Unknown`. A map spec with an updated base or a computed key
//! gets no OTP defaults for absent keys. The extractor never fabricates
//! values.

use std::collections::{HashMap, HashSet};

use crate::childspec::types::{
    ChildSpec, ChildType, Completeness, Modules, Resolved, RestartType, Shutdown, StartMfa,
    SupervisorChildSpecs,
};
use crate::core_erlang::{
    CApply, CBinary, CBitstr, CCall, CCase, CCatch, CClause, CCons, CFun, CLet, CLetrec, CLiteral,
    CMap, CMapPair, CPrimop, CReceive, CRecord, CRecordPair, CSeq, CTry, CTuple, CValues, CVar,
    Cerl, FunctionName, Module, VarName,
};
use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Extract supervisor child specs from a Core Erlang module.
///
/// Returns `Some(SupervisorChildSpecs)` when the module contains an
/// `init/1` whose return value matches the supervisor shape
/// `{ok, {SupFlags, ChildList}}`. The match is purely structural: it
/// identifies a supervisor-shaped candidate, not a module that is a
/// supervisor at runtime. Returns `None` when there is no
/// `init/1` (nothing to analyse) or when its return is not the supervisor
/// shape (e.g. a `gen_server` returning `{ok, State}`).
///
/// When `init/1` has multiple return branches (a `case`/`if`), specs from
/// every branch that matches the shape are accumulated; branches that
/// do not match are classified as `Completeness::Partial`. Identical
/// specs appearing in several branches are appended, not deduplicated.
///
/// The analysis recurses once per nested cerl node. Modules decoded by
/// [`crate::core_erlang::from_term`] arrive nested at most
/// [`MAX_NESTING_DEPTH`](crate::MAX_NESTING_DEPTH) levels deep; a
/// `Module` assembled by hand is not depth-checked (the same stance as
/// `core_erlang` itself). That decoder limit is an input bound, not a
/// bound on this walk: binding right-hand sides are resolved eagerly at
/// their binding, and substitution can expand the body past its decoded
/// nesting, so the walk is bounded only by the tree the caller hands in.
pub fn extract_child_specs(module: &Module) -> Option<SupervisorChildSpecs> {
    let init1 = FunctionName {
        name: Atom::known("init"),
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
    /// even if it yielded no children (e.g. a literal
    /// `{ok, {SupFlags, []}}` return).
    found_sup_shape: bool,
}

/// The let-binding environment: owned keys and owned values, since a
/// stored value is resolved deeply at its binding and outlives the
/// node it came from.
type Env = HashMap<VarName, Cerl>;

/// Put `name` back the way it was before a `c_let` shadowed it.
fn restore_binding(env: &mut Env, name: &VarName, previous: Option<Cerl>) {
    match previous {
        Some(previous) => {
            env.insert(name.clone(), previous);
        }
        None => {
            env.remove(name);
        }
    }
}

/// Collect all variable names bound by a slice of Core Erlang clause patterns.
///
/// Traverses `Var`, `Alias`, and nested structural patterns (`Tuple`, `Cons`,
/// `Values`, `Binary`/`Bitstr` values, `Map`/`MapPair` values, and
/// `Record`/`RecordPair` values) iteratively without touching expression-only
/// slots such as map keys or bitstring sizes.
fn collect_pattern_vars<'a>(pats: &'a [Cerl], out: &mut Vec<&'a VarName>) {
    let mut stack: Vec<&'a Cerl> = pats.iter().collect();
    while let Some(pat) = stack.pop() {
        match pat {
            Cerl::Var(CVar { name, .. }) => out.push(name),
            Cerl::Alias(a) => {
                stack.push(&a.pat);
                stack.push(&a.var);
            }
            Cerl::Tuple(t) => stack.extend(t.es.iter()),
            Cerl::Cons(c) => {
                stack.push(&c.hd);
                stack.push(&c.tl);
            }
            Cerl::Values(v) => stack.extend(v.es.iter()),
            Cerl::Binary(b) => {
                for seg in &b.segments {
                    stack.push(&seg.val);
                }
            }
            Cerl::Bitstr(seg) => stack.push(&seg.val),
            Cerl::Map(m) => {
                for pair in &m.es {
                    if let Cerl::MapPair(p) = pair {
                        stack.push(&p.val);
                    }
                }
            }
            Cerl::MapPair(p) => stack.push(&p.val),
            Cerl::Record(r) => {
                for pair in &r.es {
                    if let Cerl::RecordPair(p) = pair {
                        stack.push(&p.val);
                    }
                }
            }
            Cerl::RecordPair(p) => stack.push(&p.val),
            _ => {}
        }
    }
}

/// Exact-equality check for literal map keys, normalizing `SmallInteger` and
/// `Integer` encodings of the same integer value.
fn literal_key_eq(a: &Term, b: &Term) -> bool {
    if a == b {
        return true;
    }
    fn as_i128(t: &Term) -> Option<i128> {
        match t {
            Term::SmallInteger(v) => Some(i128::from(*v)),
            Term::Integer(v) => Some(i128::from(*v)),
            _ => None,
        }
    }
    matches!((as_i128(a), as_i128(b)), (Some(x), Some(y)) if x == y)
}

impl ExtractCtx {
    /// Analyse the body of `init/1` (or a branch body), threading a
    /// let-binding environment down through `c_let` wrappers.
    fn analyse_body(&mut self, node: &Cerl) {
        self.analyse_with_env(node, &mut HashMap::new());
    }

    fn analyse_with_env(&mut self, node: &Cerl, env: &mut Env) {
        match node {
            // let <Vars> = Rhs in Body -- extend the environment and recurse.
            Cerl::Let(CLet {
                vars, arg, body, ..
            }) => {
                // vars is a list of c_var nodes; arg is the bound value.
                // Two shapes are bindable:
                //  * single-var `let <V> = Rhs`      -> bind V -> Rhs
                //  * multi-var `let <A, B> = <e1, e2>` -> bind A -> e1,
                //    B -> e2, where the compiler emits `arg` as a c_values
                //    node (`Cerl::Values`) whose arity matches the var
                //    count.
                // The variable name can be a user-visible atom (e.g.
                // `ChildSpecs`) or a compiler-generated numeric id (e.g.
                // `_2` -- `VarName::Integer(2)`); both are bindable.
                //
                // The multi-var arm binds only on an exact arity match. If the
                // arg is not a c_values node, or its arity differs, the vars
                // are masked rather than bound -- the body stays unresolved
                // (Partial) instead of fabricating a binding for a shape we
                // do not understand.
                //
                // The single-variable form is what the compiler emits for
                // nearly every `let`, and Core Erlang wraps almost every
                // binding and expression in one. It is split out so the
                // common node costs one insert and one restore rather than
                // the two bookkeeping vectors the multi-value form needs.
                // A bound value that is itself a variable is resolved in the
                // enclosing environment first (and a multi-value let resolves
                // all of its values before installing any), so a later
                // rebinding of the aliased name cannot be read through it.
                if let [Cerl::Var(CVar { name, .. })] = vars.as_slice() {
                    // Core Erlang is SSA: every free variable of the
                    // right-hand side is bound here, so resolving deeply
                    // now captures the binding's lexical meaning and a
                    // later rebinding of the same name cannot be read
                    // through the stored value.
                    let value = resolve_deep(env, arg.as_ref(), 0);
                    let saved = env.insert(name.clone(), value);
                    self.analyse_with_env(body, env);
                    restore_binding(env, name, saved);
                } else {
                    // Every bound name is shadowed by this let. A name with
                    // a recognised value is rebound to it; any other name
                    // is masked out of the environment so an outer binding
                    // of the same name cannot be read through the let.
                    let values = match arg.as_ref() {
                        Cerl::Values(CValues { es, .. }) if es.len() == vars.len() => Some(
                            es.iter()
                                .map(|e| resolve_deep(env, e, 0))
                                .collect::<Vec<_>>(),
                        ),
                        _ => None,
                    };
                    let mut saved: Vec<(&VarName, Option<Cerl>)> = Vec::new();
                    for (i, v) in vars.iter().enumerate() {
                        if let Cerl::Var(CVar { name, .. }) = v {
                            let old = match values.as_ref().map(|es| es[i].clone()) {
                                Some(value) => env.insert(name.clone(), value),
                                None => env.remove(name),
                            };
                            saved.push((name, old));
                        }
                    }

                    self.analyse_with_env(body, env);

                    // Restore in reverse insertion order so that any
                    // within-let shadowing unwinds correctly.
                    for (name, old) in saved.into_iter().rev() {
                        restore_binding(env, name, old);
                    }
                }
            }

            // case Arg of Clauses end -- analyse each clause body, shadowing
            // variables bound by the clause's patterns across the body.
            Cerl::Case(CCase { clauses, .. }) => {
                for clause in clauses {
                    if let Cerl::Clause(CClause { pats, body, .. }) = clause {
                        // Skip compiler-generated failure clauses:
                        // their guard is 'true' and body is a primop match_fail.
                        if is_match_fail_body(body) {
                            continue;
                        }
                        let mut bound = Vec::new();
                        collect_pattern_vars(pats, &mut bound);
                        let mut saved: Vec<(&VarName, Option<Cerl>)> =
                            Vec::with_capacity(bound.len());
                        for name in bound {
                            let old = env.remove(name);
                            saved.push((name, old));
                        }
                        // Descend into all non-failure clauses unconditionally.
                        // The static extractor cannot evaluate guards, so it
                        // surfaces every branch's return shapes as syntactic
                        // candidates, whether or not a runtime guard would
                        // select that branch.
                        // found_sup_shape is tracked per branch: cleared
                        // before the body and OR-ed back afterwards, so a
                        // branch is judged on its own outcome rather than an
                        // earlier branch's match.
                        let matched_before = self.found_sup_shape;
                        self.found_sup_shape = false;
                        self.analyse_with_env(body, env);
                        let branch_matched = self.found_sup_shape;
                        self.found_sup_shape = matched_before || branch_matched;
                        if !branch_matched {
                            // This non-failure branch never matched the
                            // supervisor return shape; per the published
                            // contract it is classified partial, not silently
                            // ignored.
                            self.mark_partial("branch does not match the supervisor return shape");
                        }
                        for (name, old) in saved.into_iter().rev() {
                            restore_binding(env, name, old);
                        }
                    }
                }
            }

            // The supervisor return: {ok, {SupFlags, ChildList}}.
            // Match a 2-tuple whose first element is the atom `ok` and
            // second element is a 2-tuple {SupFlags, ChildList}, where
            // ChildList is a list-shaped node (c_literal Nil/List, or
            // c_cons spine). This rules out gen_server-style
            // {ok, {Pid, Ref}} returns where the second element is NOT a
            // child list -- without the list-shape guard, any gen_server
            // returning a 2-tuple state would be mis-identified as a
            // supervisor.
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
                        // The second element of the inner 2-tuple must be a
                        // list-shaped node. A non-list (e.g. a pid, ref,
                        // atom, integer, or plain tuple) means this is NOT
                        // a supervisor return -- it is some other {ok, {A, B}}
                        // shape (e.g. gen_server {ok, {Pid, Ref}} state).
                        if !is_list_shaped(child_list_node) {
                            return;
                        }
                        self.found_sup_shape = true;
                        self.extract_child_list(child_list_node, env);
                    }
                    Cerl::Literal(CLiteral {
                        val: Term::Tuple(inner),
                        ..
                    }) if inner.len() == 2 && is_list_term(&inner[1]) => {
                        self.found_sup_shape = true;
                        self.extract_child_list_from_term(&inner[1]);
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
                    // The second element of the inner 2-tuple must be a
                    // list-shaped term. A non-list term (atom, integer, tuple,
                    // etc.) means this is a non-supervisor {ok, {A, B}} return
                    // (e.g. gen_server {ok, {state_a, 0}} state). Without this
                    // check, any gen_server returning a literal 2-tuple state
                    // would be mis-identified as a supervisor.
                    if !is_list_term(&inner[1]) {
                        return;
                    }
                    self.found_sup_shape = true;
                    self.extract_child_list_from_term(&inner[1]);
                }
            }

            // A body that is a bare variable resolves to its binding; the
            // bound value may be the supervisor return, as in
            // `R = case Arg of ... end, erlang:put(result, R), R`. An
            // unresolved or alias-chain variable has nothing more to
            // analyse statically.
            Cerl::Var(_) => {
                let Cerl::Var(CVar { name, .. }) = node else {
                    unreachable!("matched a Var arm on a non-var node");
                };
                let bound = env.get(name).cloned();
                if let Some(value) = bound
                    && !matches!(value, Cerl::Var(_))
                {
                    self.analyse_with_env(&value, env);
                }
            }

            // do Arg, Body -- the OTP compiler emits c_seq when the first
            // expression in a clause body is side-effect-only (no export
            // variables). `v3_core.erl:cexprs` wraps the body as:
            //   #c_seq{arg=Ce, body=Ces}
            // where `arg` is the side-effecting call (e.g. process_flag/2)
            // and `body` is the continuation where the supervisor return
            // expression lives. We recurse into the body only; the arg is
            // evaluated only for its side effect and never produces the
            // `{ok, {SupFlags, ChildList}}` shape.
            Cerl::Seq(CSeq { body, .. }) => {
                self.analyse_with_env(body, env);
            }

            // Anything else is not a supervisor return shape.
            _ => {}
        }
    }

    /// Extract child specs from the cerl node representing the child list.
    ///
    /// Three cases:
    /// - `c_literal(Term::List | Term::Nil)`: the OTP compiler folded the
    ///   whole list to a single literal (all elements were literals). Fast path.
    /// - `Cerl::Cons` spine: at least one element was non-literal, so the
    ///   compiler left the list as a cons-cell tree. Walk the spine: extract
    ///   literal siblings, mark Partial for any non-literal element, continue.
    /// - Anything else: the list is entirely non-literal (helper call, variable).
    ///   Mark Partial and keep the already-extracted specs from other branches.
    fn extract_child_list<'a>(&mut self, node: &'a Cerl, env: &'a Env) {
        match node {
            // A c_literal carrying the full child list -- all elements were
            // literal, so the compiler folded them to a single Term::List.
            Cerl::Literal(CLiteral { val, .. }) => {
                self.extract_child_list_from_term(val);
            }
            // A cons-spine: at least one element is non-literal. Walk the spine
            // extracting literal siblings; non-literal elements mark Partial but
            // do NOT discard the siblings that are extractable.
            Cerl::Cons(_) => {
                self.extract_cons_spine(node, env);
            }
            // A non-literal non-list node: helper call, unresolved variable, etc.
            _ => {
                self.mark_partial("non-literal child list (helper call or variable)");
            }
        }
    }

    /// Walk a `Cerl::Cons` spine and extract specs from each head element.
    ///
    /// For each head:
    /// - If it is a literal map or 6-tuple spec, extract it as a `ChildSpec`.
    /// - If it is a `Cerl::Map` or `Cerl::Tuple` (partially-literal Cerl node),
    ///   extract it with per-field Unknown for non-literal values.
    /// - Otherwise (variable, call, etc.) mark `Partial` and skip that element.
    ///
    /// Sibling elements continue to be processed regardless -- a single dynamic
    /// element does not suppress the literal neighbours.
    fn extract_cons_spine<'a>(&mut self, mut node: &'a Cerl, env: &'a Env) {
        // A rebinding such as `L = [X | L]` would otherwise revisit the same
        // cons forever.
        let mut seen = std::collections::HashSet::new();
        loop {
            match node {
                Cerl::Cons(cons) => {
                    if !seen.insert(std::ptr::from_ref(node)) {
                        self.mark_partial("cyclic child list");
                        break;
                    }
                    // The compiler SSA-names any non-literal compound (a Cerl::Map,
                    // a Cerl::Tuple, etc.) via a `c_let` wrapper, so the head is
                    // typically a `Cerl::Var` pointing into the let-binding env.
                    // `extract_one_spec_from_cerl` resolves it through env.
                    match self.extract_one_spec_from_cerl(&cons.hd, env) {
                        Some(spec) => self.specs.push(spec),
                        None => {
                            self.mark_partial(
                                "non-literal element in child list (variable or call)",
                            );
                        }
                    }
                    // Resolve the tail too: an SSA'd cons-spine tail also goes
                    // through a let-binding (rare but possible when the tail
                    // itself is a compound value).
                    node = resolve(env, &cons.tl);
                }
                // Proper list ends with a literal nil.
                Cerl::Literal(CLiteral { val: Term::Nil, .. }) => break,
                // A literal list tail (unusual but handle gracefully).
                Cerl::Literal(CLiteral {
                    val: Term::List { .. },
                    ..
                }) => {
                    self.extract_child_list(node, env);
                    break;
                }
                // Improper or non-nil tail: mark partial and stop.
                _ => {
                    self.mark_partial("improper or non-literal child list tail");
                    break;
                }
            }
        }
    }

    /// Try to extract one `ChildSpec` from a cerl node representing a single
    /// child spec element (the head of a cons-spine or any spec-position node).
    ///
    /// Handles:
    /// - `Cerl::Literal(Term::Map | Term::Tuple)`: fully-literal spec (reuses
    ///   the `extract_one_child` term-level path).
    /// - `Cerl::Map(CMap)`: partially-literal map spec; each pair whose value
    ///   is a literal yields `Known`, a non-literal value yields `Unknown`.
    /// - `Cerl::Tuple(CTuple)` of length 6: partially-literal 6-tuple spec;
    ///   each element that is a literal yields `Known`, else `Unknown`.
    ///
    /// Returns `None` for any other shape (variable, call, unrecognised node).
    fn extract_one_spec_from_cerl<'a>(&self, node: &'a Cerl, env: &'a Env) -> Option<ChildSpec> {
        // Resolve the incoming node through env: the compiler hands this
        // function SSA variables, not the nodes they name.
        let node = resolve(env, node);
        match node {
            // Fully-literal: delegate to the existing term-level extractor.
            Cerl::Literal(CLiteral { val, .. }) => self.extract_one_child(val).ok(),
            // Partially-literal map: extract per-pair, Unknown for non-literal values.
            Cerl::Map(CMap { arg, es, .. }) => self.extract_partial_map_cerl(arg, es, env),
            // Partially-literal 6-tuple: extract per-element.
            Cerl::Tuple(CTuple { es, .. }) if es.len() == 6 => {
                Some(self.extract_partial_tuple_cerl(es, env))
            }
            // Variable, call, or other non-spec node.
            _ => None,
        }
    }

    /// Extract a child spec from a partially-literal `Cerl::Map`.
    ///
    /// For each `CMapPair`, if the value is a `Cerl::Literal`, use its term
    /// for field extraction; otherwise the field is `Resolved::Unknown`.
    /// Missing optional keys get OTP defaults (same as the fully-literal map
    /// path) only when the key set is fully known: the base is an empty
    /// literal map and every key is a literal atom. Otherwise an absent key
    /// may be supplied by the base or by a dynamic key, so it is `Unknown`;
    /// a dynamic key may also overwrite any present key, so every field is.
    ///
    /// Pairs apply in order. An exact (`:=`) pair on a key that is provably
    /// absent raises `badkey` at run time, so no child exists: `None`.
    fn extract_partial_map_cerl<'a>(
        &self,
        base: &'a Cerl,
        pairs: &'a [Cerl],
        env: &'a Env,
    ) -> Option<ChildSpec> {
        // Build a key->Option<&Term> map from the cerl pairs. Keys and values
        // each get env-resolved: a `Cerl::Var` bound to a literal atom key
        // (or literal value) yields Known; a Var bound to a non-literal (a
        // call, an unresolved Var) yields Unknown for that field.
        let mut map: HashMap<&str, Option<&Term>> = HashMap::new();
        let mut non_atom_literals: Vec<&Term> = Vec::new();
        let mut dynamic_key = false;
        let closed_base = matches!(
            resolve(env, base),
            Cerl::Literal(CLiteral { val: Term::Map(m), .. }) if m.is_empty()
        );
        for pair in pairs {
            let Cerl::MapPair(CMapPair { op, key, val, .. }) = pair else {
                dynamic_key = true;
                continue;
            };
            let exact = matches!(
                op.as_ref(),
                Cerl::Literal(CLiteral { val: Term::Atom(a), .. }) if a.as_str() == "exact"
            );
            // Whether every earlier key is known, so absence is provable.
            let absence_provable = closed_base && !dynamic_key;
            match resolve(env, key.as_ref()) {
                Cerl::Literal(CLiteral {
                    val: Term::Atom(key_atom),
                    ..
                }) => {
                    if exact && absence_provable && !map.contains_key(key_atom.as_str()) {
                        return None;
                    }
                    let val_term = match resolve(env, val.as_ref()) {
                        Cerl::Literal(CLiteral { val: t, .. }) => Some(t),
                        _ => None,
                    };
                    map.insert(key_atom.as_str(), val_term);
                }
                // A literal non-atom key can never be one of the spec keys,
                // but a prior assoc (`=>`) still establishes it for a later
                // exact update (`:=`) such as `#{1 => a, 1 := b}`.
                Cerl::Literal(CLiteral { val: key_lit, .. }) => {
                    if exact
                        && absence_provable
                        && !non_atom_literals
                            .iter()
                            .any(|seen| literal_key_eq(seen, key_lit))
                    {
                        return None;
                    }
                    if !non_atom_literals
                        .iter()
                        .any(|seen| literal_key_eq(seen, key_lit))
                    {
                        non_atom_literals.push(key_lit);
                    }
                }
                _ => dynamic_key = true,
            }
        }
        if dynamic_key {
            for field in [
                "id",
                "start",
                "restart",
                "shutdown",
                "type",
                "modules",
                "significant",
            ] {
                map.insert(field, None);
            }
        }
        let closed_keys = closed_base && !dynamic_key;

        let id = match map.get("id") {
            Some(Some(v)) => Resolved::Known((*v).clone()),
            Some(None) => Resolved::Unknown, // non-literal id
            None => Resolved::Unknown,
        };

        let start = match map.get("start") {
            Some(Some(v)) => extract_start_mfa(v),
            _ => Resolved::Unknown,
        };

        let restart = match map.get("restart") {
            Some(Some(v)) => extract_restart(v),
            Some(None) => Resolved::Unknown,
            None => absent_default(closed_keys, RestartType::Permanent), // OTP default
        };

        let child_type = match map.get("type") {
            Some(Some(v)) => extract_child_type(v),
            Some(None) => Resolved::Unknown,
            None => absent_default(closed_keys, ChildType::Worker), // OTP default
        };

        let shutdown = match map.get("shutdown") {
            Some(Some(v)) => extract_shutdown(v),
            Some(None) => Resolved::Unknown,
            None => match &child_type {
                Resolved::Known(ty) if closed_keys => default_shutdown(ty),
                _ => Resolved::Unknown,
            },
        };

        let modules = match map.get("modules") {
            Some(Some(v)) => extract_modules(v),
            Some(None) => Resolved::Unknown,
            None => match &start {
                Resolved::Known(mfa) if closed_keys => {
                    Resolved::Known(Modules::List(vec![mfa.module.clone()]))
                }
                _ => Resolved::Unknown,
            },
        };

        let significant = match map.get("significant") {
            Some(Some(v)) => extract_significant(v),
            Some(None) => Resolved::Unknown,
            None => absent_default(closed_keys, false), // OTP default
        };

        Some(ChildSpec {
            id,
            start,
            restart,
            shutdown,
            child_type,
            modules,
            significant,
        })
    }

    /// Extract a child spec from a partially-literal `Cerl::Tuple` of length 6.
    ///
    /// Fields are positional: `{Id, Start, Restart, Shutdown, Type, Modules}`.
    /// Each element that is a `Cerl::Literal` contributes `Known(value)`;
    /// a non-literal element contributes `Unknown`.
    fn extract_partial_tuple_cerl<'a>(&self, es: &'a [Cerl], env: &'a Env) -> ChildSpec {
        // Each element gets env-resolved first; a `Cerl::Var` bound to a
        // literal in the let-chain becomes Known, a Var bound to a Call
        // (or unresolved) stays Unknown.
        let term_of = |node: &'a Cerl| -> Option<&'a Term> {
            match resolve(env, node) {
                Cerl::Literal(CLiteral { val, .. }) => Some(val),
                _ => None,
            }
        };

        let id = match term_of(&es[0]) {
            Some(t) => Resolved::Known(t.clone()),
            None => Resolved::Unknown,
        };
        let start = match term_of(&es[1]) {
            Some(t) => extract_start_mfa(t),
            None => Resolved::Unknown,
        };
        let restart = match term_of(&es[2]) {
            Some(t) => extract_restart(t),
            None => Resolved::Unknown,
        };
        let shutdown = match term_of(&es[3]) {
            Some(t) => extract_shutdown(t),
            None => Resolved::Unknown,
        };
        let child_type = match term_of(&es[4]) {
            Some(t) => extract_child_type(t),
            None => Resolved::Unknown,
        };
        let modules = match term_of(&es[5]) {
            Some(t) => extract_modules(t),
            None => Resolved::Unknown,
        };

        // Tuple form has no `significant` slot; OTP injects `false` during
        // tuple->map conversion (`supervisor.erl::check_childspec/2`).
        let significant = Resolved::Known(false);

        ChildSpec {
            id,
            start,
            restart,
            shutdown,
            child_type,
            modules,
            significant,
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
            Term::Map(pairs) => Ok(self.extract_map_form(pairs)),
            Term::Tuple(elems) if elems.len() == 6 => Ok(self.extract_tuple_form(elems)),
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
    ///
    /// A literal map always has a fully-known key set, so absent keys always
    /// get their defaults.
    fn extract_map_form(&self, pairs: &[(Term, Term)]) -> ChildSpec {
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
        let shutdown = match map.get("shutdown") {
            Some(v) => extract_shutdown(v),
            None => match &child_type {
                Resolved::Known(ty) => default_shutdown(ty),
                Resolved::Unknown => Resolved::Unknown,
            },
        };

        // Modules default: [start_module] if start MFA is known.
        let modules = match map.get("modules") {
            Some(v) => extract_modules(v),
            None => match &start {
                Resolved::Known(mfa) => Resolved::Known(Modules::List(vec![mfa.module.clone()])),
                Resolved::Unknown => Resolved::Unknown,
            },
        };

        let significant = match map.get("significant") {
            Some(v) => extract_significant(v),
            None => Resolved::Known(false), // OTP default
        };

        ChildSpec {
            id,
            start,
            restart,
            shutdown,
            child_type,
            modules,
            significant,
        }
    }

    // ---------------------------------------------------------------------------
    // Tuple-form child spec
    // ---------------------------------------------------------------------------

    /// Extract from `{Id, {M,F,Args}, Restart, Shutdown, Type, Modules}`.
    fn extract_tuple_form(&self, elems: &[Term]) -> ChildSpec {
        let id = Resolved::Known(elems[0].clone());
        let start = extract_start_mfa(&elems[1]);
        let restart = extract_restart(&elems[2]);
        let shutdown = extract_shutdown(&elems[3]);
        let child_type = extract_child_type(&elems[4]);
        let modules = extract_modules(&elems[5]);
        // Tuple form has no `significant` slot; OTP injects `false` during
        // tuple->map conversion (`supervisor.erl::check_childspec/2`).
        let significant = Resolved::Known(false);

        ChildSpec {
            id,
            start,
            restart,
            shutdown,
            child_type,
            modules,
            significant,
        }
    }

    fn mark_partial(&mut self, reason: &'static str) {
        self.completeness = Completeness::Partial(reason);
    }
}

// ---------------------------------------------------------------------------
// Field-level extractors
// ---------------------------------------------------------------------------

/// An absent key's OTP default when the key set is closed, else `Unknown`.
fn absent_default<T>(closed_keys: bool, value: T) -> Resolved<T> {
    if closed_keys {
        Resolved::Known(value)
    } else {
        Resolved::Unknown
    }
}

/// OTP's default `shutdown` for a child of the given type.
fn default_shutdown(ty: &ChildType) -> Resolved<Shutdown> {
    Resolved::Known(match ty {
        ChildType::Supervisor => Shutdown::Infinity,
        ChildType::Worker => Shutdown::Timeout(5000),
    })
}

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
        // Any non-negative integer is a valid OTP shutdown timeout per
        // `supervisor.erl::validShutdown/1`; `term_to_u64` covers all three
        // integer wire shapes (SmallInteger, Integer, BigInt that fits u64).
        // BigInt values that exceed `u64::MAX` collapse to `Unknown` --
        // the typed `Shutdown::Timeout(u64)` representation cannot carry
        // them.
        _ => match erly_etf::term_to_u64(term) {
            Some(n) => Resolved::Known(Shutdown::Timeout(n)),
            None => Resolved::Unknown,
        },
    }
}

fn extract_significant(term: &Term) -> Resolved<bool> {
    match term {
        Term::Atom(a) if a.as_str() == "true" => Resolved::Known(true),
        Term::Atom(a) if a.as_str() == "false" => Resolved::Known(false),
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
            let mut atoms = Vec::with_capacity(elements.len());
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

/// True when a `Term` is list-shaped (nil or a list node). The tail of a
/// list node is checked separately where the elements are traversed.
///
/// Used on the fully-literal `{ok, {SupFlags, ChildList}}` path: the
/// second element of the inner 2-tuple must be a list-shaped term, so a
/// gen_server returning `{ok, {A, B}}` with a non-list `B` is rejected
/// rather than mis-identified as a supervisor.
fn is_list_term(term: &Term) -> bool {
    matches!(term, Term::Nil | Term::List { .. })
}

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
/// node itself otherwise (including for non-Var nodes). Keying on
/// `&VarName` covers both user-visible atom names (`ChildSpecs`,
/// `SupFlags`) and compiler-generated numeric ids (`_2` arrives as
/// `VarName::Integer(2)`); the OTP compiler SSA-names any non-literal
/// compound expression via a `c_let` wrapper using a numeric id, so the
/// integer-named case is the common one in supervisor `init/1` bodies.
fn resolve<'a>(env: &'a Env, node: &'a Cerl) -> &'a Cerl {
    // One step suffices: stored values are resolved deeply at their
    // binding (see `resolve_deep`), so a lookup never hands back a
    // variable that has a binding of its own.
    if let Cerl::Var(CVar { name, .. }) = node
        && let Some(bound) = env.get(name)
    {
        return bound;
    }
    node
}

/// Bound above which `resolve_deep` stops substituting and hands the
/// remaining spine back as-is. A hand-assembled input deeper than this
/// keeps late read-time resolution for its innermost elements instead of
/// recursing without bound.
const MAX_DEEP_RESOLVE_DEPTH: usize = 128;

/// Resolve `node`'s variable references against `env`, capturing the
/// values each name had where the binding was created.
///
/// Core Erlang is SSA: every free variable of a `c_let` right-hand side
/// is bound before the binding, so resolving eagerly gives each stored
/// value its lexical meaning and a later rebinding of the same name
/// cannot be read through it. Every node kind is substituted, including
/// arm families: a case bound to a name keeps the values its clause
/// bodies referenced at the binding, and clause patterns, `c_fun`
/// parameters, and `c_try` binder lists mask the names they bind so an
/// inner shadowing binder is not substituted away. Nested `c_let`
/// bindings resolve their argument in the enclosing scope and extend the
/// mask over their own binders.
///
/// Alias chains are followed with a seen-set, so a hand-assembled cycle
/// terminates and leaves the variable in place; `depth` bounds the walk
/// for hand-assembled inputs.
fn resolve_deep(env: &Env, node: &Cerl, depth: usize) -> Cerl {
    resolve_deep_masked(env, &HashSet::new(), node, depth)
}

fn resolve_deep_masked(env: &Env, mask: &HashSet<VarName>, node: &Cerl, depth: usize) -> Cerl {
    if depth >= MAX_DEEP_RESOLVE_DEPTH {
        return node.clone();
    }
    match node {
        Cerl::Var(var) => {
            if mask.contains(&var.name) {
                // An enclosing binder in the copied value shadows the
                // environment; the reference stays as written.
                return node.clone();
            }
            let mut seen = HashSet::new();
            seen.insert(var.name.clone());
            let mut current = env.get(&var.name).cloned();
            while let Some(bound) = current {
                match bound {
                    Cerl::Var(next) if seen.insert(next.name.clone()) => {
                        current = env.get(&next.name).cloned();
                    }
                    resolved => return resolved,
                }
            }
            node.clone()
        }
        // Arm families and binders.
        Cerl::Case(c) => Cerl::Case(CCase {
            anno: c.anno.clone(),
            arg: Box::new(resolve_deep_masked(env, mask, &c.arg, depth + 1)),
            clauses: c
                .clauses
                .iter()
                .map(|cl| resolve_clause_deep(env, mask, cl, depth + 1))
                .collect(),
        }),
        Cerl::Receive(r) => Cerl::Receive(CReceive {
            anno: r.anno.clone(),
            clauses: r
                .clauses
                .iter()
                .map(|cl| resolve_clause_deep(env, mask, cl, depth + 1))
                .collect(),
            timeout: Box::new(resolve_deep_masked(env, mask, &r.timeout, depth + 1)),
            action: Box::new(resolve_deep_masked(env, mask, &r.action, depth + 1)),
        }),
        Cerl::Try(t) => {
            let mut body_mask = mask.clone();
            mask_cerl_vars(&t.vars, &mut body_mask);
            let mut handler_mask = mask.clone();
            mask_cerl_vars(&t.evars, &mut handler_mask);
            Cerl::Try(CTry {
                anno: t.anno.clone(),
                arg: Box::new(resolve_deep_masked(env, mask, &t.arg, depth + 1)),
                vars: t.vars.clone(),
                body: Box::new(resolve_deep_masked(env, &body_mask, &t.body, depth + 1)),
                evars: t.evars.clone(),
                handler: Box::new(resolve_deep_masked(
                    env,
                    &handler_mask,
                    &t.handler,
                    depth + 1,
                )),
            })
        }
        Cerl::Fun(f) => {
            let mut body_mask = mask.clone();
            mask_cerl_vars(&f.vars, &mut body_mask);
            Cerl::Fun(CFun {
                anno: f.anno.clone(),
                vars: f.vars.clone(),
                body: Box::new(resolve_deep_masked(env, &body_mask, &f.body, depth + 1)),
            })
        }
        Cerl::Let(l) => {
            let arg = resolve_deep_masked(env, mask, &l.arg, depth + 1);
            let mut body_mask = mask.clone();
            mask_cerl_vars(&l.vars, &mut body_mask);
            Cerl::Let(CLet {
                anno: l.anno.clone(),
                vars: l.vars.clone(),
                arg: Box::new(arg),
                body: Box::new(resolve_deep_masked(env, &body_mask, &l.body, depth + 1)),
            })
        }
        Cerl::Letrec(lr) => {
            let mut def_mask = mask.clone();
            for (name, _) in &lr.defs {
                if let Cerl::Var(CVar { name, .. }) = name {
                    def_mask.insert(name.clone());
                }
            }
            let defs = lr
                .defs
                .iter()
                .map(|(name, fun)| {
                    (
                        name.clone(),
                        resolve_deep_masked(env, &def_mask, fun, depth + 1),
                    )
                })
                .collect();
            Cerl::Letrec(CLetrec {
                anno: lr.anno.clone(),
                defs,
                body: Box::new(resolve_deep_masked(env, &def_mask, &lr.body, depth + 1)),
            })
        }
        Cerl::Seq(seq) => Cerl::Seq(CSeq {
            anno: seq.anno.clone(),
            arg: Box::new(resolve_deep_masked(env, mask, &seq.arg, depth + 1)),
            body: Box::new(resolve_deep_masked(env, mask, &seq.body, depth + 1)),
        }),
        Cerl::Catch(c) => Cerl::Catch(CCatch {
            anno: c.anno.clone(),
            body: Box::new(resolve_deep_masked(env, mask, &c.body, depth + 1)),
        }),
        // Expression containers.
        Cerl::Apply(a) => Cerl::Apply(CApply {
            anno: a.anno.clone(),
            op: Box::new(resolve_deep_masked(env, mask, &a.op, depth + 1)),
            args: a
                .args
                .iter()
                .map(|e| resolve_deep_masked(env, mask, e, depth + 1))
                .collect(),
        }),
        Cerl::Call(c) => Cerl::Call(CCall {
            anno: c.anno.clone(),
            module: Box::new(resolve_deep_masked(env, mask, &c.module, depth + 1)),
            name: Box::new(resolve_deep_masked(env, mask, &c.name, depth + 1)),
            args: c
                .args
                .iter()
                .map(|e| resolve_deep_masked(env, mask, e, depth + 1))
                .collect(),
        }),
        Cerl::Primop(p) => Cerl::Primop(CPrimop {
            anno: p.anno.clone(),
            name: Box::new(resolve_deep_masked(env, mask, &p.name, depth + 1)),
            args: p
                .args
                .iter()
                .map(|e| resolve_deep_masked(env, mask, e, depth + 1))
                .collect(),
        }),
        Cerl::Cons(cons) => Cerl::Cons(CCons {
            anno: cons.anno.clone(),
            hd: Box::new(resolve_deep_masked(env, mask, &cons.hd, depth + 1)),
            tl: Box::new(resolve_deep_masked(env, mask, &cons.tl, depth + 1)),
        }),
        Cerl::Tuple(tuple) => Cerl::Tuple(CTuple {
            anno: tuple.anno.clone(),
            es: tuple
                .es
                .iter()
                .map(|e| resolve_deep_masked(env, mask, e, depth + 1))
                .collect(),
        }),
        Cerl::Values(values) => Cerl::Values(CValues {
            anno: values.anno.clone(),
            es: values
                .es
                .iter()
                .map(|e| resolve_deep_masked(env, mask, e, depth + 1))
                .collect(),
        }),
        Cerl::Map(m) => Cerl::Map(CMap {
            anno: m.anno.clone(),
            arg: Box::new(resolve_deep_masked(env, mask, &m.arg, depth + 1)),
            es: m
                .es
                .iter()
                .map(|e| resolve_deep_masked(env, mask, e, depth + 1))
                .collect(),
            is_pat: m.is_pat,
        }),
        Cerl::MapPair(p) => Cerl::MapPair(CMapPair {
            anno: p.anno.clone(),
            op: Box::new(resolve_deep_masked(env, mask, &p.op, depth + 1)),
            key: Box::new(resolve_deep_masked(env, mask, &p.key, depth + 1)),
            val: Box::new(resolve_deep_masked(env, mask, &p.val, depth + 1)),
        }),
        Cerl::Record(r) => Cerl::Record(CRecord {
            anno: r.anno.clone(),
            arg: Box::new(resolve_deep_masked(env, mask, &r.arg, depth + 1)),
            id: Box::new(resolve_deep_masked(env, mask, &r.id, depth + 1)),
            es: r
                .es
                .iter()
                .map(|e| resolve_deep_masked(env, mask, e, depth + 1))
                .collect(),
        }),
        Cerl::RecordPair(p) => Cerl::RecordPair(CRecordPair {
            anno: p.anno.clone(),
            key: Box::new(resolve_deep_masked(env, mask, &p.key, depth + 1)),
            val: Box::new(resolve_deep_masked(env, mask, &p.val, depth + 1)),
        }),
        Cerl::Binary(b) => Cerl::Binary(CBinary {
            anno: b.anno.clone(),
            segments: b
                .segments
                .iter()
                .map(|seg| CBitstr {
                    anno: seg.anno.clone(),
                    val: Box::new(resolve_deep_masked(env, mask, &seg.val, depth + 1)),
                    size: Box::new(resolve_deep_masked(env, mask, &seg.size, depth + 1)),
                    unit: Box::new(resolve_deep_masked(env, mask, &seg.unit, depth + 1)),
                    type_: Box::new(resolve_deep_masked(env, mask, &seg.type_, depth + 1)),
                    flags: Box::new(resolve_deep_masked(env, mask, &seg.flags, depth + 1)),
                })
                .collect(),
        }),
        // Pattern-position nodes carry binders, not references.
        Cerl::Alias(_) | Cerl::Bitstr(_) | Cerl::Clause(_) => node.clone(),
        // Leaves.
        Cerl::Literal(_) | Cerl::Opaque(_) => node.clone(),
    }
}

/// Resolve one `c_clause` of an arm family: patterns stay verbatim (they
/// bind), while the guard and body resolve with the pattern-bound names
/// masked over the enclosing scope.
fn resolve_clause_deep(env: &Env, mask: &HashSet<VarName>, clause: &Cerl, depth: usize) -> Cerl {
    let Cerl::Clause(c) = clause else {
        return resolve_deep_masked(env, mask, clause, depth);
    };
    let mut body_mask = mask.clone();
    let mut bound = Vec::new();
    collect_pattern_vars(&c.pats, &mut bound);
    for name in bound {
        body_mask.insert(name.clone());
    }
    Cerl::Clause(CClause {
        anno: c.anno.clone(),
        pats: c.pats.clone(),
        guard: Box::new(resolve_deep_masked(env, &body_mask, &c.guard, depth)),
        body: Box::new(resolve_deep_masked(env, &body_mask, &c.body, depth)),
    })
}

/// Insert every name bound by a binder list (`c_let`, `c_fun`, `c_try`)
/// into `mask`.
fn mask_cerl_vars(binders: &[Cerl], mask: &mut HashSet<VarName>) {
    for binder in binders {
        if let Cerl::Var(CVar { name, .. }) = binder {
            mask.insert(name.clone());
        }
    }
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

/// True when the cerl node is either positively list-shaped or ambiguous
/// (a call/apply/variable whose runtime type cannot be determined statically).
///
/// Returns `false` only when the node is *statically* a non-list:
/// - A `Cerl::Literal` whose term is not `Term::Nil` or `Term::List`.
/// - A `Cerl::Tuple` or `Cerl::Map` (syntactically not a list).
///
/// For `Cerl::Apply`, `Cerl::Call`, and unresolved `Cerl::Var` nodes we
/// return `true` (conservative): the runtime value might be a list, so we
/// treat the branch as a potential supervisor and let `extract_child_list`
/// mark it `Partial`. This preserves the existing `Partial` behaviour for
/// helper-function-built child lists. The decisive rejection is for
/// statically-known non-lists: a gen_server that returns
/// `{ok, some_atom}` or `{ok, {Pid, Ref}}` where `Ref` is a literal ref
/// term, etc.
///
/// In practice the important distinction is `{ok, {SupFlags, ChildList}}`
/// (where ChildList is a literal-list or cons-spine) vs. `{ok, non_tuple}`
/// (gen_server returning `{ok, State}` where State is an atom, map, or
/// single-element tuple). The Cerl::Tuple(2) guard on the inner element
/// already enforces the 2-tuple shape; this function enforces the list shape
/// on the second element.
fn is_list_shaped(node: &Cerl) -> bool {
    match node {
        // Positively a list.
        Cerl::Literal(CLiteral {
            val: Term::Nil | Term::List { .. },
            ..
        }) => true,
        Cerl::Cons(_) => true,
        // Statically a non-list literal (atom, integer, tuple, etc.).
        Cerl::Literal(_) => false,
        // Syntactically a tuple or map -- not a list.
        Cerl::Tuple(_) | Cerl::Map(_) => false,
        // Call, apply, variable, or anything else: ambiguous. Be conservative
        // and allow it through; extract_child_list will mark Partial.
        _ => true,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_erlang::{CCons, CPrimop};
    use erly_etf::{BigInt, Sign};

    #[test]
    fn shutdown_accepts_small_integer() {
        assert_eq!(
            extract_shutdown(&Term::SmallInteger(255)),
            Resolved::Known(Shutdown::Timeout(255))
        );
    }

    #[test]
    fn shutdown_accepts_positive_integer() {
        assert_eq!(
            extract_shutdown(&Term::Integer(5000)),
            Resolved::Known(Shutdown::Timeout(5000))
        );
    }

    #[test]
    fn shutdown_rejects_negative_integer() {
        assert_eq!(extract_shutdown(&Term::Integer(-1)), Resolved::Unknown);
    }

    #[test]
    fn shutdown_accepts_positive_bigint_fitting_u64() {
        // 2^33 = 8_589_934_592 -- exceeds i32 (so encoded as BigInt) but
        // fits comfortably in u64. OTP `validShutdown/1` accepts any
        // non-negative integer regardless of magnitude.
        let value: u64 = 8_589_934_592;
        let mut digits = Vec::new();
        let mut v = value;
        while v > 0 {
            digits.push((v & 0xff) as u8);
            v >>= 8;
        }
        let bi = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        });
        assert_eq!(
            extract_shutdown(&bi),
            Resolved::Known(Shutdown::Timeout(value))
        );
    }

    #[test]
    fn shutdown_rejects_negative_bigint() {
        let bi = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0x00, 0x00, 0x00, 0x00, 0x01],
        });
        assert_eq!(extract_shutdown(&bi), Resolved::Unknown);
    }

    #[test]
    fn shutdown_rejects_bigint_exceeding_u64() {
        // 9 base-256 digits = value above u64::MAX; cannot fit a `Timeout`.
        let bi = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xff; 9],
        });
        assert_eq!(extract_shutdown(&bi), Resolved::Unknown);
    }

    // -----------------------------------------------------------------------
    // Env-threading regression test
    // -----------------------------------------------------------------------
    //
    // The OTP compiler SSA-names any non-literal compound expression in
    // `init/1`'s child list via a `c_let` wrapper, so the cons-spine head is
    // typically a `Cerl::Var`. Without env-resolving the head before
    // matching, the partial-extraction arms in `extract_one_spec_from_cerl`
    // (`Cerl::Map`, `Cerl::Tuple(6)`) are unreachable. This test builds the
    // SSA-shape directly and asserts the partial-map path returns Some.

    fn lit_atom(s: &str) -> Cerl {
        Cerl::Literal(CLiteral {
            anno: Vec::new(),
            val: Term::Atom(Atom::known(s)),
        })
    }

    fn lit_term(t: Term) -> Cerl {
        Cerl::Literal(CLiteral {
            anno: Vec::new(),
            val: t,
        })
    }

    fn map_pair(key: Cerl, val: Cerl) -> Cerl {
        Cerl::MapPair(CMapPair {
            anno: Vec::new(),
            op: Box::new(lit_atom("assoc")),
            key: Box::new(key),
            val: Box::new(val),
        })
    }

    fn cerl_var(name: &str) -> Cerl {
        Cerl::Var(CVar {
            anno: Vec::new(),
            name: VarName::Atom(Atom::known(name)),
        })
    }

    fn proper_term_list(elements: Vec<Term>) -> Term {
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }

    fn literal_supervisor_return(child_list: Term) -> Cerl {
        lit_term(Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::Tuple(vec![Term::Map(Vec::new()), child_list]),
        ]))
    }

    fn cerl_supervisor_return(child_list: Cerl) -> Cerl {
        Cerl::Tuple(CTuple {
            anno: Vec::new(),
            es: vec![
                lit_atom("ok"),
                Cerl::Tuple(CTuple {
                    anno: Vec::new(),
                    es: vec![lit_term(Term::Map(Vec::new())), child_list],
                }),
            ],
        })
    }

    #[test]
    fn empty_child_list_is_complete_supervisor_shape() {
        let node = literal_supervisor_return(Term::Nil);
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&node);

        assert!(ctx.found_sup_shape);
        assert!(ctx.specs.is_empty());
        assert_eq!(ctx.completeness, Completeness::Complete);
    }

    #[test]
    fn cerl_outer_tuple_accepts_literal_inner_supervisor_tuple() {
        let node = Cerl::Tuple(CTuple {
            anno: Vec::new(),
            es: vec![
                lit_atom("ok"),
                lit_term(Term::Tuple(vec![Term::Map(Vec::new()), Term::Nil])),
            ],
        });
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&node);

        assert!(ctx.found_sup_shape);
        assert!(ctx.specs.is_empty());
        assert_eq!(ctx.completeness, Completeness::Complete);
    }

    #[test]
    fn unrecognised_child_spec_shape_marks_partial() {
        let node = literal_supervisor_return(proper_term_list(vec![Term::Atom(Atom::known(
            "not_a_child_spec",
        ))]));
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&node);

        assert!(ctx.found_sup_shape);
        assert!(ctx.specs.is_empty());
        assert_eq!(
            ctx.completeness,
            Completeness::Partial("unrecognised child spec shape (neither map nor 6-tuple)")
        );
    }

    #[test]
    fn is_match_fail_body_detects_direct_and_let_wrapped_primop() {
        let primop = Cerl::Primop(CPrimop {
            anno: Vec::new(),
            name: Box::new(lit_atom("match_fail")),
            args: Vec::new(),
        });
        assert!(is_match_fail_body(&primop));

        let wrapped = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![cerl_var("Ignored")],
            arg: Box::new(primop),
            body: Box::new(lit_atom("unreached")),
        });
        assert!(is_match_fail_body(&wrapped));
        assert!(!is_match_fail_body(&lit_atom("match_fail")));
    }

    #[test]
    fn is_list_shaped_distinguishes_non_lists_from_ambiguous_nodes() {
        assert!(is_list_shaped(&lit_term(Term::Nil)));
        assert!(is_list_shaped(&Cerl::Cons(CCons {
            anno: Vec::new(),
            hd: Box::new(lit_atom("child")),
            tl: Box::new(lit_term(Term::Nil)),
        })));
        assert!(is_list_shaped(&cerl_var("RuntimeValue")));

        assert!(!is_list_shaped(&lit_atom("not_a_list")));
        assert!(!is_list_shaped(&Cerl::Tuple(CTuple {
            anno: Vec::new(),
            es: Vec::new(),
        })));
        assert!(!is_list_shaped(&Cerl::Map(CMap {
            anno: Vec::new(),
            arg: Box::new(lit_term(Term::Map(Vec::new()))),
            es: Vec::new(),
            is_pat: false,
        })));
    }

    #[test]
    fn count_term_list_spine_counts_only_proper_terms() {
        assert_eq!(count_term_list_spine(&Term::Nil), Some(0));
        assert_eq!(
            count_term_list_spine(&proper_term_list(vec![
                Term::Atom(Atom::known("a")),
                Term::Atom(Atom::known("b")),
            ])),
            Some(2)
        );
        assert_eq!(count_term_list_spine(&Term::Atom(Atom::known("a"))), None);
        assert_eq!(
            count_term_list_spine(&Term::List {
                elements: vec![Term::Atom(Atom::known("a"))],
                tail: Box::new(Term::Atom(Atom::known("tail"))),
            }),
            None
        );
    }

    #[test]
    fn extract_modules_handles_dynamic_lists_and_unknown_shapes() {
        assert_eq!(
            extract_modules(&Term::Atom(Atom::known("dynamic"))),
            Resolved::Known(Modules::Dynamic)
        );
        assert_eq!(
            extract_modules(&Term::Nil),
            Resolved::Known(Modules::List(Vec::new()))
        );
        assert_eq!(
            extract_modules(&proper_term_list(vec![
                Term::Atom(Atom::known("worker_a")),
                Term::Atom(Atom::known("worker_b")),
            ])),
            Resolved::Known(Modules::List(vec![
                Atom::known("worker_a"),
                Atom::known("worker_b"),
            ]))
        );
        assert_eq!(
            extract_modules(&proper_term_list(vec![Term::Integer(1)])),
            Resolved::Unknown
        );
        assert_eq!(
            extract_modules(&Term::List {
                elements: vec![Term::Atom(Atom::known("worker_a"))],
                tail: Box::new(Term::Atom(Atom::known("tail"))),
            }),
            Resolved::Unknown
        );
    }

    #[test]
    fn let_binding_does_not_leak_between_case_clauses() {
        let child_specs_var = cerl_var("ChildSpecs");
        let first_clause_body = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![child_specs_var.clone()],
            arg: Box::new(lit_term(Term::Nil)),
            body: Box::new(cerl_supervisor_return(child_specs_var.clone())),
        });
        let second_clause_body = cerl_supervisor_return(child_specs_var);
        let case = Cerl::Case(CCase {
            anno: Vec::new(),
            arg: Box::new(lit_atom("ignored")),
            clauses: vec![
                Cerl::Clause(CClause {
                    anno: Vec::new(),
                    pats: Vec::new(),
                    guard: Box::new(lit_atom("true")),
                    body: Box::new(first_clause_body),
                }),
                Cerl::Clause(CClause {
                    anno: Vec::new(),
                    pats: Vec::new(),
                    guard: Box::new(lit_atom("true")),
                    body: Box::new(second_clause_body),
                }),
            ],
        });

        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&case);

        assert!(ctx.found_sup_shape);
        assert!(ctx.specs.is_empty());
        assert_eq!(
            ctx.completeness,
            Completeness::Partial("non-literal child list (helper call or variable)")
        );
    }

    #[test]
    fn shadowed_let_binding_restores_previous_value() {
        let child_specs_var = cerl_var("ChildSpecs");
        let singleton_child_list = proper_term_list(vec![Term::Map(Vec::new())]);
        let first_clause_body = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![child_specs_var.clone()],
            arg: Box::new(lit_term(singleton_child_list)),
            body: Box::new(cerl_supervisor_return(child_specs_var.clone())),
        });
        let second_clause_body = cerl_supervisor_return(child_specs_var.clone());
        let case = Cerl::Case(CCase {
            anno: Vec::new(),
            arg: Box::new(lit_atom("ignored")),
            clauses: vec![
                Cerl::Clause(CClause {
                    anno: Vec::new(),
                    pats: Vec::new(),
                    guard: Box::new(lit_atom("true")),
                    body: Box::new(first_clause_body),
                }),
                Cerl::Clause(CClause {
                    anno: Vec::new(),
                    pats: Vec::new(),
                    guard: Box::new(lit_atom("true")),
                    body: Box::new(second_clause_body),
                }),
            ],
        });
        let outer = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![child_specs_var],
            arg: Box::new(lit_term(Term::Nil)),
            body: Box::new(case),
        });

        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&outer);

        assert!(ctx.found_sup_shape);
        assert_eq!(ctx.specs.len(), 1);
        assert_eq!(ctx.completeness, Completeness::Complete);
        // Identity: the one spec must be the empty-map child from the
        // inner binding's singleton list, not anything derived from the
        // outer `Nil` binding it shadows.
        assert_eq!(
            ctx.specs[0],
            ChildSpec {
                id: Resolved::Unknown,
                start: Resolved::Unknown,
                restart: Resolved::Known(RestartType::Permanent),
                shutdown: Resolved::Known(Shutdown::Timeout(5000)),
                child_type: Resolved::Known(ChildType::Worker),
                modules: Resolved::Unknown,
                significant: Resolved::Known(false),
            }
        );
    }

    #[test]
    fn extract_one_spec_resolves_var_to_partial_map() {
        // Build the compiler's SSA shape: a `Cerl::Var` bound (via env) to a
        // `Cerl::Map` whose `shutdown` value is non-literal (another Var,
        // unresolved). Expected: Some(ChildSpec) with `shutdown = Unknown`,
        // other fields Known from their literal pairs.
        let map_node = Cerl::Map(CMap {
            anno: Vec::new(),
            arg: Box::new(lit_term(Term::Map(Vec::new()))),
            es: vec![
                map_pair(lit_atom("id"), lit_atom("my_worker")),
                map_pair(
                    lit_atom("start"),
                    lit_term(Term::Tuple(vec![
                        Term::Atom(Atom::known("my_worker")),
                        Term::Atom(Atom::known("start_link")),
                        Term::Nil,
                    ])),
                ),
                // Non-literal value: an unresolved variable. Must yield
                // `shutdown = Unknown`, NOT cause the whole extraction to
                // bail out.
                map_pair(lit_atom("shutdown"), cerl_var("DynShutdown")),
            ],
            is_pat: false,
        });

        let spec_map_name = VarName::Atom(Atom::known("SpecMap"));
        let head = Cerl::Var(CVar {
            anno: Vec::new(),
            name: spec_map_name.clone(),
        });
        let mut env: Env = HashMap::new();
        env.insert(spec_map_name.clone(), map_node.clone());

        let ctx = ExtractCtx::default();
        let spec = ctx
            .extract_one_spec_from_cerl(&head, &env)
            .expect("env-resolve should reach Cerl::Map arm and yield Some");

        assert_eq!(
            spec.id,
            Resolved::Known(Term::Atom(Atom::known("my_worker")))
        );
        assert!(matches!(spec.start, Resolved::Known(_)));
        assert_eq!(spec.shutdown, Resolved::Unknown);
    }

    #[test]
    fn extract_one_spec_resolves_var_to_partial_tuple() {
        // Same shape but for the 6-tuple form. `Id` element is a Var bound
        // (via env) to a literal atom; `Shutdown` is an unresolved Var.
        let id_term = lit_atom("worker_x");
        let tuple_node = Cerl::Tuple(CTuple {
            anno: Vec::new(),
            es: vec![
                cerl_var("Id"),
                lit_term(Term::Tuple(vec![
                    Term::Atom(Atom::known("my_worker")),
                    Term::Atom(Atom::known("start_link")),
                    Term::Nil,
                ])),
                lit_atom("permanent"),
                cerl_var("DynShutdown"),
                lit_atom("worker"),
                lit_term(Term::List {
                    elements: vec![Term::Atom(Atom::known("my_worker"))],
                    tail: Box::new(Term::Nil),
                }),
            ],
        });

        let spec_tuple_name = VarName::Atom(Atom::known("SpecTuple"));
        let id_name = VarName::Atom(Atom::known("Id"));
        let head = Cerl::Var(CVar {
            anno: Vec::new(),
            name: spec_tuple_name.clone(),
        });
        let mut env: Env = HashMap::new();
        env.insert(spec_tuple_name.clone(), tuple_node.clone());
        env.insert(id_name.clone(), id_term.clone());

        let ctx = ExtractCtx::default();
        let spec = ctx
            .extract_one_spec_from_cerl(&head, &env)
            .expect("env-resolve should reach Cerl::Tuple(6) arm and yield Some");

        // Id resolved through nested env.
        assert_eq!(
            spec.id,
            Resolved::Known(Term::Atom(Atom::known("worker_x")))
        );
        // Shutdown unresolved.
        assert_eq!(spec.shutdown, Resolved::Unknown);
        // Other literals come through.
        assert_eq!(spec.restart, Resolved::Known(RestartType::Permanent));
        assert_eq!(spec.child_type, Resolved::Known(ChildType::Worker));
    }

    #[test]
    fn multi_var_let_resolves_all_bound_vars() {
        // The compiler can emit a multi-value `let` when several bindings
        // are computed together:
        //   let <Id, Other> = <worker_x, 5000>
        //   in  let <ChildSpecs> =
        //             [ {Id, {my_worker,start_link,[]},
        //                permanent, Other, worker, [my_worker]} ]
        //       in  {ok, {#{}, ChildSpecs}}
        // The `arg` is a c_values node whose arity matches the var count.
        // Core Erlang is SSA, so the c_values elements reference only
        // enclosing bindings; the later `Id` and `Other` reads happen in the
        // inner let's right-hand side, through the environment the multi-var
        // let installed. All three bindings are load-bearing: `Id` and
        // `Other` feed the 6-tuple's id and shutdown fields and
        // `ChildSpecs` is needed to reach the child list at all. This
        // exercises the multi-var env extension end to end through
        // `analyse_with_env`.
        let id_var = cerl_var("Id");
        let other_var = cerl_var("Other");
        let child_specs_var = cerl_var("ChildSpecs");

        // A partially-literal 6-tuple whose id element is the bound `Id`
        // var and whose shutdown element is the bound `Other` var; every
        // other element is a literal.
        let spec_tuple = Cerl::Tuple(CTuple {
            anno: Vec::new(),
            es: vec![
                id_var.clone(),
                lit_term(Term::Tuple(vec![
                    Term::Atom(Atom::known("my_worker")),
                    Term::Atom(Atom::known("start_link")),
                    Term::Nil,
                ])),
                lit_atom("permanent"),
                other_var.clone(),
                lit_atom("worker"),
                lit_term(Term::List {
                    elements: vec![Term::Atom(Atom::known("my_worker"))],
                    tail: Box::new(Term::Nil),
                }),
            ],
        });

        // The child list as a cons spine (it contains a non-literal tuple,
        // so the compiler cannot fold it to a single literal).
        let child_list = Cerl::Cons(CCons {
            anno: Vec::new(),
            hd: Box::new(spec_tuple),
            tl: Box::new(lit_term(Term::Nil)),
        });

        // Inner single-var let: binding `ChildSpecs` reads `Id` through the
        // environment the outer multi-var let installed (SSA-legal: free
        // variables of a right-hand side are bound before the binding).
        let inner = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![child_specs_var.clone()],
            arg: Box::new(child_list),
            body: Box::new(cerl_supervisor_return(child_specs_var)),
        });

        let node = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![id_var, cerl_var("Other")],
            arg: Box::new(Cerl::Values(CValues {
                anno: Vec::new(),
                es: vec![lit_atom("worker_x"), lit_term(Term::Integer(5000))],
            })),
            body: Box::new(inner),
        });

        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&node);

        assert!(ctx.found_sup_shape);
        assert_eq!(ctx.specs.len(), 1);
        assert_eq!(ctx.completeness, Completeness::Complete);

        let spec = &ctx.specs[0];
        // `Id` resolved through the first binding of the multi-var let.
        assert_eq!(
            spec.id,
            Resolved::Known(Term::Atom(Atom::known("worker_x")))
        );
        // `Other` resolved through the second binding of the multi-var let.
        assert_eq!(spec.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
        // The rest of the tuple resolved (proving `ChildSpecs` reached the
        // list and every field folded).
        assert_eq!(spec.restart, Resolved::Known(RestartType::Permanent));
        assert_eq!(spec.child_type, Resolved::Known(ChildType::Worker));
    }

    #[test]
    fn multi_var_let_arity_mismatch_keeps_safe_fallback() {
        // A multi-var `let` whose c_values arg has the WRONG arity must not
        // bind anything -- the child-list var stays unresolved and the
        // extraction is Partial (safe fallback, no fabricated binding).
        //   let <A, ChildSpecs> = <one_value_only>
        //   in {ok, {#{}, ChildSpecs}}
        let a_var = cerl_var("A");
        let child_specs_var = cerl_var("ChildSpecs");

        let node = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![a_var, child_specs_var.clone()],
            // Arity 1 arg for a 2-var let -- mismatch.
            arg: Box::new(Cerl::Values(CValues {
                anno: Vec::new(),
                es: vec![lit_term(Term::Nil)],
            })),
            body: Box::new(cerl_supervisor_return(child_specs_var)),
        });

        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&node);

        // The supervisor shape is still recognised (the inner tuple's second
        // element is a Var, which is list-shaped), but `ChildSpecs` never
        // resolves, so the child list cannot be walked: Partial, no specs.
        assert!(ctx.found_sup_shape);
        assert!(ctx.specs.is_empty());
        assert_eq!(
            ctx.completeness,
            Completeness::Partial("non-literal child list (helper call or variable)")
        );
    }

    #[test]
    fn extract_one_spec_var_with_empty_env_returns_none() {
        // Without an env binding, the head Var is unresolvable -- the function
        // returns None and the caller marks Partial. This is the
        // pre-env-threading behaviour; it must still hold for unresolvable
        // vars.
        let head = cerl_var("Unbound");
        let env: Env = HashMap::new();
        let ctx = ExtractCtx::default();
        assert!(ctx.extract_one_spec_from_cerl(&head, &env).is_none());
    }

    fn start_tuple() -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("w")),
            Term::Atom(Atom::known("start_link")),
            Term::Nil,
        ])
    }

    fn partial_map(base: Cerl, es: Vec<Cerl>) -> ChildSpec {
        let env: Env = HashMap::new();
        ExtractCtx::default()
            .extract_partial_map_cerl(&base, &es, &env)
            .expect("map projects")
    }

    fn empty_map_base() -> Cerl {
        lit_term(Term::Map(Vec::new()))
    }

    #[test]
    fn closed_partial_map_applies_otp_defaults() {
        let spec = partial_map(
            empty_map_base(),
            vec![
                map_pair(lit_atom("id"), lit_atom("w")),
                map_pair(lit_atom("start"), lit_term(start_tuple())),
            ],
        );
        assert_eq!(spec.restart, Resolved::Known(RestartType::Permanent));
        assert_eq!(spec.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
        assert_eq!(spec.significant, Resolved::Known(false));
    }

    #[test]
    fn partial_map_update_does_not_default_absent_keys() {
        // `Base#{id => w}`: the base may already carry restart and the rest.
        let spec = partial_map(
            cerl_var("Base"),
            vec![map_pair(lit_atom("id"), lit_atom("w"))],
        );
        assert_eq!(spec.id, Resolved::Known(Term::Atom(Atom::known("w"))));
        assert_eq!(spec.restart, Resolved::Unknown);
        assert_eq!(spec.child_type, Resolved::Unknown);
        assert_eq!(spec.shutdown, Resolved::Unknown);
        assert_eq!(spec.significant, Resolved::Unknown);
    }

    #[test]
    fn partial_map_dynamic_key_makes_every_field_unknown() {
        // `#{id => w, Key => V}`: Key may name any field, even `id`.
        let spec = partial_map(
            empty_map_base(),
            vec![
                map_pair(lit_atom("id"), lit_atom("w")),
                map_pair(cerl_var("Key"), cerl_var("V")),
            ],
        );
        assert_eq!(spec.id, Resolved::Unknown);
        assert_eq!(spec.restart, Resolved::Unknown);
        assert_eq!(spec.shutdown, Resolved::Unknown);
    }

    #[test]
    fn unknown_type_leaves_default_shutdown_unknown() {
        let spec = partial_map(
            empty_map_base(),
            vec![map_pair(lit_atom("type"), cerl_var("Dyn"))],
        );
        assert_eq!(spec.child_type, Resolved::Unknown);
        assert_eq!(spec.shutdown, Resolved::Unknown);
    }

    #[test]
    fn unsupported_multi_var_let_masks_outer_bindings() {
        // let <Specs> = [#{...}] in
        //   let <Specs, Other> = <not a c_values> in {ok, {#{}, Specs}}
        // The inner let rebinds `Specs` to something unknown, so the outer
        // child list must not be read through it.
        let child = Term::Map(vec![(
            Term::Atom(Atom::known("id")),
            Term::Atom(Atom::known("w")),
        )]);
        let inner = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![cerl_var("Specs"), cerl_var("Other")],
            arg: Box::new(lit_atom("opaque")),
            body: Box::new(cerl_supervisor_return(cerl_var("Specs"))),
        });
        let node = Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![cerl_var("Specs")],
            arg: Box::new(lit_term(proper_term_list(vec![child]))),
            body: Box::new(inner),
        });
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&node);
        assert!(ctx.specs.is_empty());
        assert!(matches!(ctx.completeness, Completeness::Partial(_)));
    }

    fn map_pair_op(op: &str, key: Cerl, val: Cerl) -> Cerl {
        Cerl::MapPair(CMapPair {
            anno: Vec::new(),
            op: Box::new(lit_atom(op)),
            key: Box::new(key),
            val: Box::new(val),
        })
    }

    /// Run `body` on a helper thread so a regression that loops forever
    /// fails the test instead of hanging the suite.
    fn within_timeout<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(body());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("child list extraction did not finish")
    }

    fn child_map(id: &str) -> Term {
        Term::Map(vec![(
            Term::Atom(Atom::known("id")),
            Term::Atom(Atom::known(id)),
        )])
    }

    fn let_one(name: &str, arg: Cerl, body: Cerl) -> Cerl {
        Cerl::Let(CLet {
            anno: Vec::new(),
            vars: vec![cerl_var(name)],
            arg: Box::new(arg),
            body: Box::new(body),
        })
    }

    #[test]
    fn alias_bound_before_a_rebinding_keeps_its_old_value() {
        // let L = [old] in let Alias = L in let L = [new | Alias] in {ok, {#{}, L}}
        // Both children are present, and the walk terminates.
        let specs = within_timeout(|| {
            let new_head = lit_term(child_map("new"));
            let cons = Cerl::Cons(CCons {
                anno: Vec::new(),
                hd: Box::new(new_head),
                tl: Box::new(cerl_var("Alias")),
            });
            let node = let_one(
                "L",
                lit_term(proper_term_list(vec![child_map("old")])),
                let_one(
                    "Alias",
                    cerl_var("L"),
                    let_one("L", cons, cerl_supervisor_return(cerl_var("L"))),
                ),
            );
            let mut ctx = ExtractCtx::default();
            ctx.analyse_body(&node);
            (ctx.specs.len(), ctx.completeness)
        });
        assert_eq!(specs, (2, Completeness::Complete));
    }

    #[test]
    fn self_referential_child_list_is_partial_not_a_hang() {
        // let L = [new | L] in {ok, {#{}, L}}: the tail names an unbound L.
        let (specs, completeness) = within_timeout(|| {
            let cons = Cerl::Cons(CCons {
                anno: Vec::new(),
                hd: Box::new(lit_term(child_map("new"))),
                tl: Box::new(cerl_var("L")),
            });
            let node = let_one("L", cons, cerl_supervisor_return(cerl_var("L")));
            let mut ctx = ExtractCtx::default();
            ctx.analyse_body(&node);
            (ctx.specs.len(), ctx.completeness)
        });
        assert_eq!(specs, 1);
        assert!(matches!(completeness, Completeness::Partial(_)));
    }

    #[test]
    fn exact_pair_on_an_absent_key_yields_no_child() {
        // `#{}#{shutdown := I, id => ghost}` raises badkey on `shutdown`.
        let env: Env = HashMap::new();
        let base = empty_map_base();
        let ctx = ExtractCtx::default();
        let missing = [
            map_pair_op("exact", lit_atom("shutdown"), cerl_var("I")),
            map_pair_op("assoc", lit_atom("id"), lit_atom("ghost")),
        ];
        assert!(
            ctx.extract_partial_map_cerl(&base, &missing, &env)
                .is_none()
        );

        // After an assoc of the same key the exact update is fine.
        let present = [
            map_pair_op("assoc", lit_atom("shutdown"), lit_term(Term::Integer(1))),
            map_pair_op("exact", lit_atom("shutdown"), cerl_var("I")),
        ];
        assert!(
            ctx.extract_partial_map_cerl(&base, &present, &env)
                .is_some()
        );

        // Over an unknown base the key may exist.
        let var_base = cerl_var("Base");
        assert!(
            ctx.extract_partial_map_cerl(&var_base, &missing, &env)
                .is_some()
        );

        // Non-atom literal key: `#{1 => a, 1 := b}` must NOT be falsely rejected.
        let non_atom_present = [
            map_pair_op("assoc", lit_term(Term::Integer(1)), lit_atom("a")),
            map_pair_op("exact", lit_term(Term::Integer(1)), lit_atom("b")),
            map_pair_op("assoc", lit_atom("id"), lit_atom("w")),
        ];
        assert!(
            ctx.extract_partial_map_cerl(&base, &non_atom_present, &env)
                .is_some(),
            "#{{1 => a, 1 := b}} must not be falsely rejected"
        );
    }

    #[test]
    fn case_clause_patterns_shadow_outer_env_bindings() {
        // Outer `let L = [outer] in case Arg of L -> {ok, {#{}, L}} end`
        // Inside the clause, `L` is rebound by the clause pattern (not `[outer]`),
        // so the child list is unknown (Partial) rather than resolving to `[outer]`.
        let outer_list = lit_term(proper_term_list(vec![child_map("outer")]));
        let clause = Cerl::Clause(CClause {
            anno: Vec::new(),
            pats: vec![Cerl::Alias(crate::core_erlang::CAlias {
                anno: Vec::new(),
                var: Box::new(cerl_var("L")),
                pat: Box::new(cerl_var("_Pat")),
            })],
            guard: Box::new(lit_atom("true")),
            body: Box::new(cerl_supervisor_return(cerl_var("L"))),
        });
        let case_expr = Cerl::Case(CCase {
            anno: Vec::new(),
            arg: Box::new(cerl_var("Arg")),
            clauses: vec![clause],
        });
        let root = let_one("L", outer_list, case_expr);
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&root);
        assert!(
            ctx.specs.is_empty(),
            "shadowed clause variable must not resolve to outer let binding, got {:?}",
            ctx.specs
        );
    }

    fn clause_with(body: Cerl) -> Cerl {
        Cerl::Clause(CClause {
            anno: Vec::new(),
            pats: vec![],
            guard: Box::new(lit_atom("true")),
            body: Box::new(body),
        })
    }

    #[test]
    fn case_with_one_non_matching_branch_is_partial() {
        // Branch 1 returns the supervisor shape; branch 2 returns
        // `{error, Reason}`. The published contract classifies a
        // non-matching branch as partial.
        let case_expr = Cerl::Case(CCase {
            anno: Vec::new(),
            arg: Box::new(cerl_var("Arg")),
            clauses: vec![
                clause_with(literal_supervisor_return(Term::Nil)),
                clause_with(lit_term(Term::Tuple(vec![
                    Term::Atom(Atom::known("error")),
                    Term::Atom(Atom::known("reason")),
                ]))),
            ],
        });
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&case_expr);

        assert!(ctx.found_sup_shape);
        assert_eq!(
            ctx.completeness,
            Completeness::Partial("branch does not match the supervisor return shape")
        );
    }

    #[test]
    fn case_with_only_matching_branches_stays_complete() {
        let case_expr = Cerl::Case(CCase {
            anno: Vec::new(),
            arg: Box::new(cerl_var("Arg")),
            clauses: vec![
                clause_with(literal_supervisor_return(Term::Nil)),
                clause_with(literal_supervisor_return(proper_term_list(vec![
                    child_map("a"),
                ]))),
            ],
        });
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&case_expr);

        assert!(ctx.found_sup_shape);
        assert_eq!(ctx.completeness, Completeness::Complete);
        assert_eq!(ctx.specs.len(), 1);
    }

    #[test]
    fn gen_server_shape_branch_keeps_result_none() {
        // A case whose branches all return non-supervisor shapes finds
        // no supervisor at all: extract_child_specs returns None even
        // though completeness recorded partial branches.
        let case_expr = Cerl::Case(CCase {
            anno: Vec::new(),
            arg: Box::new(cerl_var("Arg")),
            clauses: vec![
                clause_with(lit_term(Term::Tuple(vec![
                    Term::Atom(Atom::known("ok")),
                    Term::Atom(Atom::known("state")),
                ]))),
                clause_with(lit_term(Term::Tuple(vec![
                    Term::Atom(Atom::known("error")),
                    Term::Atom(Atom::known("reason")),
                ]))),
            ],
        });
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&case_expr);

        assert!(!ctx.found_sup_shape);
        assert!(ctx.specs.is_empty());
    }

    #[test]
    fn bound_return_variable_is_analysed() {
        // `R = case Arg of Clauses end, R`: the return is a bare
        // variable bound to the case node, so the extractor must
        // analyse the shape the variable names.
        let case_node = Cerl::Case(CCase {
            anno: Vec::new(),
            arg: Box::new(cerl_var("Arg")),
            clauses: vec![clause_with(literal_supervisor_return(proper_term_list(
                vec![child_map("worker")],
            )))],
        });
        let body = let_one("R", case_node, cerl_var("R"));
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&body);

        assert!(ctx.found_sup_shape, "the bound return must be analysed");
        assert_eq!(ctx.specs.len(), 1);
        assert_eq!(ctx.completeness, Completeness::Complete);
    }

    #[test]
    fn binding_resolves_in_its_defining_scope() {
        // let X = #{id => old} in let L = [X] in let X = #{id => new} in
        // {ok, {#{}, L}}. L's binding captured X's value where L was
        // bound, so the child keeps `old`, not the later rebinding.
        let aliased_list = Cerl::Cons(CCons {
            anno: Vec::new(),
            hd: Box::new(cerl_var("X")),
            tl: Box::new(lit_term(Term::Nil)),
        });
        let root = let_one(
            "X",
            lit_term(child_map("old")),
            let_one(
                "L",
                aliased_list,
                let_one(
                    "X",
                    lit_term(child_map("new")),
                    cerl_supervisor_return(cerl_var("L")),
                ),
            ),
        );
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&root);

        assert_eq!(ctx.specs.len(), 1);
        // child_map("old") is #{id => old}, so the spec's id is the atom.
        assert_eq!(
            ctx.specs[0].id,
            Resolved::Known(Term::Atom(Atom::known("old"))),
            "the child list must resolve X where L was bound"
        );
        assert_eq!(ctx.completeness, Completeness::Complete);
    }

    #[test]
    fn returned_case_binding_resolves_in_its_defining_scope() {
        // let X = old in
        //   let R = case A of P -> {ok, {#{}, [X]}} end in
        //     let X = new in R
        // R's binding captured X where R was bound, so the case clause
        // body keeps the value X had there and the child stays `old`.
        let case_node = Cerl::Case(CCase {
            anno: Vec::new(),
            arg: Box::new(cerl_var("A")),
            clauses: vec![Cerl::Clause(CClause {
                anno: Vec::new(),
                pats: vec![cerl_var("P")],
                guard: Box::new(lit_atom("true")),
                body: Box::new(cerl_supervisor_return(Cerl::Cons(CCons {
                    anno: Vec::new(),
                    hd: Box::new(cerl_var("X")),
                    tl: Box::new(lit_term(Term::Nil)),
                }))),
            })],
        });
        let root = let_one(
            "X",
            lit_term(child_map("old")),
            let_one(
                "R",
                case_node,
                let_one("X", lit_term(child_map("new")), cerl_var("R")),
            ),
        );
        let mut ctx = ExtractCtx::default();
        ctx.analyse_body(&root);

        assert_eq!(ctx.specs.len(), 1);
        assert_eq!(
            ctx.specs[0].id,
            Resolved::Known(Term::Atom(Atom::known("old"))),
            "the case clause body must resolve X where R was bound"
        );
        assert_eq!(ctx.completeness, Completeness::Complete);
    }
}
