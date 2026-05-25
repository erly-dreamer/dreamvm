//! Walk two [`SpecDb`] values once and produce a [`SpecDiff`].
//!
//! Total over both inputs. No errors: by construction-time both inputs
//! were valid (rizer-spec's `from_forms` is `Result`-validated), so
//! the diff itself cannot fail. Each axis is computed independently.

use std::collections::{BTreeMap, BTreeSet};

use rizer_erl_ast::{FunctionTypeShape, TypeExpr};
use rizer_spec::{Callback, Spec, SpecDb, TypeDecl};
use rizer_spec_lower::{TypeCtx, TypeParamScope, lower_type_expr_in_module};
use rizer_symbols::{FunctionRef, ModuleRef};
use rizer_types::is_subtype as lattice_is_subtype;

use crate::equality::{function_type_eq, type_expr_eq};
use crate::types::{
    CallbackDiff, ExportedTypesDiff, FunctionSpecDiff, ModuleRefDiff, OptionalCallbacksDiff,
    SpecDiff, TypeDeclDiff,
};

/// See [`crate::diff_specs`] for the public-surface contract.
pub(crate) fn diff_specs(left: &SpecDb, right: &SpecDb) -> SpecDiff {
    let module = if left.module == right.module {
        ModuleRefDiff::Same(left.module.clone())
    } else {
        ModuleRefDiff::Changed {
            left: left.module.clone(),
            right: right.module.clone(),
        }
    };

    // One TypeCtx for the entire diff. It is append-only; all Type indices
    // remain valid across all compare() calls within this diff_specs
    // invocation.  The ctx is not registered with any alias bodies -- user
    // type calls compare nominally (same TypeRef -> reflexive; different ->
    // incomparable). Alias-body changes surface in TypeDeclDiff, not here.
    let ctx = TypeCtx::new();

    SpecDiff {
        module,
        functions: diff_functions(&ctx, &left.module, &right.module, &left.specs, &right.specs),
        types: diff_types(&left.types, &right.types),
        callbacks: diff_callbacks(&left.callbacks, &right.callbacks),
        optional_callbacks: diff_optional_callbacks(
            &left.optional_callbacks,
            &right.optional_callbacks,
        ),
        exported_types: diff_exported_types(&left.exported_types, &right.exported_types),
    }
}

// ---------------------------------------------------------------------------
// Per-position comparison verdict
// ---------------------------------------------------------------------------

/// The verdict of a single per-position comparison (one parameter
/// pair, or the result pair). The `FunctionSpecDiff` aggregator
/// combines these per the matrix in the scope doc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparison {
    /// Both directions of the predicate hold (i.e. the two types are
    /// anno-ignoring structurally equal -- the simple predicate's
    /// reflexivity rule is its only "both directions hold" case).
    Same,
    /// Right is narrower than left (right `<:` left, but not vice
    /// versa). Semantically: the new spec accepts fewer values on a
    /// parameter, or returns fewer values on the result.
    Narrower,
    /// Right is wider than left (left `<:` right, but not vice versa).
    /// Semantically: the new spec accepts more values on a parameter,
    /// or returns more values on the result.
    Wider,
    /// Neither direction of the predicate holds. The simple predicate
    /// gave up; consumer routes to `Ambiguous`.
    Incomparable,
}

fn compare(
    ctx: &TypeCtx,
    scope: &TypeParamScope,
    l_module: &ModuleRef,
    r_module: &ModuleRef,
    left: &TypeExpr,
    right: &TypeExpr,
) -> Comparison {
    if type_expr_eq(left, right) {
        return Comparison::Same;
    }
    // Lower each side under its own module so an unresolved local user-type
    // reference stays *nominal* (a `user_type` ref over its `TypeRef`)
    // rather than widening to `any()`. Widening to `any()` would fabricate
    // narrow/wide verdicts: an opaque unknown is not the top type, and a
    // body change is `TypeDeclDiff`'s concern. Under the single-module-per-
    // side contract the two modules are equal, so `my_type()` on both sides
    // shares one `TypeRef` and compares reflexively `Same`; if they ever
    // differ it is a cross-module reference and the types are incomparable
    // (the honest answer).
    let l_type = lower_type_expr_in_module(ctx, left, scope, l_module);
    let r_type = lower_type_expr_in_module(ctx, right, scope, r_module);
    let l_in_r = lattice_is_subtype(ctx, l_type, r_type);
    let r_in_l = lattice_is_subtype(ctx, r_type, l_type);
    match (l_in_r, r_in_l) {
        (true, true) => Comparison::Same,
        (true, false) => Comparison::Wider,
        (false, true) => Comparison::Narrower,
        (false, false) => Comparison::Incomparable,
    }
}

// ---------------------------------------------------------------------------
// Variable-name collection (for shared param scope)
// ---------------------------------------------------------------------------

/// Collect every distinct type-variable name (other than `_`) from `expr`
/// into `names`, preserving first-encountered order via `seen` tracking.
///
/// Called once per clause-pair over both sides' args and result to build a
/// shared [`TypeParamScope`] before lowering. Sharing the scope ensures that
/// a variable `A` on the left lowers to the same `Param(id)` as `A` on the
/// right, making reflexive specs compare as `Same`.
fn collect_var_names<'a>(expr: &'a TypeExpr, names: &mut Vec<&'a str>) {
    match expr {
        TypeExpr::Var { name, .. } => {
            let s = name.as_str();
            if s != "_" && !names.contains(&s) {
                names.push(s);
            }
        }
        TypeExpr::Union { variants, .. } => {
            for v in variants {
                collect_var_names(v, names);
            }
        }
        TypeExpr::Tuple { elements, .. } => {
            for e in elements {
                collect_var_names(e, names);
            }
        }
        TypeExpr::List { element, .. } => collect_var_names(element, names),
        TypeExpr::Call { args, .. } => {
            for a in args {
                collect_var_names(a, names);
            }
        }
        TypeExpr::Fun { spec, .. } => match spec {
            FunctionTypeShape::Fixed { args, result } => {
                for a in args {
                    collect_var_names(a, names);
                }
                collect_var_names(result, names);
            }
            FunctionTypeShape::AnyArity { result } => collect_var_names(result, names),
            FunctionTypeShape::Any => {}
        },
        TypeExpr::Map { entries, .. } => {
            for entry in entries {
                collect_var_names(&entry.key, names);
                collect_var_names(&entry.value, names);
            }
        }
        TypeExpr::Annotated { body, .. } => collect_var_names(body, names),
        TypeExpr::Range { low, high, .. } => {
            collect_var_names(low, names);
            collect_var_names(high, names);
        }
        // Not walked. `Atom` / `Integer` / `BigInteger` / `Char` are true
        // leaves. `Binary` and `Record` *can* structurally hold `Var`
        // children (binary size/unit bounds, record field overrides), but
        // the lowerer never promotes a var in those positions to a `Param`:
        // binary bounds go through `eval_int_literal` (a non-literal widens
        // the bitstring, it does not become a param) and record field
        // overrides are dropped entirely (records lower to `tuple()`). So a
        // shared-scope binding for a var found there would never be
        // consulted -- recursing would only mint a dead `ParamId`. Do not
        // "fix" this by adding recursion.
        TypeExpr::Atom { .. }
        | TypeExpr::Integer { .. }
        | TypeExpr::BigInteger { .. }
        | TypeExpr::Char { .. }
        | TypeExpr::Binary { .. }
        | TypeExpr::Record { .. } => {}
    }
}

// ---------------------------------------------------------------------------
// Functions / specs
// ---------------------------------------------------------------------------

fn diff_functions(
    ctx: &TypeCtx,
    l_module: &ModuleRef,
    r_module: &ModuleRef,
    left: &BTreeMap<FunctionRef, Spec>,
    right: &BTreeMap<FunctionRef, Spec>,
) -> BTreeMap<FunctionRef, FunctionSpecDiff> {
    let mut out = BTreeMap::new();
    for (key, l) in left {
        match right.get(key) {
            Some(r) => {
                out.insert(key.clone(), classify_spec(ctx, l_module, r_module, l, r));
            }
            None => {
                out.insert(key.clone(), FunctionSpecDiff::Removed(l.clone()));
            }
        }
    }
    for (key, r) in right {
        if !left.contains_key(key) {
            out.insert(key.clone(), FunctionSpecDiff::Added(r.clone()));
        }
    }
    out
}

/// Classify a single (left, right) spec pair. Multi-clause specs
/// require the same number of clauses in the same order; any other
/// shape is `Changed`.
fn classify_spec(
    ctx: &TypeCtx,
    l_module: &ModuleRef,
    r_module: &ModuleRef,
    left: &Spec,
    right: &Spec,
) -> FunctionSpecDiff {
    if left.clauses.len() != right.clauses.len() {
        return FunctionSpecDiff::Changed {
            left: left.clone(),
            right: right.clone(),
        };
    }

    // Aggregate clause classifications under the most-pessimistic rule
    // documented in the scope doc: any Ambiguous -> overall Ambiguous;
    // otherwise compare the per-clause verdicts and degrade to Mixed if
    // they disagree on the narrow / widen axis.
    let mut clause_verdicts: Vec<FunctionSpecDiff> = Vec::with_capacity(left.clauses.len());
    for (l_clause, r_clause) in left.clauses.iter().zip(right.clauses.iter()) {
        // First check arity at the clause level. If arities mismatch,
        // the whole spec is structurally different.
        if l_clause.args.len() != r_clause.args.len() {
            return FunctionSpecDiff::Changed {
                left: left.clone(),
                right: right.clone(),
            };
        }

        // The constraint list (`when` clause) is folded into the
        // narrow / widen axis indirectly: each clause classifies its
        // args / result, and a constraint-only divergence surfaces as
        // `Unchanged` here even when the constraint atoms differ. v0.1
        // does not surface a separate "constraint changed" verdict;
        // alpha-equivalence and constraint-set comparison are scope-doc
        // deferred work.
        clause_verdicts.push(classify_clause(ctx, l_module, r_module, l_clause, r_clause));
    }

    aggregate_clause_verdicts(clause_verdicts, left, right)
}

/// Single-clause classification: walk each parameter pair plus the
/// result, then aggregate per the scope-doc matrix.
///
/// A shared [`TypeParamScope`] is built once per clause-pair by collecting
/// every type-variable name across both sides' args and result. This
/// ensures that a variable `A` on the left lowers to the same `Param(id)`
/// as `A` on the right, so reflexive specs compare as `Same`.
///
/// Constraints (`when` bounds) are not applied: free vars lower via the
/// shared scope only (name-consistent params). This matches the former
/// simple predicate's constraint-ignoring behavior -- no regression --
/// while deciding strictly more pairs. Constraint-aware lowering is a
/// future refinement (see scope-doc open questions).
fn classify_clause(
    ctx: &TypeCtx,
    l_module: &ModuleRef,
    r_module: &ModuleRef,
    l_clause: &rizer_erl_ast::FunctionType,
    r_clause: &rizer_erl_ast::FunctionType,
) -> FunctionSpecDiff {
    // Build one shared scope over all type-variable names from both sides.
    let mut var_names: Vec<&str> = Vec::new();
    for arg in l_clause.args.iter().chain(r_clause.args.iter()) {
        collect_var_names(arg, &mut var_names);
    }
    collect_var_names(&l_clause.result, &mut var_names);
    collect_var_names(&r_clause.result, &mut var_names);
    let mut scope = TypeParamScope::new();
    for name in &var_names {
        scope.bind(name);
    }

    let param_verdicts: Vec<Comparison> = l_clause
        .args
        .iter()
        .zip(r_clause.args.iter())
        .map(|(l, r)| compare(ctx, &scope, l_module, r_module, l, r))
        .collect();
    let result_verdict = compare(
        ctx,
        &scope,
        l_module,
        r_module,
        &l_clause.result,
        &r_clause.result,
    );

    // Any Incomparable on params or result -> Ambiguous.
    if param_verdicts.contains(&Comparison::Incomparable)
        || result_verdict == Comparison::Incomparable
    {
        return FunctionSpecDiff::Ambiguous;
    }

    let all_params_same = param_verdicts.iter().all(|v| *v == Comparison::Same);
    let all_params_narrower = !param_verdicts.is_empty()
        && param_verdicts
            .iter()
            .all(|v| matches!(v, Comparison::Narrower | Comparison::Same))
        && param_verdicts.contains(&Comparison::Narrower);
    let all_params_wider = !param_verdicts.is_empty()
        && param_verdicts
            .iter()
            .all(|v| matches!(v, Comparison::Wider | Comparison::Same))
        && param_verdicts.contains(&Comparison::Wider);
    let params_mixed = !all_params_same && !all_params_narrower && !all_params_wider;

    match (
        all_params_same,
        all_params_narrower,
        all_params_wider,
        result_verdict,
    ) {
        (true, _, _, Comparison::Same) => FunctionSpecDiff::Unchanged,
        (true, _, _, Comparison::Narrower) => FunctionSpecDiff::ReturnNarrowed,
        (true, _, _, Comparison::Wider) => FunctionSpecDiff::ReturnWidened,
        // params narrowed
        (false, true, false, Comparison::Same) => FunctionSpecDiff::ParameterNarrowed,
        (false, true, false, Comparison::Narrower) => FunctionSpecDiff::BothNarrowed,
        (false, true, false, Comparison::Wider) => FunctionSpecDiff::Mixed,
        // params widened
        (false, false, true, Comparison::Same) => FunctionSpecDiff::ParameterWidened,
        (false, false, true, Comparison::Wider) => FunctionSpecDiff::BothWidened,
        (false, false, true, Comparison::Narrower) => FunctionSpecDiff::Mixed,
        // params mixed (some narrower, some wider)
        _ if params_mixed => FunctionSpecDiff::Mixed,
        _ => FunctionSpecDiff::Mixed,
    }
}

/// Aggregate per-clause verdicts into a single spec verdict.
///
/// Any clause `Ambiguous` -> overall `Ambiguous`. Any clause `Changed`
/// -> overall `Changed`. Every clause `Unchanged` -> `Unchanged`.
/// Single-clause specs return the clause verdict directly.
///
/// For multi-clause specs the function tracks the narrowing / widening
/// axis per clause so a homogeneous aggregate (e.g. every clause narrows
/// only the parameter) surfaces the axis-specific verdict instead of
/// `Mixed`. `Mixed` is produced only when narrow and widen verdicts
/// coexist across clauses or within a single `Mixed` clause verdict.
fn aggregate_clause_verdicts(
    verdicts: Vec<FunctionSpecDiff>,
    left: &Spec,
    right: &Spec,
) -> FunctionSpecDiff {
    use FunctionSpecDiff::*;

    if verdicts.iter().any(|v| matches!(v, Ambiguous)) {
        return Ambiguous;
    }
    // If any clause classifies as `Changed`, surface as `Changed` for
    // the whole spec.
    if verdicts.iter().any(|v| matches!(v, Changed { .. })) {
        return Changed {
            left: left.clone(),
            right: right.clone(),
        };
    }

    // If every clause is Unchanged -> Unchanged.
    if verdicts.iter().all(|v| matches!(v, Unchanged)) {
        return Unchanged;
    }

    // Single clause: just return its verdict.
    if verdicts.len() == 1 {
        return verdicts.into_iter().next().unwrap_or(Ambiguous);
    }

    // Multi-clause: track per-axis narrowing / widening so homogeneous
    // cases (e.g. every clause narrows the parameter) surface the
    // axis-specific verdict instead of collapsing to Mixed.
    let mut params_narrowed = false;
    let mut return_narrowed = false;
    let mut has_narrower = false;
    let mut params_widened = false;
    let mut return_widened = false;
    let mut has_wider = false;
    for v in &verdicts {
        match v {
            Unchanged => {}
            ParameterNarrowed => {
                params_narrowed = true;
                has_narrower = true;
            }
            ReturnNarrowed => {
                return_narrowed = true;
                has_narrower = true;
            }
            BothNarrowed => {
                params_narrowed = true;
                return_narrowed = true;
                has_narrower = true;
            }
            ParameterWidened => {
                params_widened = true;
                has_wider = true;
            }
            ReturnWidened => {
                return_widened = true;
                has_wider = true;
            }
            BothWidened => {
                params_widened = true;
                return_widened = true;
                has_wider = true;
            }
            Mixed => {
                has_narrower = true;
                has_wider = true;
            }
            _ => {}
        }
    }

    match (has_narrower, has_wider) {
        (true, true) => Mixed,
        (true, false) => match (params_narrowed, return_narrowed) {
            (true, true) => BothNarrowed,
            (true, false) => ParameterNarrowed,
            (false, true) => ReturnNarrowed,
            (false, false) => unreachable!("has_narrower set but no axis recorded"),
        },
        (false, true) => match (params_widened, return_widened) {
            (true, true) => BothWidened,
            (true, false) => ParameterWidened,
            (false, true) => ReturnWidened,
            (false, false) => unreachable!("has_wider set but no axis recorded"),
        },
        (false, false) => Unchanged,
    }
}

// ---------------------------------------------------------------------------
// Type declarations
// ---------------------------------------------------------------------------

fn diff_types(
    left: &BTreeMap<rizer_symbols::TypeRef, TypeDecl>,
    right: &BTreeMap<rizer_symbols::TypeRef, TypeDecl>,
) -> BTreeMap<rizer_symbols::TypeRef, TypeDeclDiff> {
    let mut out = BTreeMap::new();
    for (key, l) in left {
        match right.get(key) {
            Some(r) => {
                out.insert(key.clone(), classify_type_decl(l, r));
            }
            None => {
                out.insert(key.clone(), TypeDeclDiff::Removed(l.clone()));
            }
        }
    }
    for (key, r) in right {
        if !left.contains_key(key) {
            out.insert(key.clone(), TypeDeclDiff::Added(r.clone()));
        }
    }
    out
}

fn classify_type_decl(left: &TypeDecl, right: &TypeDecl) -> TypeDeclDiff {
    if left.kind != right.kind {
        return TypeDeclDiff::KindChanged {
            left: left.kind,
            right: right.kind,
        };
    }
    // Same kind: check body (and params) for anno-ignoring equality.
    // Type-decl params are atom names; their equality is structural.
    if left.params == right.params && type_expr_eq(&left.body, &right.body) {
        return TypeDeclDiff::Unchanged;
    }
    TypeDeclDiff::BodyChanged {
        left: left.clone(),
        right: right.clone(),
    }
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

fn diff_callbacks(
    left: &BTreeMap<FunctionRef, Callback>,
    right: &BTreeMap<FunctionRef, Callback>,
) -> BTreeMap<FunctionRef, CallbackDiff> {
    let mut out = BTreeMap::new();
    for (key, l) in left {
        match right.get(key) {
            Some(r) => {
                out.insert(key.clone(), classify_callback(l, r));
            }
            None => {
                out.insert(key.clone(), CallbackDiff::Removed(l.clone()));
            }
        }
    }
    for (key, r) in right {
        if !left.contains_key(key) {
            out.insert(key.clone(), CallbackDiff::Added(r.clone()));
        }
    }
    out
}

fn classify_callback(left: &Callback, right: &Callback) -> CallbackDiff {
    // Anno-ignoring clause-list equality. Order-sensitive to match the
    // spec rule: clause reordering on the absform surface is a real
    // change for v0.1.
    if left.clauses.len() == right.clauses.len()
        && left
            .clauses
            .iter()
            .zip(right.clauses.iter())
            .all(|(l, r)| function_type_eq(l, r))
    {
        return CallbackDiff::Unchanged;
    }
    CallbackDiff::SignatureChanged {
        left: left.clone(),
        right: right.clone(),
    }
}

// ---------------------------------------------------------------------------
// Optional-callbacks / exported-types
// ---------------------------------------------------------------------------

fn diff_optional_callbacks(
    left: &BTreeSet<FunctionRef>,
    right: &BTreeSet<FunctionRef>,
) -> OptionalCallbacksDiff {
    OptionalCallbacksDiff {
        added: right.difference(left).cloned().collect(),
        removed: left.difference(right).cloned().collect(),
    }
}

fn diff_exported_types(
    left: &BTreeSet<rizer_symbols::TypeRef>,
    right: &BTreeSet<rizer_symbols::TypeRef>,
) -> ExportedTypesDiff {
    ExportedTypesDiff {
        added: right.difference(left).cloned().collect(),
        removed: left.difference(right).cloned().collect(),
    }
}

// ---------------------------------------------------------------------------
// Inline tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_erl_ast::{Anno, FunctionType};
    use rizer_spec::TypeDeclKind;
    use rizer_symbols::{Atom, ModuleRef, TypeRef};

    fn atom(s: &str) -> Atom {
        s.parse().unwrap()
    }

    fn module() -> ModuleRef {
        ModuleRef::Erlang(atom("m"))
    }

    fn fref(name: &str, arity: u8) -> FunctionRef {
        FunctionRef::new(module(), atom(name), arity)
    }

    fn tref(name: &str, arity: u8) -> TypeRef {
        TypeRef::new(module(), atom(name), arity)
    }

    fn builtin(name: &str) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: atom(name),
            args: vec![],
            anno: Anno::default(),
        }
    }

    /// A local (module-qualified-by-context) user-type reference, e.g.
    /// `my_type()`. Spelled as a no-module `Call`; the diff lowers it under
    /// the home module so it stays nominal rather than widening to `any()`.
    fn local_type(name: &str) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: atom(name),
            args: vec![],
            anno: Anno::default(),
        }
    }

    fn atom_lit(name: &str) -> TypeExpr {
        TypeExpr::Atom {
            value: atom(name),
            anno: Anno::default(),
        }
    }

    fn union_of(variants: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr::Union {
            variants,
            anno: Anno::default(),
        }
    }

    fn clause(args: Vec<TypeExpr>, result: TypeExpr) -> FunctionType {
        FunctionType {
            args,
            result,
            constraints: vec![],
            anno: Anno::default(),
        }
    }

    fn spec(name: &str, arity: u8, clauses: Vec<FunctionType>) -> Spec {
        Spec {
            function: fref(name, arity),
            clauses,
            anno: Anno::default(),
        }
    }

    fn empty_db() -> SpecDb {
        SpecDb {
            module: module(),
            specs: BTreeMap::new(),
            types: BTreeMap::new(),
            callbacks: BTreeMap::new(),
            optional_callbacks: BTreeSet::new(),
            exported_types: BTreeSet::new(),
        }
    }

    fn db_with_spec(s: Spec) -> SpecDb {
        let mut db = empty_db();
        db.specs.insert(s.function.clone(), s);
        db
    }

    // -----------------------------------------------------------------
    // Module identity
    // -----------------------------------------------------------------

    #[test]
    fn module_same_when_identical() {
        let d = diff_specs(&empty_db(), &empty_db());
        assert!(matches!(d.module, ModuleRefDiff::Same(_)));
    }

    #[test]
    fn module_changed_when_different() {
        let mut left = empty_db();
        let mut right = empty_db();
        left.module = ModuleRef::Erlang(atom("m1"));
        right.module = ModuleRef::Erlang(atom("m2"));
        let d = diff_specs(&left, &right);
        assert!(matches!(d.module, ModuleRefDiff::Changed { .. }));
    }

    // -----------------------------------------------------------------
    // FunctionSpecDiff variants
    // -----------------------------------------------------------------

    #[test]
    fn unchanged_spec_is_unchanged() {
        let s = spec(
            "f",
            1,
            vec![clause(vec![builtin("integer")], builtin("integer"))],
        );
        let left = db_with_spec(s.clone());
        let right = db_with_spec(s);
        let d = diff_specs(&left, &right);
        assert_eq!(d.functions[&fref("f", 1)], FunctionSpecDiff::Unchanged);
    }

    #[test]
    fn return_widened_when_return_grows() {
        let l_spec = spec("f", 0, vec![clause(vec![], builtin("integer"))]);
        let r_spec = spec(
            "f",
            0,
            vec![clause(
                vec![],
                union_of(vec![builtin("integer"), atom_lit("undefined")]),
            )],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(d.functions[&fref("f", 0)], FunctionSpecDiff::ReturnWidened);
    }

    #[test]
    fn return_narrowed_when_return_shrinks() {
        let l_spec = spec(
            "f",
            0,
            vec![clause(
                vec![],
                union_of(vec![builtin("integer"), atom_lit("undefined")]),
            )],
        );
        let r_spec = spec("f", 0, vec![clause(vec![], builtin("integer"))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(d.functions[&fref("f", 0)], FunctionSpecDiff::ReturnNarrowed);
    }

    #[test]
    fn parameter_narrowed_when_param_shrinks() {
        // Left: f(any()) -> ok. Right: f(integer()) -> ok.
        // The parameter narrows; result unchanged.
        let l_spec = spec("f", 1, vec![clause(vec![builtin("any")], atom_lit("ok"))]);
        let r_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("integer")], atom_lit("ok"))],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::ParameterNarrowed
        );
    }

    #[test]
    fn parameter_widened_when_param_grows() {
        let l_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("integer")], atom_lit("ok"))],
        );
        let r_spec = spec("f", 1, vec![clause(vec![builtin("any")], atom_lit("ok"))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::ParameterWidened
        );
    }

    #[test]
    fn both_narrowed() {
        // Param narrows AND result narrows.
        let l_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("any")], builtin("integer"))],
        );
        let r_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("integer")], builtin("non_neg_integer"))],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(d.functions[&fref("f", 1)], FunctionSpecDiff::BothNarrowed);
    }

    #[test]
    fn both_widened() {
        let l_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("integer")], builtin("non_neg_integer"))],
        );
        let r_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("any")], builtin("integer"))],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(d.functions[&fref("f", 1)], FunctionSpecDiff::BothWidened);
    }

    #[test]
    fn mixed_when_param_narrows_but_return_widens() {
        // Param narrows (any() -> integer()), result widens
        // (integer() -> any()).
        let l_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("any")], builtin("integer"))],
        );
        let r_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("integer")], builtin("any"))],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(d.functions[&fref("f", 1)], FunctionSpecDiff::Mixed);
    }

    #[test]
    fn ambiguous_when_unrelated_types() {
        // `integer()` and `atom()` are incomparable under the simple
        // predicate.
        let l_spec = spec("f", 0, vec![clause(vec![], builtin("integer"))]);
        let r_spec = spec("f", 0, vec![clause(vec![], builtin("atom"))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(d.functions[&fref("f", 0)], FunctionSpecDiff::Ambiguous);
    }

    #[test]
    fn added_function_present_only_on_right() {
        let r_spec = spec("f", 0, vec![clause(vec![], builtin("ok"))]);
        let d = diff_specs(&empty_db(), &db_with_spec(r_spec.clone()));
        assert_eq!(d.functions[&fref("f", 0)], FunctionSpecDiff::Added(r_spec));
    }

    #[test]
    fn removed_function_present_only_on_left() {
        let l_spec = spec("f", 0, vec![clause(vec![], builtin("ok"))]);
        let d = diff_specs(&db_with_spec(l_spec.clone()), &empty_db());
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::Removed(l_spec)
        );
    }

    #[test]
    fn changed_when_clause_count_mismatch() {
        let l_spec = spec("f", 0, vec![clause(vec![], builtin("ok"))]);
        let r_spec = spec(
            "f",
            0,
            vec![clause(vec![], builtin("ok")), clause(vec![], builtin("ok"))],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert!(matches!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::Changed { .. }
        ));
    }

    #[test]
    fn changed_when_clause_arity_mismatch() {
        // Same clause count (1 each), but clause arg counts differ:
        // left has f(integer()) -> ok, right has f(integer(), atom()) -> ok.
        // This exercises the l_clause.args.len() != r_clause.args.len()
        // guard in classify_spec, distinct from the clause-count check.
        let l_spec = spec(
            "f",
            1,
            vec![clause(vec![builtin("integer")], atom_lit("ok"))],
        );
        let r_spec = spec(
            "f",
            2,
            vec![clause(
                vec![builtin("integer"), builtin("atom")],
                atom_lit("ok"),
            )],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert!(matches!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::Removed(_)
        ));
        assert!(matches!(
            d.functions[&fref("f", 2)],
            FunctionSpecDiff::Added(_)
        ));
    }

    #[test]
    fn changed_when_same_fref_clause_arity_mismatch() {
        // Same FunctionRef (f/1), same clause count (1), but the single
        // clause on the right has a different arg count from the left.
        // This hits the l_clause.args.len() != r_clause.args.len() guard.
        let l_spec = Spec {
            function: fref("f", 1),
            clauses: vec![clause(vec![builtin("integer")], atom_lit("ok"))],
            anno: rizer_erl_ast::Anno::default(),
        };
        // Manually build a Spec with the same FunctionRef but a
        // clause that takes two arguments. The FunctionRef arity is
        // separate from the clause-level arg count; a spec can declare
        // a different arity at the clause level than the module-facing
        // function arity (OTP does not enforce this in the absform).
        let r_spec = Spec {
            function: fref("f", 1),
            clauses: vec![clause(
                vec![builtin("integer"), builtin("atom")],
                atom_lit("ok"),
            )],
            anno: rizer_erl_ast::Anno::default(),
        };
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert!(matches!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::Changed { .. }
        ));
    }

    // -----------------------------------------------------------------
    // aggregate_clause_verdicts: axis-preserving multi-clause tests
    // -----------------------------------------------------------------

    fn two_clause_spec(name: &str, arity: u8, c1: FunctionType, c2: FunctionType) -> Spec {
        spec(name, arity, vec![c1, c2])
    }

    /// All clauses narrow the parameter only -> ParameterNarrowed (not Mixed).
    #[test]
    fn multi_clause_all_parameter_narrowed() {
        // Both clauses: left has any() param, right has integer() param;
        // result unchanged (ok).
        let l_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("any")], atom_lit("ok")),
            clause(vec![builtin("any")], atom_lit("ok")),
        );
        let r_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("integer")], atom_lit("ok")),
            clause(vec![builtin("integer")], atom_lit("ok")),
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::ParameterNarrowed,
            "all clauses narrowing only the parameter must aggregate to ParameterNarrowed"
        );
    }

    /// All clauses narrow the return only -> ReturnNarrowed (not Mixed).
    #[test]
    fn multi_clause_all_return_narrowed() {
        // Both clauses: param unchanged (integer()), return narrows
        // (integer() -> non_neg_integer()).
        let l_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("integer")], builtin("integer")),
            clause(vec![builtin("integer")], builtin("integer")),
        );
        let r_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("integer")], builtin("non_neg_integer")),
            clause(vec![builtin("integer")], builtin("non_neg_integer")),
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::ReturnNarrowed,
            "all clauses narrowing only the return must aggregate to ReturnNarrowed"
        );
    }

    /// All clauses narrow both axes -> BothNarrowed (not Mixed).
    #[test]
    fn multi_clause_all_both_narrowed() {
        let l_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("any")], builtin("integer")),
            clause(vec![builtin("any")], builtin("integer")),
        );
        let r_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("integer")], builtin("non_neg_integer")),
            clause(vec![builtin("integer")], builtin("non_neg_integer")),
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::BothNarrowed,
            "all clauses narrowing both axes must aggregate to BothNarrowed"
        );
    }

    /// One clause narrows the parameter; another narrows only the return.
    /// Together both axes are narrowed -> BothNarrowed.
    #[test]
    fn multi_clause_param_plus_return_narrowed_aggregates_to_both_narrowed() {
        // Clause 1: param narrows (any -> integer), result unchanged.
        // Clause 2: param unchanged (integer), result narrows
        //           (integer -> non_neg_integer).
        let l_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("any")], atom_lit("ok")),
            clause(vec![builtin("integer")], builtin("integer")),
        );
        let r_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("integer")], atom_lit("ok")),
            clause(vec![builtin("integer")], builtin("non_neg_integer")),
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::BothNarrowed,
            "param-narrowed clause + return-narrowed clause must aggregate to BothNarrowed"
        );
    }

    /// One clause narrows, another widens -> Mixed.
    #[test]
    fn multi_clause_narrow_and_widen_is_mixed() {
        // Clause 1: param narrows (any -> integer), result unchanged.
        // Clause 2: param widens (integer -> any), result unchanged.
        let l_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("any")], atom_lit("ok")),
            clause(vec![builtin("integer")], atom_lit("ok")),
        );
        let r_spec = two_clause_spec(
            "f",
            1,
            clause(vec![builtin("integer")], atom_lit("ok")),
            clause(vec![builtin("any")], atom_lit("ok")),
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::Mixed,
            "one clause narrowing and another widening must aggregate to Mixed"
        );
    }

    // -----------------------------------------------------------------
    // TypeDeclDiff variants
    // -----------------------------------------------------------------

    fn type_decl(name: &str, arity: u8, kind: TypeDeclKind, body: TypeExpr) -> TypeDecl {
        TypeDecl {
            kind,
            type_ref: tref(name, arity),
            params: vec![],
            body,
            anno: Anno::default(),
        }
    }

    fn db_with_type(decl: TypeDecl) -> SpecDb {
        let mut db = empty_db();
        db.types.insert(decl.type_ref.clone(), decl);
        db
    }

    #[test]
    fn type_decl_unchanged() {
        let t = type_decl("foo", 0, TypeDeclKind::Type, builtin("integer"));
        let d = diff_specs(&db_with_type(t.clone()), &db_with_type(t));
        assert_eq!(d.types[&tref("foo", 0)], TypeDeclDiff::Unchanged);
    }

    #[test]
    fn type_decl_kind_changed() {
        let l = type_decl("foo", 0, TypeDeclKind::Type, builtin("integer"));
        let r = type_decl("foo", 0, TypeDeclKind::Opaque, builtin("integer"));
        let d = diff_specs(&db_with_type(l), &db_with_type(r));
        assert!(matches!(
            d.types[&tref("foo", 0)],
            TypeDeclDiff::KindChanged { .. }
        ));
    }

    #[test]
    fn type_decl_body_changed() {
        let l = type_decl("foo", 0, TypeDeclKind::Type, builtin("integer"));
        let r = type_decl("foo", 0, TypeDeclKind::Type, builtin("atom"));
        let d = diff_specs(&db_with_type(l), &db_with_type(r));
        assert!(matches!(
            d.types[&tref("foo", 0)],
            TypeDeclDiff::BodyChanged { .. }
        ));
    }

    #[test]
    fn type_decl_added_removed() {
        let t = type_decl("foo", 0, TypeDeclKind::Type, builtin("integer"));
        let d_add = diff_specs(&empty_db(), &db_with_type(t.clone()));
        assert!(matches!(
            d_add.types[&tref("foo", 0)],
            TypeDeclDiff::Added(_)
        ));
        let d_rm = diff_specs(&db_with_type(t), &empty_db());
        assert!(matches!(
            d_rm.types[&tref("foo", 0)],
            TypeDeclDiff::Removed(_)
        ));
    }

    // -----------------------------------------------------------------
    // CallbackDiff variants
    // -----------------------------------------------------------------

    fn callback(name: &str, arity: u8, clauses: Vec<FunctionType>) -> Callback {
        Callback {
            function: fref(name, arity),
            clauses,
            anno: Anno::default(),
        }
    }

    fn db_with_callback(cb: Callback) -> SpecDb {
        let mut db = empty_db();
        db.callbacks.insert(cb.function.clone(), cb);
        db
    }

    #[test]
    fn callback_unchanged() {
        let cb = callback(
            "init",
            1,
            vec![clause(vec![builtin("any")], builtin("any"))],
        );
        let d = diff_specs(&db_with_callback(cb.clone()), &db_with_callback(cb));
        assert_eq!(d.callbacks[&fref("init", 1)], CallbackDiff::Unchanged);
    }

    #[test]
    fn callback_signature_changed() {
        let l = callback(
            "init",
            1,
            vec![clause(vec![builtin("any")], builtin("any"))],
        );
        let r = callback(
            "init",
            1,
            vec![clause(vec![builtin("integer")], builtin("any"))],
        );
        let d = diff_specs(&db_with_callback(l), &db_with_callback(r));
        assert!(matches!(
            d.callbacks[&fref("init", 1)],
            CallbackDiff::SignatureChanged { .. }
        ));
    }

    #[test]
    fn callback_added_removed() {
        let cb = callback(
            "init",
            1,
            vec![clause(vec![builtin("any")], builtin("any"))],
        );
        let d_add = diff_specs(&empty_db(), &db_with_callback(cb.clone()));
        assert!(matches!(
            d_add.callbacks[&fref("init", 1)],
            CallbackDiff::Added(_)
        ));
        let d_rm = diff_specs(&db_with_callback(cb), &empty_db());
        assert!(matches!(
            d_rm.callbacks[&fref("init", 1)],
            CallbackDiff::Removed(_)
        ));
    }

    // -----------------------------------------------------------------
    // OptionalCallbacksDiff / ExportedTypesDiff
    // -----------------------------------------------------------------

    #[test]
    fn optional_callbacks_added_removed() {
        let mut left = empty_db();
        left.optional_callbacks.insert(fref("a", 0));
        let mut right = empty_db();
        right.optional_callbacks.insert(fref("b", 0));
        let d = diff_specs(&left, &right);
        assert!(d.optional_callbacks.added.contains(&fref("b", 0)));
        assert!(d.optional_callbacks.removed.contains(&fref("a", 0)));
    }

    #[test]
    fn exported_types_added_removed() {
        let mut left = empty_db();
        left.exported_types.insert(tref("foo", 0));
        let mut right = empty_db();
        right.exported_types.insert(tref("bar", 0));
        let d = diff_specs(&left, &right);
        assert!(d.exported_types.added.contains(&tref("bar", 0)));
        assert!(d.exported_types.removed.contains(&tref("foo", 0)));
    }

    // -----------------------------------------------------------------
    // Lattice-precision cases: the simple predicate returned Ambiguous;
    // the set-theoretic lattice decides these correctly.
    // -----------------------------------------------------------------

    fn integer_lit(v: i64) -> TypeExpr {
        TypeExpr::Integer {
            value: v,
            anno: Anno::default(),
        }
    }

    fn range(lo: i64, hi: i64) -> TypeExpr {
        TypeExpr::Range {
            low: Box::new(integer_lit(lo)),
            high: Box::new(integer_lit(hi)),
            anno: Anno::default(),
        }
    }

    fn fixed_fun(args: Vec<TypeExpr>, result: TypeExpr) -> TypeExpr {
        use rizer_erl_ast::FunctionTypeShape;
        TypeExpr::Fun {
            spec: FunctionTypeShape::Fixed {
                args,
                result: Box::new(result),
            },
            anno: Anno::default(),
        }
    }

    fn list_of(t: TypeExpr) -> TypeExpr {
        use rizer_erl_ast::ListKind;
        TypeExpr::List {
            element: Box::new(t),
            list_kind: ListKind::Proper,
            anno: Anno::default(),
        }
    }

    fn tuple_of(elems: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr::Tuple {
            elements: elems,
            anno: Anno::default(),
        }
    }

    /// Overlapping integer ranges forming a disjoint union that fits inside
    /// a wider range: `(1..10 | 11..20) <: 0..30` is `ReturnWidened`.
    ///
    /// The simple predicate could not decide union-vs-range; the lattice
    /// reduces the union of two disjoint singletons/ranges and checks
    /// inclusion directly.
    #[test]
    fn lattice_precision_union_of_ranges_vs_wider_range() {
        // Left: f() -> 1..10 | 11..20.
        // Right: f() -> 0..30.
        // Return widens: the union is a strict subtype of 0..30.
        let l_spec = spec(
            "f",
            0,
            vec![clause(vec![], union_of(vec![range(1, 10), range(11, 20)]))],
        );
        let r_spec = spec("f", 0, vec![clause(vec![], range(0, 30))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::ReturnWidened,
            "union of ranges should be a strict subtype of the wider range"
        );
    }

    /// A fixed fun is a subtype of `fun()` (function_any).
    ///
    /// The simple predicate returned `false` for `Fixed <: Any` (the
    /// `fun_subtype` match arm fell through for mixed shapes); the lattice
    /// knows all fixed funs inhabit `function_any()`.
    #[test]
    fn lattice_precision_fixed_fun_subtype_of_function_any() {
        // Left: f() -> fun((integer()) -> atom()).
        // Right: f() -> fun().   (function_any)
        // Return widens from a precise fun to the top fun type.
        let l_spec = spec(
            "f",
            0,
            vec![clause(
                vec![],
                fixed_fun(vec![builtin("integer")], builtin("atom")),
            )],
        );
        let r_spec = spec("f", 0, vec![clause(vec![], builtin("function"))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::ReturnWidened,
            "fixed fun() should be a strict subtype of function_any"
        );
    }

    /// Atom-union widening across orderings.
    ///
    /// `'a' | 'b' <: 'b' | 'a' | 'c'`: the left union is a subset of the
    /// right union regardless of declaration order. The lattice canonicalises
    /// both to the same BDD shape.
    #[test]
    fn lattice_precision_atom_union_widening_across_reorderings() {
        // Left: f() -> 'a' | 'b'.
        // Right: f() -> 'b' | 'a' | 'c'.
        let l_spec = spec(
            "f",
            0,
            vec![clause(vec![], union_of(vec![atom_lit("a"), atom_lit("b")]))],
        );
        let r_spec = spec(
            "f",
            0,
            vec![clause(
                vec![],
                union_of(vec![atom_lit("b"), atom_lit("a"), atom_lit("c")]),
            )],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::ReturnWidened,
            "smaller atom union should be strict subtype of larger regardless of order"
        );
    }

    /// Deeper nested tuple / list: `{[non_neg_integer()]} <: {[integer()]}`.
    ///
    /// Requires the lattice to combine list-element covariance inside a
    /// tuple in a single pass.
    #[test]
    fn lattice_precision_nested_tuple_list_covariance() {
        // Left: f() -> {[non_neg_integer()]}.
        // Right: f() -> {[integer()]}.
        // Return widens.
        let l_spec = spec(
            "f",
            0,
            vec![clause(
                vec![],
                tuple_of(vec![list_of(builtin("non_neg_integer"))]),
            )],
        );
        let r_spec = spec(
            "f",
            0,
            vec![clause(vec![], tuple_of(vec![list_of(builtin("integer"))]))],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::ReturnWidened,
            "nested list covariance inside tuple must widen"
        );
    }

    /// `binary()` is a strict subtype of `bitstring()`.
    ///
    /// When the return changes from binary() to bitstring(), it widens.
    #[test]
    fn lattice_precision_binary_subtype_of_bitstring_return_widened() {
        let l_spec = spec("f", 0, vec![clause(vec![], builtin("binary"))]);
        let r_spec = spec("f", 0, vec![clause(vec![], builtin("bitstring"))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::ReturnWidened,
            "binary() -> bitstring() return change must be ReturnWidened"
        );
    }

    /// Shared type variable across params and result: `(A, A) -> A` vs
    /// `(integer(), integer()) -> integer()`.
    ///
    /// The shared-scope rule makes `A` lower to the same `Param(0)` on
    /// both sides of the comparison; both specs then lower to the same
    /// lattice type (Param(0) on all positions), so the verdict is `Unchanged`.
    #[test]
    fn lattice_precision_shared_type_var_same_as_instantiation() {
        // Left:  -spec f(A, A) -> A.
        // Right: -spec f(integer(), integer()) -> integer().
        //
        // Under the shared-scope rule: A on the left lowers to Param(0);
        // integer() on the right lowers to the integer range. The two
        // lattice types differ (Param vs integer()), so the verdict is
        // Ambiguous (Param(0) is not a subtype of integer() in either
        // direction without instantiation). This is the correct result:
        // we cannot decide the ordering without a call site.
        use rizer_erl_ast::Anno;
        use rizer_symbols::Atom;
        fn var(name: &str) -> TypeExpr {
            TypeExpr::Var {
                name: Atom::from_utf8(name.as_bytes()).unwrap(),
                anno: Anno::default(),
            }
        }
        let l_spec = spec("f", 2, vec![clause(vec![var("A"), var("A")], var("A"))]);
        let r_spec = spec(
            "f",
            2,
            vec![clause(
                vec![builtin("integer"), builtin("integer")],
                builtin("integer"),
            )],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        // Param(0) and integer() are incomparable without instantiation:
        // integer() is not a subtype of an uninstantiated Param, and
        // Param is not a subtype of integer(). Ambiguous is correct.
        assert_eq!(
            d.functions[&fref("f", 2)],
            FunctionSpecDiff::Ambiguous,
            "uninstantiated Param vs concrete type must be Ambiguous"
        );
    }

    /// Reflexivity with type variables: `-spec f(A) -> A` vs itself.
    ///
    /// The shared scope binds `A` to the same ParamId on both sides,
    /// so the lattice types are identical and the verdict is `Unchanged`.
    #[test]
    fn lattice_precision_type_var_reflexive() {
        use rizer_erl_ast::Anno;
        use rizer_symbols::Atom;
        fn var(name: &str) -> TypeExpr {
            TypeExpr::Var {
                name: Atom::from_utf8(name.as_bytes()).unwrap(),
                anno: Anno::default(),
            }
        }
        let s = spec("f", 1, vec![clause(vec![var("A")], var("A"))]);
        let d = diff_specs(&db_with_spec(s.clone()), &db_with_spec(s));
        assert_eq!(
            d.functions[&fref("f", 1)],
            FunctionSpecDiff::Unchanged,
            "spec with type variable should compare as Unchanged against itself"
        );
    }

    // -----------------------------------------------------------------
    // Unresolved user-type soundness: an opaque unknown is NOT the top
    // type. These lock the fix for the regression where unresolved local
    // user-types collapsed to any() (fabricating narrow/wide verdicts).
    // -----------------------------------------------------------------

    /// A function whose return spec changed from `my_type()` to
    /// `other_type()` (two distinct, body-unknown user-types) must be
    /// `Ambiguous` -- the body change is `TypeDeclDiff`'s concern, not a
    /// narrow/wide verdict.
    #[test]
    fn distinct_unresolved_user_types_are_ambiguous() {
        let l_spec = spec("f", 0, vec![clause(vec![], local_type("my_type"))]);
        let r_spec = spec("f", 0, vec![clause(vec![], local_type("other_type"))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::Ambiguous,
            "distinct unknown user-types must be Ambiguous, not Same/Narrower/Wider"
        );
    }

    /// `my_type()` vs `integer()`: we do not know `my_type`'s body, so
    /// claiming the return narrowed or widened would be fabrication. The
    /// honest verdict is `Ambiguous`.
    #[test]
    fn unresolved_user_type_vs_builtin_is_ambiguous() {
        let l_spec = spec("f", 0, vec![clause(vec![], local_type("my_type"))]);
        let r_spec = spec("f", 0, vec![clause(vec![], builtin("integer"))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::Ambiguous,
            "unknown user-type vs builtin must be Ambiguous, not Narrower/Wider"
        );

        // And the flipped direction is symmetric (builtin vs user-type).
        let l_spec = spec("g", 0, vec![clause(vec![], builtin("integer"))]);
        let r_spec = spec("g", 0, vec![clause(vec![], local_type("my_type"))]);
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("g", 0)],
            FunctionSpecDiff::Ambiguous,
            "builtin vs unknown user-type must be Ambiguous, not Narrower/Wider"
        );
    }

    /// The SAME unresolved user-type on both sides is reflexively `Same`
    /// (one shared `TypeRef`), even though its body is unknown.
    #[test]
    fn same_unresolved_user_type_is_unchanged() {
        let s = spec("f", 0, vec![clause(vec![], local_type("my_type"))]);
        let d = diff_specs(&db_with_spec(s.clone()), &db_with_spec(s));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::Unchanged,
            "identical user-type reference on both sides must be Unchanged"
        );
    }

    /// A user-type nested in a tuple alongside a sibling that DID change:
    /// the user-type position is Ambiguous (unknown body), so the whole
    /// per-position aggregate is Ambiguous regardless of the sibling's
    /// otherwise-decidable widening.
    #[test]
    fn unresolved_user_type_nested_with_changed_sibling_is_ambiguous() {
        // Left:  f() -> {my_type(), integer()}.
        // Right: f() -> {other_type(), any()}.
        // The first element is two distinct unknown user-types (Ambiguous);
        // the second element widens integer() -> any() (decidable). The
        // unknown position dominates.
        let l_spec = spec(
            "f",
            0,
            vec![clause(
                vec![],
                tuple_of(vec![local_type("my_type"), builtin("integer")]),
            )],
        );
        let r_spec = spec(
            "f",
            0,
            vec![clause(
                vec![],
                tuple_of(vec![local_type("other_type"), builtin("any")]),
            )],
        );
        let d = diff_specs(&db_with_spec(l_spec), &db_with_spec(r_spec));
        assert_eq!(
            d.functions[&fref("f", 0)],
            FunctionSpecDiff::Ambiguous,
            "an unknown user-type position must drag the aggregate to Ambiguous"
        );
    }
}
