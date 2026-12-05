//! Lower a whole module's [`SpecDb`] into the lattice.
//!
//! Two passes:
//!
//! 1. Register every `-type` / `-opaque` body into the ctx body table
//!    (via [`TypeCtx::define_body`] / [`TypeCtx::define_opaque_body`]) so
//!    `user_type` / `opaque` references resolve. The body of `Foo(A, B)`
//!    is lowered with `A`, `B` bound to `Param(0)`, `Param(1)`.
//! 2. Lower each `-spec` / `-callback` to a [`LoweredSpec`]: one
//!    [`LoweredClause`] per `;`-separated clause, each carrying the
//!    lowered argument types and return type. A `when V :: Bound`
//!    constraint declares the type of `V`; the bound is lowered and
//!    substituted into the args / return so the constrained structure
//!    survives. Variables that are genuinely polymorphic -- a free element
//!    variable inside a bound (`T` in `A :: [T]`) or a constraint variable
//!    bound to the top type (`A :: term()`) -- stay `Param`s, so declared
//!    parametric polymorphism (`lists:map` => `(fun((A)->B), [A]) -> [B]`)
//!    is preserved rather than flattened to `any()`.
//!
//! Local type references inside a body / spec resolve against the
//! enclosing module: an unrecognised local `Call` lowers to a
//! `user_type` -- or `opaque`, if the referenced declaration is
//! `-opaque` -- over the module's own `TypeRef`, not to `any()`.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{ParamId, Type, TypeCtx};
use erly_symbols::{Atom, FunctionRef, TypeRef};
use erly_syntax::erl_ast::{
    FunctionType, FunctionTypeShape, MapTypeEntry, TypeConstraint, TypeExpr,
};
use erly_syntax::spec::{SpecDb, TypeDeclKind};

use crate::spec_lower::lower::{LocalScope, is_builtin_type, lower_type_expr_in};
use crate::spec_lower::scope::TypeParamScope;

/// A lowered `-spec` / `-callback`: one [`LoweredClause`] per
/// `;`-separated clause. Keeping the clauses structured (rather than
/// collapsing to a single `function()` type) preserves per-clause
/// argument and return shapes for signature comparison and checking.
#[derive(Debug, Clone, PartialEq)]
pub struct LoweredSpec {
    /// One entry per `;`-separated clause.
    pub clauses: Vec<LoweredClause>,
}

/// One clause of a lowered spec: argument types plus a return type.
#[derive(Debug, Clone, PartialEq)]
pub struct LoweredClause {
    /// Lowered argument types, in order.
    pub args: Vec<Type>,
    /// Lowered return type.
    pub ret: Type,
}

/// The result of lowering a whole [`SpecDb`]: per-`FunctionRef` lowered
/// specs and callbacks, plus the lowered local `-type` / `-opaque`
/// bodies. The bodies are registered into the caller's [`TypeCtx`] as a
/// side effect of [`lower_spec_db`] (the ctx body table owns them for
/// resolution); they are *also* surfaced in [`LoweredSpecs::type_bodies`]
/// for a caller that re-emits the lowered types into a *different* ctx.
#[derive(Debug, Clone, PartialEq)]
pub struct LoweredSpecs {
    /// Lowered `-spec` declarations, keyed by the function they specify.
    pub specs: BTreeMap<FunctionRef, LoweredSpec>,
    /// Lowered `-callback` declarations, keyed by the callback function.
    pub callbacks: BTreeMap<FunctionRef, LoweredSpec>,
    /// Lowered local `-type` / `-opaque` bodies, in `TypeRef` key order
    /// (the source [`SpecDb`] stores declarations in a keyed map, so
    /// this is not source declaration order).
    ///
    /// A caller that lowers and uses types in the same ctx can ignore
    /// this: the lattice resolves references through the ctx body table
    /// that [`lower_spec_db`] populates. The vec is for a caller that
    /// lowers types in one ctx and re-emits them into another: re-emit
    /// each transparent body as a `define_body` registration, and skip
    /// opaque bodies (they stay nominal outside their defining module).
    pub type_bodies: Vec<LoweredTypeBody>,
}

/// A single lowered local type body: its [`TypeRef`], type-parameter
/// arity, the lowered body [`Type`], and whether it was declared
/// `-opaque` (a re-emitting caller skips opaque bodies, since they
/// stay nominal outside their defining module).
#[derive(Debug, Clone, PartialEq)]
pub struct LoweredTypeBody {
    /// The declared type's identity (`module:name/arity`).
    pub type_ref: TypeRef,
    /// Type-parameter arity (the number of `Param`s the body is over).
    pub arity: usize,
    /// The original parameter names, in declaration order (`Param(i)` maps to
    /// `param_names[i]`; a duplicate formal aliases its first
    /// occurrence's `Param`, so the repeated position itself is a
    /// hole). Callers re-emitting type bodies into a new
    /// `TypeCtx` (e.g. the stdlib generator) need the original names to
    /// preserve human-readable parameter identifiers.
    pub param_names: Vec<Atom>,
    /// The lowered body, parameterised by `Param(0..arity)`.
    pub body: Type,
    /// `true` if declared `-opaque` (nominal outside its module).
    pub opaque: bool,
}

/// Lower a whole module's spec database.
///
/// Registers every `-type` / `-opaque` body into `ctx` (so `user_type` /
/// `opaque` references resolve, including recursive and mutually-
/// recursive ones -- the lattice's expand limits keep resolution
/// terminating), then lowers each `-spec` / `-callback` to a
/// [`LoweredSpec`]. Returns the per-`FunctionRef` lowered specs and
/// callbacks.
pub fn lower_spec_db(ctx: &TypeCtx, specs: &SpecDb) -> LoweredSpecs {
    // Local resolution context: which module local names belong to, and
    // which local declarations are `-opaque` (so a reference to one
    // lowers to an `opaque` atom rather than a `user_type`).
    //
    // Predefined-builtin marker declarations (e.g. `-type atom() :: atom().`)
    // are self-referential documentation stubs, NOT real redefinitions. OTP's
    // `erlang.erl` (preloaded) declares every predefined builtin type as a
    // marker so tooling can attach docs and attributes to them. Treating them
    // as local user-types would make every `atom()` reference inside the module
    // resolve to the stub instead of the lattice builtin, producing
    // `user_type(erlang:atom/0, [])` nominal tokens where concrete lattice
    // types are required. Markers are excluded from the declaration index so
    // `lower_local_call` falls through to `lower_builtin` -> the lattice
    // builtin.
    let mut local = LocalScope::new(specs.module.clone());
    for (type_ref, decl) in &specs.types {
        // The key arity and the parameter vector are one declaration
        // extent: a hand-assembled entry where they disagree would be
        // indexed here under the key's arity while its body registers
        // under the parameter count, so references resolve at an arity
        // the body table does not honour. Skip the split extent.
        if usize::from(type_ref.arity()) != decl.params.len() {
            continue;
        }
        if !is_predefined_builtin_marker(type_ref, decl) {
            local.declare(type_ref, decl.kind == TypeDeclKind::Opaque);
        }
    }

    // Pass 1: register every -type / -opaque body. The body table is
    // keyed by TypeRef + arity, so forward and recursive references
    // declared anywhere in the module resolve once all bodies are in.
    // Predefined-builtin markers are skipped: they have no body to register
    // (the builtin is intrinsic to the lattice; registering the self-ref
    // body would cause infinite expansion at resolution time).
    let mut type_bodies = Vec::with_capacity(specs.types.len());
    for (type_ref, decl) in &specs.types {
        // A hand-assembled database can carry declarations keyed to a
        // foreign module. The local index rejects them
        // ([`LocalScope::declare`]), so lowering and publishing their
        // bodies here — replacing bodies under the same key in the
        // caller's ctx — would let one module's database overwrite
        // another module's declaration authority. Index, lower, and
        // publish the same module-owned set, with the key arity
        // agreeing with the parameter count (the split extent is
        // skipped above, and again here, so a body can never register
        // under one arity while its declaration indexes under
        // another). Markers are skipped too: they have no body to
        // register (the builtin is intrinsic to the lattice;
        // registering the self-ref body would cause infinite expansion
        // at resolution time).
        if type_ref.module() != &specs.module
            || usize::from(type_ref.arity()) != decl.params.len()
            || is_predefined_builtin_marker(type_ref, decl)
        {
            continue;
        }
        let mut scope = TypeParamScope::new();
        let mut param_names: Vec<Atom> = Vec::with_capacity(decl.params.len());
        // Bind by declaration position so `Param(i)` always means the
        // `i`-th formal and use-site substitution by applied positional
        // index stays truthful. A duplicate formal (malformed but
        // accepted; `erl_lint` warns) reuses its first binding, so one
        // variable written at several positions resolves to one id and
        // later distinct formals keep their own positions.
        for (position, param) in decl.params.iter().enumerate() {
            scope.bind_at(param, ParamId(position as u32));
            param_names.push(param.clone());
        }
        let body = lower_type_expr_in(ctx, &decl.body, &scope, &local);
        let arity = decl.params.len();
        let opaque = match decl.kind {
            // `-nominal` (OTP 28+) shares `-type`'s transparency for
            // lowering: it resolves to its body. The nominal name-
            // equality nuance is not yet modelled in the lattice;
            // treating it as a transparent alias is the OTP-faithful
            // lowering until the lattice grows nominal identity.
            TypeDeclKind::Type | TypeDeclKind::Nominal => {
                ctx.define_body(type_ref, arity, body);
                false
            }
            TypeDeclKind::Opaque => {
                ctx.define_opaque_body(type_ref, arity, body);
                true
            }
        };
        type_bodies.push(LoweredTypeBody {
            type_ref: type_ref.clone(),
            arity,
            param_names,
            body,
            opaque,
        });
    }

    // Pass 2: lower each -spec / -callback.
    let mut specs_out = BTreeMap::new();
    for (fref, spec) in &specs.specs {
        specs_out.insert(fref.clone(), lower_clauses(ctx, &spec.clauses, &local));
    }
    let mut callbacks_out = BTreeMap::new();
    for (fref, callback) in &specs.callbacks {
        callbacks_out.insert(fref.clone(), lower_clauses(ctx, &callback.clauses, &local));
    }

    LoweredSpecs {
        specs: specs_out,
        callbacks: callbacks_out,
        type_bodies,
    }
}

/// Return `true` when `decl` is a predefined-builtin marker: a documentation
/// stub that OTP's `erlang.erl` uses to attach attributes to predefined
/// built-in types. The canonical form is:
///
/// ```erlang
/// -type atom() :: atom().
/// -type tuple() :: tuple().
/// -type nonempty_maybe_improper_list(ContentType, TerminationType) ::
///     nonempty_maybe_improper_list(ContentType, TerminationType).
/// ```
///
/// A declaration is a marker when **all** conditions hold:
///
/// 0. It is not `-opaque`: an opaque self-reference outside `erlang`
///    keeps its nominal identity (transparent only inside its own
///    module), so eliding it as a transparent builtin would silently
///    widen it everywhere.
/// 1. `name/arity` is a recognised built-in type (same set as
///    `lower_builtin` in `lower.rs`; see `is_builtin_type`).
/// 2. The body is a bare self-reference: a `Call` with no module qualifier,
///    the same name as the declaration, and arguments that are exactly the
///    declaration's positional `Var` params in order.
///
/// A non-built-in type with a self-referential body is a degenerate
/// user-defined type and is left as-is; the recursive-type path handles
/// it.
fn is_predefined_builtin_marker(type_ref: &TypeRef, decl: &erly_syntax::spec::TypeDecl) -> bool {
    let name = type_ref.name().as_str();
    let arity = decl.params.len();

    // Condition 0: an -opaque self-reference is not a transparent marker.
    if decl.kind == TypeDeclKind::Opaque {
        return false;
    }

    // Condition 1: must be a recognised built-in name/arity.
    if !is_builtin_type(name, arity) {
        return false;
    }

    // Condition 2: body must be a bare self-reference.
    // The body is `Call { module: None, name == decl name, args: [Var(P0), Var(P1), ...] }`
    // where each arg is the corresponding declared parameter variable.
    match &decl.body {
        TypeExpr::Call {
            module,
            name: call_name,
            args,
            ..
        } => {
            // No module qualifier, same name, same arity.
            if module.is_some() || call_name.as_str() != name || args.len() != arity {
                return false;
            }
            // Each argument must be `Var` with the corresponding param name.
            args.iter().zip(decl.params.iter()).all(|(arg, param)| {
                matches!(arg, TypeExpr::Var { name: var_name, .. } if var_name.as_str() == param.as_str())
            })
        }
        _ => false,
    }
}

/// Lower the `;`-separated clauses of a `-spec` / `-callback`.
fn lower_clauses(ctx: &TypeCtx, clauses: &[FunctionType], local: &LocalScope) -> LoweredSpec {
    let clauses = clauses
        .iter()
        .map(|clause| lower_clause(ctx, clause, local))
        .collect();
    LoweredSpec { clauses }
}

/// Lower one `-spec` clause, applying any `when` constraint bounds.
///
/// A `when V :: B` constraint declares that the type of `V` is `B`; the
/// bound is part of the signature, not just a name binding. Lowering
/// proceeds in four steps:
///
/// 1. Bind every constraint variable name to a `ParamId`, and pre-bind
///    every free type variable appearing inside a constraint bound (so a
///    bound like `[T]` lowers `T` to a fresh `Param` rather than `any()`,
///    and so a bound can reference a variable another constraint binds).
/// 2. Lower each constraint bound `B` against that scope, recording
///    `map[ParamId(V)] = lowered(B)` -- UNLESS `B` is the top type
///    (`term()` / `any()`), in which case `V` is a genuine
///    universally-quantified type variable, not an alias for a concrete
///    type, so it is left out of `map` and stays a `Param`.
/// 3. Lower the clause's args / return against the same scope (constrained
///    variables resolve to their `Param`s).
/// 4. Substitute the constraint bounds into the args / return, applied to
///    a fixpoint so constraint chains (`A :: [B], B :: integer()`) fully
///    resolve.
///
/// This preserves declared parametric polymorphism. A free variable
/// inside a bound (`T` in `A :: [T], B :: [T]`), a top-bound constraint
/// variable (`A`/`B` in `lists:map`'s `A :: term(), B :: term()`), and a
/// bare variable in the args / return with no `when` constraint at all
/// (`T`/`X` in `lists:zf`'s `(fun((T) -> ... | {'true', X}), [T]) ->
/// [(T | X)]`) all stay `Param`s. So `lists:map/2` lowers to
/// `(fun((A) -> B), [A]) -> [B]`, `reverse/1` to `([T]) -> [T]`, and
/// constraint-free polymorphic specs like `zf` keep their declared
/// linkage rather than collapsing to the lossy all-`any()` form.
fn lower_clause(ctx: &TypeCtx, clause: &FunctionType, local: &LocalScope) -> LoweredClause {
    // Only a canonical `is_subtype(V, B)` pair is a subtype bound;
    // anything else is not narrowed positionally (see
    // [`is_subtype_constraint`]).
    let constraints: Vec<&TypeConstraint> = clause
        .constraints
        .iter()
        .filter(|c| is_subtype_constraint(c))
        .collect();

    // Pass 1a: bind each constrained variable name to a ParamId.
    let mut scope = TypeParamScope::new();
    for constraint in &constraints {
        if let Some(name) = constraint_var_name(constraint) {
            scope.bind(name);
        }
    }
    // Pass 1b: pre-bind free vars appearing inside constraint bounds (the
    // lowerer maps an unbound var to `any()`; a bound's free vars must
    // become fresh Params so structure like `[T]` survives).
    for constraint in &constraints {
        if let Some(bound) = constraint_bound(constraint) {
            bind_free_vars(bound, &mut scope);
        }
    }
    // Pass 1c: bind free vars that appear in the args / return without a
    // `when` constraint. OTP allows constraint-free polymorphic specs like
    // `-spec zf(fun((T) -> boolean() | {'true', X}), [T]) -> [(T | X)].`;
    // `T` and `X` are universally-quantified type variables linking the
    // function parameter / list element / result positions. Without this
    // pass they would lower to `any()` and the parametric linkage would
    // be lost. Already-bound names from passes 1a/1b are left alone.
    for arg in &clause.args {
        bind_free_vars(arg, &mut scope);
    }
    bind_free_vars(&clause.result, &mut scope);

    // Pass 2: lower each bound and record the param -> bound mapping.
    // Constraint variables whose dependency chains never stabilise
    // (a bound cycle like `A :: [B], B :: [A]`) are broken the way
    // OTP's contract solver breaks them: `remove_cycles/1` deletes the
    // closing edges and `remove_use/2` rewrites the cyclic variable
    // uses inside bounds to `'_'` (`dialyzer_contracts.erl:720-790`).
    // The DREAM equivalent widens every unstable variable's `Param`
    // to `any()` inside each lowered bound, so the *outer constructor*
    // of a bound survives (`DeepList :: [term() | DeepList]` keeps
    // `[any()]` instead of collapsing to a bare `Param`) and the
    // substitution map stays acyclic. A bound whose every cyclic use
    // carried the whole shape (`A :: B, B :: A`) then widens to the
    // top type and the variable stays a polymorphic `Param` via the
    // existing top-bound check below.
    let unstable = unstable_constraint_vars(&clause.constraints);
    let unstable_to_any: HashMap<ParamId, Type> = unstable
        .iter()
        .filter_map(|name| scope.lookup(name).map(|id| (id, ctx.any())))
        .collect();
    let mut map: HashMap<ParamId, Type> = HashMap::new();
    for constraint in &constraints {
        if let (Some(name), Some(bound)) = (
            constraint_var_name(constraint),
            constraint_bound(constraint),
        ) && let Some(id) = scope.lookup(name)
        {
            let bound_ty = lower_type_expr_in(ctx, bound, &scope, local);
            let bound_ty = if unstable.contains(name) {
                crate::substitute_params(ctx, bound_ty, &unstable_to_any)
            } else {
                bound_ty
            };
            // A constraint var bound to the top type (`X :: term()` /
            // `X :: any()`) is a genuine universally-quantified type
            // variable, not an alias for a concrete type. Keep it as its
            // `Param` -- do not substitute it away -- so declared parametric
            // polymorphism survives: `lists:map(Fun, List1) -> List2 when
            // Fun :: fun((A) -> B), List1 :: [A], List2 :: [B], A :: term(),
            // B :: term()` lowers to `(fun((A) -> B), [A]) -> [B]` with `A`,
            // `B` linking domain/element/result, not the lossy
            // `(fun((any()) -> any()), [any()]) -> [any()]`. Substituting a
            // non-top bound (`X :: integer()`) still happens: there the var
            // *is* an alias for that concrete type. (Intersecting with the
            // top type is the identity operation, so skipping top bounds is
            // consistent with the narrowing below.)
            if bound_ty == ctx.any() {
                continue;
            }
            // OTP admits several bounds for the same variable in one clause
            // (`erl_parse.yrl` constraint lists; `dialyzer_contracts`
            // intersects them by name), so a second bound narrows the
            // first instead of replacing it.
            let narrowed = match map.get(&id) {
                Some(prev) => crate::ops::inf(ctx, *prev, bound_ty),
                None => bound_ty,
            };
            map.insert(id, narrowed);
        }
    }

    // Pass 3: lower args / return against the complete scope.
    let args: Vec<Type> = clause
        .args
        .iter()
        .map(|a| lower_type_expr_in(ctx, a, &scope, local))
        .collect();
    let ret = lower_type_expr_in(ctx, &clause.result, &scope, local);

    if map.is_empty() {
        return LoweredClause { args, ret };
    }

    // Pass 4: substitute bounds into args / return to a fixpoint. A single
    // `substitute_params` does one simultaneous replacement; chains
    // (`A :: [B], B :: integer()`) need iteration. Bounded by the number of
    // constraints to avoid spinning on a pathological cycle.
    let max_iters = constraints.len() + 1;
    let args = args
        .into_iter()
        .map(|a| substitute_to_fixpoint(ctx, a, &map, max_iters))
        .collect();
    let ret = substitute_to_fixpoint(ctx, ret, &map, max_iters);
    LoweredClause { args, ret }
}

/// Apply `substitute_params` repeatedly until the type stops changing or
/// `max_iters` is reached. One pass does a single simultaneous
/// substitution; constraint chains need to re-apply until the result is
/// stable.
fn substitute_to_fixpoint(
    ctx: &TypeCtx,
    mut t: Type,
    map: &HashMap<ParamId, Type>,
    max_iters: usize,
) -> Type {
    for _ in 0..max_iters {
        let next = crate::substitute_params(ctx, t, map);
        if next == t {
            break;
        }
        t = next;
    }
    t
}

/// The variable name on the LHS of a `when` constraint
/// (`is_subtype(Var, Bound)` / `Var :: Bound`). The first argument is the
/// constrained variable.
fn constraint_var_name(constraint: &TypeConstraint) -> Option<&Atom> {
    match constraint.args.first() {
        Some(TypeExpr::Var { name, .. }) => Some(name),
        _ => None,
    }
}

/// The bound on the RHS of a `when` constraint (`V :: Bound` /
/// `is_subtype(V, Bound)`). The second argument is the bound type.
fn constraint_bound(constraint: &TypeConstraint) -> Option<&TypeExpr> {
    constraint.args.get(1)
}

/// Whether a `when` clause entry is a subtype bound in the canonical
/// shape: the guard name OTP normalises both written forms (`V :: B`
/// and `is_subtype(V, B)`) to (`erl_parse.yrl:185-189`), exactly two
/// arguments, the first a variable. Dialyzer rejects unsupported guard
/// names when solving contracts (`dialyzer_contracts.erl:635-650`);
/// anything else reaching this lowerer over the public typed API is
/// not applied as a positional bound — its variable simply stays a
/// polymorphic `Param`.
fn is_subtype_constraint(constraint: &TypeConstraint) -> bool {
    constraint.name.as_str() == "is_subtype"
        && constraint.args.len() == 2
        && matches!(constraint.args.first(), Some(TypeExpr::Var { .. }))
}

/// Collect every type-variable name appearing in `expr`, including
/// names nested inside composite shapes.
fn collect_var_names<'a>(expr: &'a TypeExpr, out: &mut Vec<&'a Atom>) {
    match expr {
        TypeExpr::Var { name, .. } => out.push(name),
        TypeExpr::Atom { .. }
        | TypeExpr::Integer { .. }
        | TypeExpr::Char { .. }
        | TypeExpr::BigInteger { .. } => {}
        TypeExpr::Range { low, high, .. } => {
            collect_var_names(low, out);
            collect_var_names(high, out);
        }
        TypeExpr::Binary {
            base_size, unit, ..
        } => {
            collect_var_names(base_size, out);
            collect_var_names(unit, out);
        }
        TypeExpr::Union { variants, .. }
        | TypeExpr::Tuple {
            elements: variants, ..
        } => {
            for v in variants {
                collect_var_names(v, out);
            }
        }
        TypeExpr::Annotated { body, .. } => collect_var_names(body, out),
        TypeExpr::Map { entries, .. }
        | TypeExpr::Record {
            field_overrides: entries,
            ..
        } => {
            for MapTypeEntry { key, value, .. } in entries {
                collect_var_names(key, out);
                collect_var_names(value, out);
            }
        }
        TypeExpr::List { element, .. } => collect_var_names(element, out),
        TypeExpr::Call { args, .. } => {
            for a in args {
                collect_var_names(a, out);
            }
        }
        TypeExpr::Fun { spec, .. } => match spec {
            FunctionTypeShape::Any => {}
            FunctionTypeShape::AnyArity { result } => collect_var_names(result, out),
            FunctionTypeShape::Fixed { args, result } => {
                for a in args {
                    collect_var_names(a, out);
                }
                collect_var_names(result, out);
            }
        },
    }
}

/// The constraint variables whose bound chains never stabilise: a
/// variable that can reach itself through the `is_subtype` bounds of
/// one clause (directly, or via another constraint's bound). Each of
/// these variables is kept in the substitution map, but its bound is
/// lowered first with every unstable `Param` widened to `any()` (see
/// `lower_clause` pass 2), so the map stays acyclic and the published
/// [`LoweredClause`] terminates; a bound whose whole shape is the
/// cyclic use widens to the top type and the variable stays a
/// polymorphic `Param` via the top-bound check. Acyclic chains
/// (`A :: [B], B :: integer()`) and variables that merely reference a
/// cycle (`C :: [A]` with `A` cyclic) keep their full bounds.
fn unstable_constraint_vars(constraints: &[TypeConstraint]) -> HashSet<Atom> {
    let mut edges: BTreeMap<&Atom, Vec<&Atom>> = BTreeMap::new();
    let mut names: Vec<&Atom> = Vec::new();
    for constraint in constraints {
        if !is_subtype_constraint(constraint) {
            continue;
        }
        let Some(name) = constraint_var_name(constraint) else {
            continue;
        };
        let Some(bound) = constraint_bound(constraint) else {
            continue;
        };
        let mut mentioned = Vec::new();
        collect_var_names(bound, &mut mentioned);
        // A variable may carry several bounds in one clause
        // (`A :: [A], A :: [B]`); every bound contributes dependency
        // edges, so an overwriting insert would drop a self-edge.
        edges.entry(name).or_default().extend(mentioned);
        names.push(name);
    }
    let mut unstable = HashSet::new();
    for start in &names {
        let mut frontier: Vec<&Atom> = vec![start];
        let mut seen: HashSet<&Atom> = HashSet::new();
        'walk: while let Some(v) = frontier.pop() {
            if !seen.insert(v) {
                continue;
            }
            if let Some(targets) = edges.get(v) {
                for t in targets {
                    if *t == *start {
                        unstable.insert((*start).clone());
                        break 'walk;
                    }
                    frontier.push(t);
                }
            }
        }
    }
    unstable
}

/// Bind every free type variable appearing in `expr` into `scope`. The
/// lowerer maps an unbound `Var` to `any()`; pre-binding ensures a
/// constraint bound's own type variables (e.g. `T` in `List1 :: [T]`)
/// lower to fresh `Param`s and stay polymorphic. Already-bound names are
/// left alone (`bind` reuses an existing id).
fn bind_free_vars(expr: &TypeExpr, scope: &mut TypeParamScope) {
    match expr {
        TypeExpr::Var { name, .. } => {
            if name.as_str() != "_" {
                scope.bind(name);
            }
        }
        TypeExpr::Atom { .. }
        | TypeExpr::Integer { .. }
        | TypeExpr::Char { .. }
        | TypeExpr::BigInteger { .. } => {}
        TypeExpr::Range { low, high, .. } => {
            bind_free_vars(low, scope);
            bind_free_vars(high, scope);
        }
        TypeExpr::Binary {
            base_size, unit, ..
        } => {
            bind_free_vars(base_size, scope);
            bind_free_vars(unit, scope);
        }
        TypeExpr::Union { variants, .. }
        | TypeExpr::Tuple {
            elements: variants, ..
        } => {
            for v in variants {
                bind_free_vars(v, scope);
            }
        }
        TypeExpr::Annotated { body, .. } => bind_free_vars(body, scope),
        TypeExpr::Map { entries, .. }
        | TypeExpr::Record {
            field_overrides: entries,
            ..
        } => {
            for MapTypeEntry { key, value, .. } in entries {
                bind_free_vars(key, scope);
                bind_free_vars(value, scope);
            }
        }
        TypeExpr::List { element, .. } => bind_free_vars(element, scope),
        TypeExpr::Call { args, .. } => {
            for a in args {
                bind_free_vars(a, scope);
            }
        }
        TypeExpr::Fun { spec, .. } => match spec {
            FunctionTypeShape::Any => {}
            FunctionTypeShape::AnyArity { result } => bind_free_vars(result, scope),
            FunctionTypeShape::Fixed { args, result } => {
                for a in args {
                    bind_free_vars(a, scope);
                }
                bind_free_vars(result, scope);
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{is_subtype, is_subtype_in};
    use erly_symbols::{Atom, ModuleRef};
    use erly_syntax::erl_ast::{
        Anno, Form, FunctionType, SpecTarget, TypeConstraint, TypeKind as AstTypeKind, TypeVar,
    };

    fn module() -> ModuleRef {
        ModuleRef::Erlang(Atom::known("m"))
    }

    fn builtin(name: &str) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: Atom::known(name),
            args: Vec::new(),
            anno: Anno::default(),
        }
    }

    fn local_call(name: &str, args: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: Atom::known(name),
            args,
            anno: Anno::default(),
        }
    }

    fn remote_call(module: &str, name: &str, args: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr::Call {
            module: Some(Atom::known(module)),
            name: Atom::known(name),
            args,
            anno: Anno::default(),
        }
    }

    fn atom_lit(value: &str) -> TypeExpr {
        TypeExpr::Atom {
            value: Atom::known(value),
            anno: Anno::default(),
        }
    }

    fn tuple(elements: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr::Tuple {
            elements,
            anno: Anno::default(),
        }
    }

    fn union(variants: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr::Union {
            variants,
            anno: Anno::default(),
        }
    }

    fn var(name: &str) -> TypeExpr {
        TypeExpr::Var {
            name: Atom::known(name),
            anno: Anno::default(),
        }
    }

    fn proper_list(element: TypeExpr) -> TypeExpr {
        TypeExpr::List {
            element: Box::new(element),
            list_kind: erly_syntax::erl_ast::ListKind::Proper,
            anno: Anno::default(),
        }
    }

    /// A single-clause spec with `when` constraints.
    fn spec_form_when(
        name: &str,
        args: Vec<TypeExpr>,
        ret: TypeExpr,
        constraints: Vec<TypeConstraint>,
    ) -> Form {
        Form::Spec {
            target: SpecTarget::Local,
            name: Atom::known(name),
            arity: args.len() as u32,
            clauses: vec![FunctionType {
                args,
                result: ret,
                constraints,
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        }
    }

    /// A `V :: Bound` (`is_subtype`) constraint.
    fn constraint(v: &str, bound: TypeExpr) -> TypeConstraint {
        TypeConstraint {
            name: Atom::known("is_subtype"),
            args: vec![var(v), bound],
            anno: Anno::default(),
        }
    }

    /// A `-type` / `-opaque` / `-nominal` form.
    fn type_form(kind: AstTypeKind, name: &str, params: &[&str], body: TypeExpr) -> Form {
        Form::Type {
            kind,
            name: Atom::known(name),
            params: params
                .iter()
                .map(|p| TypeVar {
                    name: Atom::known(p),
                })
                .collect(),
            body,
            anno: Anno::default(),
        }
    }

    /// A single-clause `-spec Name(Args) -> Ret`.
    fn spec_form(name: &str, args: Vec<TypeExpr>, ret: TypeExpr) -> Form {
        Form::Spec {
            target: SpecTarget::Local,
            name: Atom::known(name),
            arity: args.len() as u32,
            clauses: vec![FunctionType {
                args,
                result: ret,
                constraints: Vec::new(),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        }
    }

    fn build(forms: Vec<Form>) -> SpecDb {
        erly_syntax::spec::from_forms(module(), forms).expect("from_forms")
    }

    fn only_spec<'a>(specs: &'a LoweredSpecs, name: &str, arity: u8) -> &'a LoweredSpec {
        let fref = FunctionRef::new(module(), Atom::known(name), arity);
        specs.specs.get(&fref).expect("spec present")
    }

    // ---- Spec lowering ---------------------------------------------

    #[test]
    fn spec_lowers_args_and_return() {
        let ctx = TypeCtx::new();
        let db = build(vec![spec_form(
            "f",
            vec![builtin("integer")],
            builtin("atom"),
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let spec = only_spec(&lowered, "f", 1);
        assert_eq!(spec.clauses.len(), 1);
        let clause = &spec.clauses[0];
        assert_eq!(clause.args.len(), 1);
        assert!(is_subtype(&ctx, clause.args[0], ctx.integer()));
        assert!(is_subtype(&ctx, ctx.integer(), clause.args[0]));
        assert!(is_subtype(&ctx, clause.ret, ctx.atom_any()));
    }

    #[test]
    fn multi_clause_spec_lowers_each_clause() {
        let ctx = TypeCtx::new();
        let db = build(vec![Form::Spec {
            target: SpecTarget::Local,
            name: Atom::known("g"),
            arity: 1,
            clauses: vec![
                FunctionType {
                    args: vec![builtin("integer")],
                    result: builtin("integer"),
                    constraints: Vec::new(),
                    anno: Anno::default(),
                },
                FunctionType {
                    args: vec![builtin("atom")],
                    result: builtin("atom"),
                    constraints: Vec::new(),
                    anno: Anno::default(),
                },
            ],
            anno: Anno::default(),
        }]);
        let lowered = lower_spec_db(&ctx, &db);
        let spec = only_spec(&lowered, "g", 1);
        assert_eq!(spec.clauses.len(), 2);
    }

    #[test]
    fn when_constraint_substitutes_bound_into_signature() {
        let ctx = TypeCtx::new();
        // -spec h(T) -> T when T :: integer().
        // The bound is substituted: arg and return both lower DIRECTLY to
        // integer(), no manual substitute_params step.
        let db = build(vec![spec_form_when(
            "h",
            vec![var("T")],
            var("T"),
            vec![constraint("T", builtin("integer"))],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "h", 1).clauses[0];

        assert!(is_subtype(&ctx, clause.args[0], ctx.integer()));
        assert!(is_subtype(&ctx, ctx.integer(), clause.args[0]));
        assert!(is_subtype(&ctx, clause.ret, ctx.integer()));
        assert!(is_subtype(&ctx, ctx.integer(), clause.ret));
    }

    /// Several bounds on the same variable in one clause are OTP-legal
    /// (`erl_parse.yrl` constraint lists), and `dialyzer_contracts`
    /// intersects them by name. The lowered signature must narrow to the
    /// intersection regardless of the order the constraints appear in.
    #[test]
    fn two_bounds_on_the_same_var_intersect() {
        let ctx = TypeCtx::new();
        let range = |lo: i64, hi: i64| TypeExpr::Range {
            low: Box::new(TypeExpr::Integer {
                value: lo,
                anno: Anno::default(),
            }),
            high: Box::new(TypeExpr::Integer {
                value: hi,
                anno: Anno::default(),
            }),
            anno: Anno::default(),
        };
        let expected = ctx.int_range(crate::IntRange {
            low: crate::IntBound::Value(3),
            high: crate::IntBound::Value(5),
        });

        // -spec k(T) -> T when T :: 1..5, T :: 3..10.
        let db = build(vec![spec_form_when(
            "k",
            vec![var("T")],
            var("T"),
            vec![constraint("T", range(1, 5)), constraint("T", range(3, 10))],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "k", 1).clauses[0];
        assert!(
            is_subtype(&ctx, clause.args[0], expected)
                && is_subtype(&ctx, expected, clause.args[0]),
            "the two bounds must narrow to 3..5, not let the last one win"
        );
        assert!(is_subtype(&ctx, clause.ret, expected) && is_subtype(&ctx, expected, clause.ret));

        // ... and the same clause written in the other order.
        let db = build(vec![spec_form_when(
            "k",
            vec![var("T")],
            var("T"),
            vec![constraint("T", range(3, 10)), constraint("T", range(1, 5))],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "k", 1).clauses[0];
        assert!(
            is_subtype(&ctx, clause.args[0], expected)
                && is_subtype(&ctx, expected, clause.args[0]),
            "constraint order must not change the bound"
        );

        // A top bound mixed in is the identity on the intersection.
        let db = build(vec![spec_form_when(
            "k",
            vec![var("T")],
            var("T"),
            vec![
                constraint("T", range(3, 10)),
                constraint("T", builtin("term")),
                constraint("T", range(1, 5)),
            ],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "k", 1).clauses[0];
        assert!(
            is_subtype(&ctx, clause.args[0], expected)
                && is_subtype(&ctx, expected, clause.args[0])
        );
    }

    #[test]
    fn top_bound_constraint_var_stays_polymorphic_and_linked() {
        let ctx = TypeCtx::new();
        // -spec f(X) -> Y when X :: list(T), Y :: list(T), T :: term().
        // `T :: term()` is the top type, so T is a genuine type variable:
        // it stays a Param rather than flattening to any(), and the shared
        // T links arg and return. The result is `([T]) -> [T]`, NOT the
        // lossy `([any()]) -> [any()]`.
        let db = build(vec![spec_form_when(
            "f",
            vec![var("X")],
            var("Y"),
            vec![
                constraint("X", local_call("list", vec![var("T")])),
                constraint("Y", local_call("list", vec![var("T")])),
                constraint("T", builtin("term")),
            ],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "f", 1).clauses[0];

        // Arg and return are the SAME type (linked through T).
        let arg = clause.args[0];
        assert!(is_subtype(&ctx, arg, clause.ret) && is_subtype(&ctx, clause.ret, arg));
        // Polymorphic, not flattened: the element is a Param, so the list
        // is NOT equal to proper_list(any()).
        let list_any = ctx.proper_list(ctx.any());
        let same = is_subtype(&ctx, arg, list_any) && is_subtype(&ctx, list_any, arg);
        assert!(
            !same,
            "T must stay a Param, not collapse the list to [any()]"
        );
    }

    #[test]
    fn when_constraint_preserves_arg_return_linkage() {
        let ctx = TypeCtx::new();
        // reverse-shape: -spec h(A) -> B when A :: [T], B :: [T].
        // The shared element variable T links arg and return: both are
        // proper lists of the SAME type. Pins the when-constraint linkage
        // across argument and return positions.
        let db = build(vec![spec_form_when(
            "h",
            vec![var("A")],
            var("B"),
            vec![
                constraint("A", proper_list(var("T"))),
                constraint("B", proper_list(var("T"))),
            ],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "h", 1).clauses[0];

        // Both are proper lists (subtype of list()).
        let list_any = ctx.proper_list(ctx.any());
        assert!(is_subtype(&ctx, clause.args[0], list_any), "arg is a list");
        assert!(is_subtype(&ctx, clause.ret, list_any), "ret is a list");
        // And they are the SAME type -- arg and ret share the element param.
        assert_eq!(clause.args[0], clause.ret, "arg and ret must be linked");
    }

    #[test]
    fn when_constraint_chain_resolves_to_fixpoint() {
        let ctx = TypeCtx::new();
        // chain: -spec h(A) -> A when A :: [B], B :: integer().
        // A must resolve through B to [integer()].
        let db = build(vec![spec_form_when(
            "h",
            vec![var("A")],
            var("A"),
            vec![
                constraint("A", proper_list(var("B"))),
                constraint("B", builtin("integer")),
            ],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "h", 1).clauses[0];

        let expected = ctx.proper_list(ctx.integer());
        assert!(
            is_subtype(&ctx, clause.args[0], expected),
            "arg <: [integer()]"
        );
        assert!(
            is_subtype(&ctx, expected, clause.args[0]),
            "[integer()] <: arg"
        );
    }

    #[test]
    fn free_element_var_inside_bound_stays_polymorphic() {
        let ctx = TypeCtx::new();
        // -spec id(X) -> X when X :: T.
        // X is constrained to the bare element var T, which has no
        // constraint of its own. The substitution must leave T as a Param
        // (real parametric polymorphism), not collapse it to any(). Arg and
        // ret therefore stay the same Param and stay linked.
        let db = build(vec![spec_form_when(
            "id",
            vec![var("X")],
            var("X"),
            vec![constraint("X", var("T"))],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "id", 1).clauses[0];

        // T is the second variable bound in scope (X first, then the free T
        // inside X's bound) -> Param(1).
        assert_eq!(
            clause.args[0],
            ctx.param(1),
            "free element var stays a Param"
        );
        assert_eq!(clause.ret, ctx.param(1), "ret stays the same Param");
    }

    #[test]
    fn constraint_free_polymorphic_spec_keeps_parametric_linkage() {
        // -spec id(X) -> X.   No `when` clause; X is a free type variable
        // that links arg and return. Pre-fix it dropped to `any()` because
        // the args / return walk only consulted `when`-bound names.
        let ctx = TypeCtx::new();
        let db = build(vec![spec_form("id", vec![var("X")], var("X"))]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "id", 1).clauses[0];

        // X is the first (and only) free variable in scope -> Param(0).
        assert_eq!(clause.args[0], ctx.param(0), "X stays a Param");
        assert_eq!(clause.ret, ctx.param(0), "ret shares X's Param");
        assert_eq!(clause.args[0], clause.ret, "arg and ret are linked");
    }

    // ---- Body resolution -------------------------------------------

    #[test]
    fn recursive_type_registers_and_resolves_without_diverging() {
        let ctx = TypeCtx::new();
        // -type tree() :: {node, tree(), tree()} | leaf.
        // -spec root() -> tree().
        let tree_body = union(vec![
            tuple(vec![
                atom_lit("node"),
                local_call("tree", vec![]),
                local_call("tree", vec![]),
            ]),
            atom_lit("leaf"),
        ]);
        let db = build(vec![
            type_form(AstTypeKind::Type, "tree", &[], tree_body),
            spec_form("root", vec![], local_call("tree", vec![])),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let spec = only_spec(&lowered, "root", 0);
        let ret = spec.clauses[0].ret;

        // The body is registered: a `leaf` atom is a member of tree(),
        // and the subtype check terminates (expand limits) rather than
        // diverging.
        let leaf = ctx.atom_lit(Atom::known("leaf"));
        assert!(is_subtype(&ctx, leaf, ret), "leaf must inhabit tree()");
        let node = ctx.tuple(vec![ctx.atom_lit(Atom::known("node")), ret, ret]);
        assert!(
            is_subtype(&ctx, node, ret),
            "a node tuple must inhabit tree()"
        );
        // A bare integer is not a tree.
        assert!(!is_subtype(&ctx, ctx.integer(), ret));
    }

    #[test]
    fn parameterised_type_body_uses_param_positions() {
        let ctx = TypeCtx::new();
        // -type box(A) :: {boxed, A}.
        // -spec mk() -> box(integer()).
        let body = tuple(vec![atom_lit("boxed"), var("A")]);
        let db = build(vec![
            type_form(AstTypeKind::Type, "box", &["A"], body),
            spec_form("mk", vec![], local_call("box", vec![builtin("integer")])),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "mk", 0).clauses[0].ret;
        // box(integer()) resolves to {boxed, integer()}.
        let expected = ctx.tuple(vec![ctx.atom_lit(Atom::known("boxed")), ctx.integer()]);
        assert!(is_subtype(&ctx, expected, ret));
        assert!(is_subtype(&ctx, ret, expected));
    }

    #[test]
    fn type_bodies_surfaces_local_decls_with_opaque_flag() {
        let ctx = TypeCtx::new();
        // -type alias() :: integer().   (transparent)
        // -opaque handle() :: integer(). (opaque)
        let db = build(vec![
            type_form(AstTypeKind::Type, "alias", &[], builtin("integer")),
            type_form(AstTypeKind::Opaque, "handle", &[], builtin("integer")),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        assert_eq!(lowered.type_bodies.len(), 2, "both local decls surfaced");

        let alias = lowered
            .type_bodies
            .iter()
            .find(|b| b.type_ref.name().as_str() == "alias")
            .expect("alias body present");
        assert!(!alias.opaque, "-type is transparent");
        assert_eq!(alias.arity, 0);

        let handle = lowered
            .type_bodies
            .iter()
            .find(|b| b.type_ref.name().as_str() == "handle")
            .expect("handle body present");
        assert!(handle.opaque, "-opaque is flagged opaque");

        // The surfaced body is the lowered Type a re-emitting caller
        // reconstructs: both resolve to integer() here.
        assert!(is_subtype(&ctx, alias.body, ctx.integer()));
        assert!(is_subtype(&ctx, ctx.integer(), alias.body));
    }

    #[test]
    fn opaque_is_nominal_outside_module_transparent_inside() {
        let ctx = TypeCtx::new();
        // -opaque handle() :: integer().
        // -spec get() -> handle().
        let db = build(vec![
            type_form(AstTypeKind::Opaque, "handle", &[], builtin("integer")),
            spec_form("get", vec![], local_call("handle", vec![])),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "get", 0).clauses[0].ret;

        let m = module();
        // Inside the defining module, the opaque is transparent: it is a
        // subtype of integer().
        assert!(
            is_subtype_in(&ctx, ret, ctx.integer(), Some(&m)),
            "handle() is integer() inside its module"
        );
        // Outside any module context, the opaque stays nominal: it is NOT
        // a subtype of integer() (the body is hidden).
        assert!(
            !is_subtype(&ctx, ret, ctx.integer()),
            "handle() must be nominal (opaque) outside its module"
        );
    }

    #[test]
    fn same_module_qualified_opaque_reference_stays_an_opaque() {
        let ctx = TypeCtx::new();
        // -opaque handle() :: integer().
        // -spec get() -> m:handle().
        let db = build(vec![
            type_form(AstTypeKind::Opaque, "handle", &[], builtin("integer")),
            spec_form("get", vec![], remote_call("m", "handle", vec![])),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "get", 0).clauses[0].ret;

        let m = module();
        // The qualified spelling names the enclosing module's declaration,
        // so it must reach the same opaque body resolution as the
        // unqualified `handle()` spelling: transparent inside m.
        assert!(
            is_subtype_in(&ctx, ret, ctx.integer(), Some(&m)),
            "m:handle() inside m is the same opaque declaration as handle()"
        );
        assert!(
            !is_subtype(&ctx, ret, ctx.integer()),
            "the qualified spelling stays nominal outside its module too"
        );
    }

    #[test]
    fn nominal_type_resolves_like_a_transparent_alias() {
        let ctx = TypeCtx::new();
        // -nominal id() :: integer(). (OTP 28+; lowered as a transparent
        // alias at v0.1.)
        let db = build(vec![
            type_form(AstTypeKind::Nominal, "id", &[], builtin("integer")),
            spec_form("one", vec![], local_call("id", vec![])),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "one", 0).clauses[0].ret;
        assert!(is_subtype(&ctx, ret, ctx.integer()));
        assert!(is_subtype(&ctx, ctx.integer(), ret));
    }

    #[test]
    fn local_type_redefining_a_builtin_resolves_to_user_body() {
        let ctx = TypeCtx::new();
        // OTP 26+ allows redefining a builtin name (with a lint warning);
        // the local body shadows the builtin. Here `list/1` is redefined
        // as a tuple, so a reference to `list(integer())` must resolve to
        // the user body `{listish, integer()}`, NOT the builtin
        // `proper_list(integer())`.
        //   -type list(A) :: {listish, A}.
        //   -spec f() -> list(integer()).
        let body = tuple(vec![atom_lit("listish"), var("A")]);
        let db = build(vec![
            type_form(AstTypeKind::Type, "list", &["A"], body),
            spec_form("f", vec![], local_call("list", vec![builtin("integer")])),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "f", 0).clauses[0].ret;

        // Resolves to the user body {listish, integer()}.
        let expected = ctx.tuple(vec![ctx.atom_lit(Atom::known("listish")), ctx.integer()]);
        assert!(is_subtype(&ctx, expected, ret));
        assert!(is_subtype(&ctx, ret, expected));
        // And NOT to the builtin proper_list(integer()): the empty list
        // (a member of proper_list) is not a member of the user tuple type.
        assert!(
            !is_subtype(&ctx, ctx.empty_list(), ret),
            "redefined list/1 must not behave like the builtin proper_list"
        );
    }

    #[test]
    fn builtin_at_unredefined_arity_still_resolves_to_builtin() {
        let ctx = TypeCtx::new();
        // Redefining `list/1` must not shadow `list/0`: a reference to the
        // bare builtin `list()` (arity 0) still lowers to the builtin
        // proper_list(any()), which admits the empty list.
        //   -type list(A) :: {listish, A}.
        //   -spec g() -> list().
        let body = tuple(vec![atom_lit("listish"), var("A")]);
        let db = build(vec![
            type_form(AstTypeKind::Type, "list", &["A"], body),
            spec_form("g", vec![], local_call("list", vec![])),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "g", 0).clauses[0].ret;
        assert!(
            is_subtype(&ctx, ctx.empty_list(), ret),
            "list/0 stays the builtin proper_list when only list/1 is redefined"
        );
    }

    // ---- Predefined-builtin marker handling -------------------------

    #[test]
    fn predefined_builtin_self_ref_marker_resolves_to_builtin() {
        let ctx = TypeCtx::new();
        // erlang.erl declares: -type atom() :: atom().
        // This is a documentation marker, NOT a real redefinition.
        // A reference to atom() inside the module must resolve to the
        // lattice builtin ctx.atom_any(), not to user_type(m:atom/0).
        //   -type atom() :: atom().   <- marker, self-ref body
        //   -spec f() -> atom().
        let db = build(vec![
            type_form(AstTypeKind::Type, "atom", &[], builtin("atom")),
            spec_form("f", vec![], builtin("atom")),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "f", 0).clauses[0].ret;

        // Must resolve to the lattice builtin atom_any(), not a user_type.
        assert!(
            is_subtype(&ctx, ret, ctx.atom_any()),
            "atom() marker must lower to lattice atom_any()"
        );
        assert!(
            is_subtype(&ctx, ctx.atom_any(), ret),
            "lattice atom_any() must be a subtype of the resolved atom() marker"
        );
        // The marker must NOT appear in type_bodies (no body registered).
        assert!(
            lowered
                .type_bodies
                .iter()
                .all(|b| b.type_ref.name().as_str() != "atom"),
            "predefined builtin marker atom/0 must not appear in type_bodies"
        );
    }

    #[test]
    fn predefined_builtin_tuple_marker_resolves_to_builtin() {
        let ctx = TypeCtx::new();
        // -type tuple() :: tuple().  <- marker
        // -spec g() -> tuple().
        let db = build(vec![
            type_form(AstTypeKind::Type, "tuple", &[], builtin("tuple")),
            spec_form("g", vec![], builtin("tuple")),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "g", 0).clauses[0].ret;

        assert!(
            is_subtype(&ctx, ret, ctx.tuple_any()),
            "tuple() marker must lower to lattice tuple_any()"
        );
        assert!(
            is_subtype(&ctx, ctx.tuple_any(), ret),
            "lattice tuple_any() must be a subtype of the resolved tuple() marker"
        );
    }

    #[test]
    fn predefined_builtin_param_marker_resolves_to_builtin() {
        let ctx = TypeCtx::new();
        // Parameterised self-ref marker: e.g.
        //   -type nonempty_maybe_improper_list(ContentType, TerminationType) ::
        //       nonempty_maybe_improper_list(ContentType, TerminationType).
        // Each arg is the corresponding param var -> still a marker.
        // -spec h() -> nonempty_maybe_improper_list(integer(), atom()).
        let body = local_call(
            "nonempty_maybe_improper_list",
            vec![var("ContentType"), var("TerminationType")],
        );
        let db = build(vec![
            type_form(
                AstTypeKind::Type,
                "nonempty_maybe_improper_list",
                &["ContentType", "TerminationType"],
                body,
            ),
            spec_form(
                "h",
                vec![],
                local_call(
                    "nonempty_maybe_improper_list",
                    vec![builtin("integer"), builtin("atom")],
                ),
            ),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "h", 0).clauses[0].ret;

        // The result must be the *builtin* lattice shape, not a nominal
        // user_type. `nonempty_maybe_improper_list(integer(), atom())`
        // lowers (lower.rs -> ctx) to OTP's `t_cons(integer, atom)`:
        // `cons(integer(), improper_list_tail(integer(), atom()))`.
        // Same-handle equality against that reconstruction proves the
        // marker resolved through the builtin constructor; a broken
        // marker fix would leave a nominal user_type node here, which is
        // a different handle AND a different value set.
        let head = ctx.integer();
        let term = ctx.atom_any();
        let expected = ctx.improper_list(head, term);
        assert_eq!(
            ret, expected,
            "parameterised builtin marker must resolve to the cons builtin, not a nominal user_type"
        );
        // The builtin admits multi-element improper spines terminated by
        // the terminator type ([1, 2 | foo]), but not the empty list.
        let one = ctx.int_range(crate::IntRange::singleton(1));
        let two = ctx.int_range(crate::IntRange::singleton(2));
        let foo = ctx.atom_lit(Atom::known("foo"));
        let deep = ctx.cons(one, ctx.cons(two, foo));
        assert!(is_subtype(&ctx, deep, ret), "[1, 2 | foo] is a member");
        assert!(
            !is_subtype(&ctx, ctx.empty_list(), ret),
            "the nonempty builtin excludes the empty list"
        );
        // The marker must not appear in type_bodies.
        assert!(
            lowered
                .type_bodies
                .iter()
                .all(|b| b.type_ref.name().as_str() != "nonempty_maybe_improper_list"),
            "parameterised builtin marker must not appear in type_bodies"
        );
    }

    #[test]
    fn genuine_builtin_redefinition_still_shadows() {
        let ctx = TypeCtx::new();
        // A NON-self-ref redefinition of a builtin name: the user body wins.
        // (OTP 26+ allows this with a lint warning.) This must still shadow.
        //   -type list(A) :: {listish, A}.
        //   -spec f() -> list(integer()).
        let body = tuple(vec![atom_lit("listish"), var("A")]);
        let db = build(vec![
            type_form(AstTypeKind::Type, "list", &["A"], body),
            spec_form("f", vec![], local_call("list", vec![builtin("integer")])),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "f", 0).clauses[0].ret;

        // Resolves to the user body {listish, integer()}, NOT the builtin.
        let expected = ctx.tuple(vec![ctx.atom_lit(Atom::known("listish")), ctx.integer()]);
        assert!(
            is_subtype(&ctx, expected, ret),
            "non-self-ref redefinition: user body must win"
        );
        assert!(
            is_subtype(&ctx, ret, expected),
            "non-self-ref redefinition: result must be exactly the user body"
        );
        // And NOT the builtin: the empty list is not a member of the user type.
        assert!(
            !is_subtype(&ctx, ctx.empty_list(), ret),
            "non-self-ref redefined list/1 must not behave like the builtin"
        );
    }

    // ---- Callbacks --------------------------------------------------

    #[test]
    fn callbacks_lower_into_their_own_map() {
        let ctx = TypeCtx::new();
        let db = build(vec![Form::Spec {
            target: SpecTarget::Callback,
            name: Atom::known("handle"),
            arity: 1,
            clauses: vec![FunctionType {
                args: vec![builtin("integer")],
                result: builtin("atom"),
                constraints: Vec::new(),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        }]);
        let lowered = lower_spec_db(&ctx, &db);
        assert!(lowered.specs.is_empty());
        let fref = FunctionRef::new(module(), Atom::known("handle"), 1);
        let cb = lowered.callbacks.get(&fref).expect("callback present");
        assert_eq!(cb.clauses.len(), 1);
    }

    // ---- Constraint shape discipline --------------------------------

    /// A constraint carrying an arbitrary guard name (reachable over
    /// the public typed `FunctionType::constraints` API).
    fn constraint_named(name: &str, v: &str, bound: TypeExpr) -> TypeConstraint {
        TypeConstraint {
            name: Atom::known(name),
            args: vec![var(v), bound],
            anno: Anno::default(),
        }
    }

    #[test]
    fn unrecognized_guard_name_is_not_applied_as_a_bound() {
        // OTP normalises only is_subtype-shaped guards; dialyzer
        // rejects unsupported names when solving contracts. Applying a
        // non-is_subtype bound positionally would narrow the variable;
        // it must stay a plain polymorphic Param instead.
        let ctx = TypeCtx::new();
        let db = build(vec![Form::Spec {
            target: SpecTarget::Local,
            name: Atom::known("f"),
            arity: 1,
            clauses: vec![FunctionType {
                args: vec![var("X")],
                result: var("X"),
                constraints: vec![constraint_named("is_instance", "X", builtin("integer"))],
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        }]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "f", 1).clauses[0];
        assert_eq!(
            clause.args[0],
            ctx.param(0),
            "X must stay a Param, not be narrowed by an unrecognized guard"
        );
        assert!(
            !is_subtype(&ctx, clause.args[0], ctx.integer()),
            "the guard's operand must not be applied as a subtype bound"
        );
    }

    #[test]
    fn guard_with_trailing_arguments_is_not_applied_as_a_bound() {
        // The positional test must also demand the exact two-argument
        // shape; a trailing operand makes the entry malformed.
        let ctx = TypeCtx::new();
        let db = build(vec![Form::Spec {
            target: SpecTarget::Local,
            name: Atom::known("g"),
            arity: 1,
            clauses: vec![FunctionType {
                args: vec![var("X")],
                result: var("X"),
                constraints: vec![TypeConstraint {
                    name: Atom::known("is_subtype"),
                    args: vec![var("X"), builtin("integer"), builtin("atom")],
                    anno: Anno::default(),
                }],
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        }]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "g", 1).clauses[0];
        assert_eq!(clause.args[0], ctx.param(0));
        assert!(!is_subtype(&ctx, clause.args[0], ctx.integer()));
    }

    // ---- Bound-chain stability ---------------------------------------

    #[test]
    fn cyclic_bound_chain_widens_cycle_keeps_outer_lists() {
        // -spec cyc(A) -> A when A :: [B], B :: [A].
        // Substituting either raw bound would keep rebuilding a
        // constructor embedding the other parameter. The cycle is
        // broken the OTP way (`remove_cycles` + `remove_use`): each
        // cyclic use widens to any() *inside* the bound, so the outer
        // list constructor survives as `[any()]` on both sides and the
        // published clause terminates.
        let ctx = TypeCtx::new();
        let db = build(vec![spec_form_when(
            "cyc",
            vec![var("A")],
            var("A"),
            vec![
                constraint("A", proper_list(var("B"))),
                constraint("B", proper_list(var("A"))),
            ],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "cyc", 1).clauses[0];
        let expected = ctx.proper_list(ctx.any());
        assert_eq!(
            clause.args[0], expected,
            "A keeps its list shape with the cyclic use widened"
        );
        assert_eq!(clause.ret, expected, "ret shares A's widened bound");
    }

    #[test]
    fn self_referential_bound_keeps_outer_constructor() {
        // -spec fl(D) -> non_neg_integer() when D :: [term() | D].
        // (the `lists:flatten/1` shape). The bound survives with the
        // self-use widened: `[term() | any()]` == `[any()]`, instead of
        // the whole constructor collapsing to a bare unconstrained
        // Param.
        let ctx = TypeCtx::new();
        let db = build(vec![spec_form_when(
            "fl",
            vec![var("DeepList")],
            builtin("term"),
            vec![constraint(
                "DeepList",
                proper_list(union(vec![builtin("term"), var("DeepList")])),
            )],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "fl", 1).clauses[0];
        assert_eq!(
            clause.args[0],
            ctx.proper_list(ctx.any()),
            "the outer list constructor must survive the cycle break"
        );
    }

    #[test]
    fn repeated_bounds_intersect_after_cycle_widening() {
        // -spec rep(A) -> A when A :: [A], A :: [integer()].
        // The cyclic use in the first bound widens to any(), so the two
        // bounds narrow to `[any()] /\ [integer()] == [integer()]`; the
        // variable is resolved, not left unconstrained.
        let ctx = TypeCtx::new();
        let db = build(vec![spec_form_when(
            "rep",
            vec![var("A")],
            var("A"),
            vec![
                constraint("A", proper_list(var("A"))),
                constraint("A", proper_list(builtin("integer"))),
            ],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "rep", 1).clauses[0];
        let expected = ctx.proper_list(ctx.integer());
        assert_eq!(
            clause.args[0], expected,
            "[any()] /\\ [integer()] == [integer()]"
        );
        assert_eq!(clause.ret, expected);
    }

    #[test]
    fn variable_referencing_a_cycle_resolves_to_widened_cycle_bound() {
        // -spec mix(C) -> C when C :: [A], A :: [B], B :: [A].
        // C is not itself cyclic: cyclic uses are broken inside A and B
        // (`A -> [any()]`, `B -> [any()]`), while C's bound `[A]` retains
        // its reference to A and resolves via fixpoint substitution to `[[any()]]`.
        let ctx = TypeCtx::new();
        let db = build(vec![spec_form_when(
            "mix",
            vec![var("C")],
            var("C"),
            vec![
                constraint("C", proper_list(var("A"))),
                constraint("A", proper_list(var("B"))),
                constraint("B", proper_list(var("A"))),
            ],
        )]);
        let lowered = lower_spec_db(&ctx, &db);
        let clause = &only_spec(&lowered, "mix", 1).clauses[0];
        let expected = ctx.proper_list(ctx.proper_list(ctx.any()));
        assert_eq!(clause.args[0], expected, "C resolves to [[any()]]");
        assert_eq!(clause.ret, expected);
    }

    // ---- Declaration-position alignment ------------------------------

    #[test]
    fn duplicate_formals_keep_declaration_positions() {
        // -type t(A, B, B, C) :: {A, B, C}.
        // -spec d() -> t(integer(), atom(), reference(), pid()).
        // B is one variable (first occurrence wins); C must resolve to
        // the FOURTH formal pid(), not steal the third formal's type.
        let ctx = TypeCtx::new();
        let body = tuple(vec![var("A"), var("B"), var("C")]);
        let db = build(vec![
            type_form(AstTypeKind::Type, "t", &["A", "B", "B", "C"], body),
            spec_form(
                "d",
                vec![],
                local_call(
                    "t",
                    vec![
                        builtin("integer"),
                        builtin("atom"),
                        builtin("reference"),
                        builtin("pid"),
                    ],
                ),
            ),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let ret = only_spec(&lowered, "d", 0).clauses[0].ret;
        let expected = ctx.tuple(vec![ctx.integer(), ctx.atom_any(), ctx.pid()]);
        assert!(
            is_subtype(&ctx, ret, expected) && is_subtype(&ctx, expected, ret),
            "the third slot must be the fourth formal's pid(), got {ret:?}"
        );
    }

    // ---- Module ownership ---------------------------------------------

    #[test]
    fn opaque_builtin_name_self_ref_keeps_nominal_identity() {
        // -opaque atom() :: atom().   (outside `erlang`)
        // An -opaque self-reference is NOT a transparent marker: the
        // declaration stays declared and registered (opaque), and a
        // reference lowers to the opaque token, never to the lattice
        // builtin. The body is the self-reference itself, so even
        // in-module unfolding yields the opaque again; eliding it as a
        // marker would instead expose the bare builtin everywhere.
        let ctx = TypeCtx::new();
        let db = build(vec![
            type_form(AstTypeKind::Opaque, "atom", &[], builtin("atom")),
            spec_form("f", vec![], builtin("atom")),
        ]);
        let lowered = lower_spec_db(&ctx, &db);
        let body = lowered
            .type_bodies
            .iter()
            .find(|b| b.type_ref.name().as_str() == "atom")
            .expect("the opaque declaration must not be elided as a marker");
        assert!(body.opaque, "it stays registered as an opaque body");

        let m = module();
        let aref = TypeRef::new(m.clone(), Atom::known("atom"), 0);
        let ret = only_spec(&lowered, "f", 0).clauses[0].ret;
        assert_eq!(
            ret,
            ctx.opaque(aref.clone(), Vec::new()),
            "the reference lowers to the opaque token, not the builtin"
        );
        // Nominal in both views: never widened to the transparent builtin.
        assert!(
            !is_subtype(&ctx, ret, ctx.atom_any()),
            "eliding the opaque as a marker would widen it to the builtin"
        );
        assert!(
            !is_subtype_in(&ctx, ret, ctx.atom_any(), Some(&m)),
            "a self-referential opaque body unfolds to itself, not to the builtin"
        );
        // The registration is resolvable for in-module expansion.
        assert_eq!(ctx.resolve_opaque(&aref, 0), Some(ret));
    }

    #[test]
    fn foreign_type_keys_are_not_published_into_the_ctx() {
        // A hand-assembled database can key a declaration to a foreign
        // module. The local index rejects it, so lowering must not
        // publish (or replace) its body either: one module's database
        // may not overwrite another module's declaration authority.
        let ctx = TypeCtx::new();
        let mut db = build(vec![type_form(
            AstTypeKind::Type,
            "local",
            &[],
            builtin("integer"),
        )]);
        let foreign_ref =
            TypeRef::new(ModuleRef::Erlang(Atom::known("other")), Atom::known("t"), 0);
        let foreign_decl = erly_syntax::spec::TypeDecl {
            kind: TypeDeclKind::Type,
            type_ref: foreign_ref.clone(),
            params: Vec::new(),
            body: builtin("atom"),
            anno: Anno::default(),
        };
        db.types.insert(foreign_ref.clone(), foreign_decl);

        let lowered = lower_spec_db(&ctx, &db);
        assert!(
            ctx.resolve_user_type_body(&foreign_ref, 0).is_none(),
            "a foreign-keyed declaration must not register a body"
        );
        assert!(
            lowered
                .type_bodies
                .iter()
                .all(|b| b.type_ref != foreign_ref),
            "a foreign-keyed declaration is not a local body"
        );
        // The module-owned declaration is unaffected.
        let local_ref = TypeRef::new(module(), Atom::known("local"), 0);
        assert!(ctx.resolve_user_type_body(&local_ref, 0).is_some());
    }

    #[test]
    fn split_key_parameter_arity_is_not_indexed_nor_published() {
        // A hand-assembled entry keyed m:split/1 with an empty
        // parameter vector has a split declaration extent: the local
        // index would take the key's arity 1 while the body registers
        // under the parameter count 0, so a reference at the other
        // arity resolves against a body its declaration never indexed.
        // The entry must be skipped whole.
        let ctx = TypeCtx::new();
        let mut db = build(vec![type_form(
            AstTypeKind::Type,
            "sound",
            &[],
            builtin("integer"),
        )]);
        let split_ref = TypeRef::new(module(), Atom::known("split"), 1);
        let decl = erly_syntax::spec::TypeDecl {
            kind: TypeDeclKind::Type,
            type_ref: split_ref.clone(),
            params: Vec::new(),
            body: builtin("atom"),
            anno: Anno::default(),
        };
        db.types.insert(split_ref.clone(), decl);

        let lowered = lower_spec_db(&ctx, &db);
        // No body under either arity.
        assert!(
            ctx.resolve_user_type_body(&split_ref, 0).is_none()
                && ctx.resolve_user_type_body(&split_ref, 1).is_none(),
            "a split-extent declaration must not register a body at all"
        );
        assert!(
            lowered.type_bodies.iter().all(|b| b.type_ref != split_ref),
            "a split-extent declaration is not a local body"
        );
        // Consistent entries are unaffected.
        let sound_ref = TypeRef::new(module(), Atom::known("sound"), 0);
        assert!(ctx.resolve_user_type_body(&sound_ref, 0).is_some());
    }
}
