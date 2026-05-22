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
//!    lowered argument types and return type. `when` constraints bind
//!    their variables to `ParamId`s before the clause's fun is lowered.
//!
//! Local type references inside a body / spec resolve against the
//! enclosing module: an unrecognised local `Call` lowers to a
//! `user_type` -- or `opaque`, if the referenced declaration is
//! `-opaque` -- over the module's own `TypeRef`, not to `any()`.

use std::collections::{BTreeMap, BTreeSet};

use rizer_erl_ast::{FunctionType, TypeConstraint, TypeExpr};
use rizer_spec::{SpecDb, TypeDeclKind};
use rizer_symbols::{FunctionRef, TypeRef};
use rizer_types::{Type, TypeCtx};

use crate::lower::{LocalScope, lower_type_expr_in};
use crate::scope::TypeParamScope;

/// A lowered `-spec` / `-callback`: one [`LoweredClause`] per
/// `;`-separated clause. The structured form (not a collapsed
/// `function()` type) is what inference and the stdlib generator both
/// want.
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
/// specs and callbacks. Type / opaque bodies are registered into the
/// caller's [`TypeCtx`] as a side effect of [`lower_spec_db`]; they are
/// not surfaced here (the ctx body table owns them).
#[derive(Debug, Clone, PartialEq)]
pub struct LoweredSpecs {
    /// Lowered `-spec` declarations, keyed by the function they specify.
    pub specs: BTreeMap<FunctionRef, LoweredSpec>,
    /// Lowered `-callback` declarations, keyed by the callback function.
    pub callbacks: BTreeMap<FunctionRef, LoweredSpec>,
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
    let local_types: BTreeSet<TypeRef> = specs.types.keys().cloned().collect();
    let opaque_locals: BTreeSet<TypeRef> = specs
        .types
        .iter()
        .filter(|(_, decl)| decl.kind == TypeDeclKind::Opaque)
        .map(|(r, _)| r.clone())
        .collect();
    let local = LocalScope::new(specs.module.clone(), local_types, opaque_locals);

    // Pass 1: register every -type / -opaque body. The body table is
    // keyed by TypeRef + arity, so forward and recursive references
    // declared anywhere in the module resolve once all bodies are in.
    for (type_ref, decl) in &specs.types {
        let mut scope = TypeParamScope::new();
        for param in &decl.params {
            scope.bind(param.as_str());
        }
        let body = lower_type_expr_in(ctx, &decl.body, &scope, &local);
        let arity = decl.params.len();
        match decl.kind {
            // `-nominal` (OTP 28+) shares `-type`'s transparency for
            // lowering: it resolves to its body. The nominal name-
            // equality nuance is not yet modelled in the lattice;
            // treating it as a transparent alias is the OTP-faithful
            // lowering until the lattice grows nominal identity.
            TypeDeclKind::Type | TypeDeclKind::Nominal => {
                ctx.define_body(type_ref, arity, body);
            }
            TypeDeclKind::Opaque => {
                ctx.define_opaque_body(type_ref, arity, body);
            }
        }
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

/// Lower one `-spec` clause.
///
/// `when` constraints bind their variables to `ParamId`s in two passes:
/// first every constraint variable name is bound (so a constraint can
/// reference a variable bound by another constraint in the same `when`),
/// then the fun's args / return are lowered against the complete scope. A
/// reference to a constrained variable inside the args / return resolves
/// to the same `Param` the constraint introduced, which is what a
/// consumer materialising the signature substitutes against.
fn lower_clause(ctx: &TypeCtx, clause: &FunctionType, local: &LocalScope) -> LoweredClause {
    let mut scope = TypeParamScope::new();
    for constraint in &clause.constraints {
        if let Some(name) = constraint_var_name(constraint) {
            scope.bind(name);
        }
    }

    let args = clause
        .args
        .iter()
        .map(|a| lower_type_expr_in(ctx, a, &scope, local))
        .collect();
    let ret = lower_type_expr_in(ctx, &clause.result, &scope, local);
    LoweredClause { args, ret }
}

/// The variable name on the LHS of a `when` constraint
/// (`is_subtype(Var, Bound)` / `Var :: Bound`). The first argument is the
/// constrained variable.
fn constraint_var_name(constraint: &TypeConstraint) -> Option<&str> {
    match constraint.args.first() {
        Some(TypeExpr::Var { name, .. }) => Some(name.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use rizer_erl_ast::{
        Anno, Form, FunctionType, SpecTarget, TypeConstraint, TypeKind as AstTypeKind, TypeVar,
    };
    use rizer_symbols::{Atom, ModuleRef};
    use rizer_types::{ParamId, is_subtype, is_subtype_in};

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("test atom")
    }

    fn module() -> ModuleRef {
        ModuleRef::Erlang(atom("m"))
    }

    fn builtin(name: &str) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: atom(name),
            args: Vec::new(),
            anno: Anno::default(),
        }
    }

    fn local_call(name: &str, args: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: atom(name),
            args,
            anno: Anno::default(),
        }
    }

    fn atom_lit(value: &str) -> TypeExpr {
        TypeExpr::Atom {
            value: atom(value),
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
            name: atom(name),
            anno: Anno::default(),
        }
    }

    /// A `-type` / `-opaque` / `-nominal` form.
    fn type_form(kind: AstTypeKind, name: &str, params: &[&str], body: TypeExpr) -> Form {
        Form::Type {
            kind,
            name: atom(name),
            params: params.iter().map(|p| TypeVar { name: atom(p) }).collect(),
            body,
            anno: Anno::default(),
        }
    }

    /// A single-clause `-spec Name(Args) -> Ret`.
    fn spec_form(name: &str, args: Vec<TypeExpr>, ret: TypeExpr) -> Form {
        Form::Spec {
            target: SpecTarget::Local,
            name: atom(name),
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
        rizer_spec::from_forms(module(), &forms).expect("from_forms")
    }

    fn only_spec<'a>(specs: &'a LoweredSpecs, name: &str, arity: u8) -> &'a LoweredSpec {
        let fref = FunctionRef::new(module(), atom(name), arity);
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
            name: atom("g"),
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
    fn when_constraint_binds_var_to_param() {
        use std::collections::HashMap;

        let ctx = TypeCtx::new();
        // -spec h(T) -> T when T :: integer().
        let db = build(vec![Form::Spec {
            target: SpecTarget::Local,
            name: atom("h"),
            arity: 1,
            clauses: vec![FunctionType {
                args: vec![var("T")],
                result: var("T"),
                constraints: vec![TypeConstraint {
                    name: atom("is_subtype"),
                    args: vec![var("T"), builtin("integer")],
                    anno: Anno::default(),
                }],
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        }]);
        let lowered = lower_spec_db(&ctx, &db);
        let spec = only_spec(&lowered, "h", 1);
        let clause = &spec.clauses[0];
        // The arg and return both reference the same Param(0) (the only
        // constraint variable, bound first).
        assert_eq!(clause.args[0], ctx.param(0));
        assert_eq!(clause.ret, ctx.param(0));
        // Substituting Param(0) -> integer() yields integer() for the arg.
        let subst: HashMap<ParamId, Type> = [(ParamId(0), ctx.integer())].into_iter().collect();
        let arg = rizer_types::substitute_params(&ctx, clause.args[0], &subst);
        assert!(is_subtype(&ctx, arg, ctx.integer()));
        assert!(is_subtype(&ctx, ctx.integer(), arg));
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
        let leaf = ctx.atom_lit(atom("leaf"));
        assert!(is_subtype(&ctx, leaf, ret), "leaf must inhabit tree()");
        let node = ctx.tuple(vec![ctx.atom_lit(atom("node")), ret, ret]);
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
        let expected = ctx.tuple(vec![ctx.atom_lit(atom("boxed")), ctx.integer()]);
        assert!(is_subtype(&ctx, expected, ret));
        assert!(is_subtype(&ctx, ret, expected));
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
        let expected = ctx.tuple(vec![ctx.atom_lit(atom("listish")), ctx.integer()]);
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

    // ---- Callbacks --------------------------------------------------

    #[test]
    fn callbacks_lower_into_their_own_map() {
        let ctx = TypeCtx::new();
        let db = build(vec![Form::Spec {
            target: SpecTarget::Callback,
            name: atom("handle"),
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
        let fref = FunctionRef::new(module(), atom("handle"), 1);
        let cb = lowered.callbacks.get(&fref).expect("callback present");
        assert_eq!(cb.clauses.len(), 1);
    }
}
