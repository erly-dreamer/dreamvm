//! Walk two [`SpecDb`] values once and produce a [`SpecDiff`].
//!
//! Total over both inputs. No errors: by construction-time both inputs
//! were valid (rizer-spec's `from_forms` is `Result`-validated), so
//! the diff itself cannot fail. Each axis is computed independently.

use std::collections::{BTreeMap, BTreeSet};

use rizer_erl_ast::TypeExpr;
use rizer_spec::{Callback, Spec, SpecDb, TypeDecl};
use rizer_symbols::FunctionRef;

use crate::equality::{function_type_eq, type_expr_eq};
use crate::subtype::is_subtype;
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

    SpecDiff {
        module,
        functions: diff_functions(&left.specs, &right.specs),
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

fn compare(left: &TypeExpr, right: &TypeExpr) -> Comparison {
    if type_expr_eq(left, right) {
        return Comparison::Same;
    }
    let l_in_r = is_subtype(left, right);
    let r_in_l = is_subtype(right, left);
    match (l_in_r, r_in_l) {
        (true, true) => Comparison::Same,
        (true, false) => Comparison::Wider,
        (false, true) => Comparison::Narrower,
        (false, false) => Comparison::Incomparable,
    }
}

// ---------------------------------------------------------------------------
// Functions / specs
// ---------------------------------------------------------------------------

fn diff_functions(
    left: &BTreeMap<FunctionRef, Spec>,
    right: &BTreeMap<FunctionRef, Spec>,
) -> BTreeMap<FunctionRef, FunctionSpecDiff> {
    let mut out = BTreeMap::new();
    for (key, l) in left {
        match right.get(key) {
            Some(r) => {
                out.insert(key.clone(), classify_spec(l, r));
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
fn classify_spec(left: &Spec, right: &Spec) -> FunctionSpecDiff {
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
        clause_verdicts.push(classify_clause(l_clause, r_clause));
    }

    aggregate_clause_verdicts(clause_verdicts, left, right)
}

/// Single-clause classification: walk each parameter pair plus the
/// result, then aggregate per the scope-doc matrix.
fn classify_clause(
    l_clause: &rizer_erl_ast::FunctionType,
    r_clause: &rizer_erl_ast::FunctionType,
) -> FunctionSpecDiff {
    let param_verdicts: Vec<Comparison> = l_clause
        .args
        .iter()
        .zip(r_clause.args.iter())
        .map(|(l, r)| compare(l, r))
        .collect();
    let result_verdict = compare(&l_clause.result, &r_clause.result);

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
/// v0.1 rule: any clause Ambiguous -> overall Ambiguous; otherwise
/// take the most-pessimistic verdict across clauses. If clauses
/// disagree on the narrow / widen axis (one Narrower, one Wider)
/// -> Mixed. If every clause is Unchanged -> Unchanged.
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

    // Multi-clause: detect homogeneous narrow / widen verdicts.
    let mut has_narrower = false;
    let mut has_wider = false;
    for v in &verdicts {
        match v {
            Unchanged => {}
            ParameterNarrowed | ReturnNarrowed | BothNarrowed => has_narrower = true,
            ParameterWidened | ReturnWidened | BothWidened => has_wider = true,
            Mixed => {
                has_narrower = true;
                has_wider = true;
            }
            _ => {}
        }
    }

    match (has_narrower, has_wider) {
        (true, true) => Mixed,
        // For homogeneous narrowing across clauses, fall back to Mixed
        // because the narrowing axis (parameter vs return vs both) may
        // differ between clauses; surfacing one specific axis would be
        // misleading. v0.1 takes the conservative verdict.
        (true, false) => Mixed,
        (false, true) => Mixed,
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
}
